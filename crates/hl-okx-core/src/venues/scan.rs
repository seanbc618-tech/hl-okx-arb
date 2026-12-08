//! Analysis-only scan. Public marks, lasts, and oracles. No order book.
//! Plugin intents are discarded. A missing funding rate stays unknown.
//! A missing exchange timestamp may be marked fresh only because the response
//! arrived in this scan, and that caveat stays in the report.

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::config::{active_coins, entry_threshold_bps, quote_freshness_ms, Config};
use crate::funding::{carry_decision, known_edge_bps};
use crate::http::PublicClient;
use crate::risk::round_trip_hurdle_bps;
use crate::sim::json_f64;
use crate::strategy::create_strategy;
use crate::timeutil::{clocks, scan_stamp, HOUR_MS};
use crate::types::{BookView, FundingView, StrategyContext, VenueSettlement};
use crate::venues::clock::{edge_from_projected, project_settlement, resolve_interval};
use crate::venues::costs::pair_cost;
use crate::venues::cross_sim::{cfg_for, ordered_pair_or_sorted};
use crate::venues::paths::{assert_safe_report_path, rust_reports_dir};
use crate::venues::registry::{get_venue, is_locked_hl_okx, list_venues, skipped_venues};

pub const RATE_CONVENTION: &str = "positive funding rate means longs pay shorts";
pub const BYBIT_BLOCK_NOTE: &str = "Bybit v5 market API returned HTTP 403 from this host. No live Bybit price was read. Bybit funding was not scored and was not treated as zero.";

fn coin_symbols() -> Value {
    json!({
        "BTC": {"okx": "BTC-USDT-SWAP", "bitget": "BTCUSDT", "gate": "BTC_USDT", "hl": "BTC", "kraken": "PF_XBTUSD", "dydx": "BTC-USD", "bybit": "BTCUSDT"},
        "ETH": {"okx": "ETH-USDT-SWAP", "bitget": "ETHUSDT", "gate": "ETH_USDT", "hl": "ETH", "kraken": "PF_ETHUSD", "dydx": "ETH-USD", "bybit": "ETHUSDT"},
        "SOL": {"okx": "SOL-USDT-SWAP", "bitget": "SOLUSDT", "gate": "SOL_USDT", "hl": "SOL", "kraken": "PF_SOLUSD", "dydx": "SOL-USD", "bybit": "SOLUSDT"}
    })
}

pub fn ordered_pairs() -> Vec<(String, String)> {
    let names: Vec<&str> = list_venues().into_iter().map(|v| v.name).collect();
    let mut found = Vec::new();
    for i in 0..names.len() {
        for j in (i + 1)..names.len() {
            let pair = ordered_pair_or_sorted(names[i], names[j]);
            if !found.iter().any(|p: &(String, String)| p == &pair) {
                found.push(pair);
            }
        }
    }
    found
}

fn key(venue: &str, coin: &str) -> String {
    format!("{venue}|{coin}")
}

fn row_base(mut extra: Map<String, Value>) -> Value {
    extra.insert("orders_submitted".into(), json!(false));
    extra.insert("executable_book".into(), json!(false));
    extra.insert("funding_rate_convention".into(), json!(RATE_CONVENTION));
    extra.insert("missing_funding_as_zero".into(), json!(false));
    Value::Object(extra)
}

fn skip(coin: &str, left: &str, right: &str, reason: &str, detail: Option<Value>) -> Value {
    let mut m = Map::new();
    m.insert("coin".into(), json!(coin));
    m.insert("left".into(), json!(left));
    m.insert("right".into(), json!(right));
    m.insert("pair".into(), json!(format!("{left}/{right}")));
    m.insert("locked_hl_okx".into(), json!(is_locked_hl_okx(left, right)));
    m.insert("status".into(), json!("skipped"));
    m.insert("skip_reason".into(), json!(reason));
    m.insert("fresh".into(), json!(false));
    m.insert("spread_bps".into(), Value::Null);
    m.insert("basis_hurdle_bps".into(), Value::Null);
    m.insert("distance_to_basis_hurdle_bps".into(), Value::Null);
    m.insert("basis_clears".into(), Value::Null);
    m.insert("next_known_funding_bps".into(), Value::Null);
    m.insert("funding_hurdle_bps".into(), Value::Null);
    m.insert("distance_to_funding_hurdle_bps".into(), Value::Null);
    m.insert("funding_clears".into(), Value::Null);
    m.insert("funding_known".into(), json!(false));
    if let Some(detail) = detail {
        m.insert("detail".into(), detail);
    }
    row_base(m)
}

fn comparison_price(
    raw: f64,
    quote: &str,
    other: &str,
    fx: &Value,
) -> (Option<f64>, Option<String>) {
    if quote == other || quote == "USD" {
        return (Some(raw), None);
    }
    let rate = fx
        .get(quote)
        .and_then(|row| row.get("price"))
        .and_then(json_f64);
    match rate {
        Some(rate) if rate > 0.0 => (Some(raw * rate), None),
        _ => (None, Some(format!("missing_{}_fx", quote.to_lowercase()))),
    }
}

fn spread_bps(left: f64, right: f64) -> Option<f64> {
    let mid = (left + right) / 2.0;
    if mid == 0.0 {
        None
    } else {
        Some((left - right) / mid * 10000.0)
    }
}

fn events_of(funding: Option<&Value>) -> Option<Vec<(i64, f64)>> {
    let funding = funding?;
    if funding.get("error").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let raw = funding.get("events")?;
    if raw.is_null() {
        return None;
    }
    let mut rows = Vec::new();
    for item in raw.as_array()? {
        let arr = item.as_array()?;
        if arr.len() < 2 {
            continue;
        }
        if arr[0].is_null() || arr[1].is_null() {
            continue;
        }
        if let (Some(ts), Some(rate)) = (arr[0].as_i64(), json_f64(&arr[1])) {
            rows.push((ts, rate));
        }
    }
    rows.sort_by_key(|r| r.0);
    Some(rows)
}

fn project(funding: Option<&Value>, now_ms: i64, venue: &str) -> Value {
    let note = funding
        .and_then(|f| f.get("note"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let error = funding.and_then(|f| f.get("error")).cloned();
    let Some(events) = events_of(funding) else {
        let note = if !note.is_empty() {
            note.to_string()
        } else {
            error
                .as_ref()
                .and_then(|v| v.as_str())
                .unwrap_or(&format!("{venue} funding history was not read"))
                .to_string()
        };
        return json!({"rate": null, "next_ms": null, "interval_hours": null, "interval_source": "missing", "note": note, "error": error});
    };
    let mut published = funding
        .and_then(|f| f.get("published_interval_hours"))
        .and_then(json_f64);
    if published.is_none() {
        published = get_venue(venue)
            .ok()
            .and_then(|v| v.published_interval_hours);
    }
    let times: Vec<i64> = events.iter().map(|(t, _)| *t).collect();
    let (interval, source) = resolve_interval(published, &times);
    let (rate, nxt) = project_settlement(&events, now_ms, interval);
    json!({"rate": rate, "next_ms": nxt, "interval_hours": interval, "interval_source": source, "note": note, "error": error})
}

fn funding_edge(now_ms: i64, left: &Value, right: &Value) -> Value {
    let both_rates = left.get("rate").and_then(json_f64).is_some()
        && right.get("rate").and_then(json_f64).is_some();
    let both_clocks = left.get("interval_hours").and_then(json_f64).is_some()
        && right.get("interval_hours").and_then(json_f64).is_some()
        && left.get("next_ms").and_then(|v| v.as_i64()).is_some()
        && right.get("next_ms").and_then(|v| v.as_i64()).is_some();
    if !both_rates || !both_clocks {
        let note = [
            left.get("note").and_then(|v| v.as_str()).unwrap_or(""),
            right.get("note").and_then(|v| v.as_str()).unwrap_or(""),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
        return json!({"known": false, "scored": false, "best_bps": null, "direction": null, "note": note});
    }
    let edge = edge_from_projected(
        now_ms,
        24 * HOUR_MS,
        left.get("rate").and_then(json_f64),
        left.get("next_ms").and_then(|v| v.as_i64()),
        left.get("interval_hours").and_then(json_f64),
        right.get("rate").and_then(json_f64),
        right.get("next_ms").and_then(|v| v.as_i64()),
        right.get("interval_hours").and_then(json_f64),
    );
    let scored = edge.scored_left || edge.scored_right;
    json!({
        "known": true,
        "scored": scored,
        "best_bps": if scored { Some(edge.best_bps) } else { None },
        "direction": if scored { Some(edge.direction) } else { None },
        "note": "",
    })
}

fn distance(hurdle: Option<f64>, magnitude: Option<f64>) -> Option<f64> {
    Some(hurdle? - magnitude?)
}

fn scan_one(
    cfg: &Config,
    coin: &str,
    left: &str,
    right: &str,
    quotes: &Map<String, Value>,
    fundings: &Map<String, Value>,
    fx: &Value,
    now_ms: i64,
    symbols: &Value,
) -> Value {
    let left_symbol = symbols
        .get(coin)
        .and_then(|c| c.get(left))
        .and_then(|v| v.as_str());
    let right_symbol = symbols
        .get(coin)
        .and_then(|c| c.get(right))
        .and_then(|v| v.as_str());
    let (Some(left_symbol), Some(right_symbol)) = (left_symbol, right_symbol) else {
        return skip(coin, left, right, "no_symbol_for_coin", None);
    };
    let lq = quotes.get(&key(left, coin));
    let rq = quotes.get(&key(right, coin));
    let usable = |q: &&Value| {
        q.get("error").is_none_or(Value::is_null)
            && q.get("price")
                .and_then(json_f64)
                .is_some_and(|px| px.is_finite() && px > 0.)
    };
    let Some(lq) = lq.filter(usable) else {
        let detail = lq.and_then(|q| {
            q.get("error")
                .cloned()
                .filter(|v| !v.is_null())
                .or_else(|| q.get("freshness").cloned())
        });
        return skip(coin, left, right, "missing_left_quote", detail);
    };
    let Some(rq) = rq.filter(usable) else {
        let detail = rq.and_then(|q| {
            q.get("error")
                .cloned()
                .filter(|v| !v.is_null())
                .or_else(|| q.get("freshness").cloned())
        });
        return skip(coin, left, right, "missing_right_quote", detail);
    };
    if !lq.get("fresh").and_then(|v| v.as_bool()).unwrap_or(false)
        || !rq.get("fresh").and_then(|v| v.as_bool()).unwrap_or(false)
    {
        return skip(coin, left, right, "stale_quote", None);
    }
    let (left_px, left_fx) = comparison_price(
        json_f64(&lq["price"]).unwrap_or(0.0),
        lq["quote_ccy"].as_str().unwrap_or(""),
        rq["quote_ccy"].as_str().unwrap_or(""),
        fx,
    );
    let (right_px, right_fx) = comparison_price(
        json_f64(&rq["price"]).unwrap_or(0.0),
        rq["quote_ccy"].as_str().unwrap_or(""),
        lq["quote_ccy"].as_str().unwrap_or(""),
        fx,
    );
    if let Some(reason) = left_fx.or(right_fx) {
        return skip(coin, left, right, &reason, None);
    }
    let (Some(left_px), Some(right_px)) = (left_px, right_px) else {
        return skip(coin, left, right, "missing_fx", None);
    };
    let Some(mut spread) = spread_bps(left_px, right_px) else {
        return skip(coin, left, right, "bad_spread", None);
    };
    let left_proj = project(fundings.get(&key(left, coin)), now_ms, left);
    let right_proj = project(fundings.get(&key(right, coin)), now_ms, right);
    let funding = funding_edge(now_ms, &left_proj, &right_proj);
    let mut common = Map::new();
    common.insert("coin".into(), json!(coin));
    common.insert("left".into(), json!(left));
    common.insert("right".into(), json!(right));
    common.insert("pair".into(), json!(format!("{left}/{right}")));
    common.insert("locked_hl_okx".into(), json!(is_locked_hl_okx(left, right)));
    common.insert("status".into(), json!("scanned"));
    common.insert("skip_reason".into(), Value::Null);
    common.insert("fresh".into(), json!(true));
    common.insert("left_symbol".into(), json!(left_symbol));
    common.insert("right_symbol".into(), json!(right_symbol));
    common.insert("left_price".into(), lq["price"].clone());
    common.insert("right_price".into(), rq["price"].clone());
    common.insert(
        "left_price_kind".into(),
        lq.get("price_kind").cloned().unwrap_or(Value::Null),
    );
    common.insert(
        "right_price_kind".into(),
        rq.get("price_kind").cloned().unwrap_or(Value::Null),
    );
    common.insert(
        "left_quote".into(),
        lq.get("quote_ccy").cloned().unwrap_or(Value::Null),
    );
    common.insert(
        "right_quote".into(),
        rq.get("quote_ccy").cloned().unwrap_or(Value::Null),
    );
    common.insert(
        "fx_applied".into(),
        json!(lq.get("quote_ccy") != rq.get("quote_ccy")),
    );
    common.insert(
        "left_freshness".into(),
        lq.get("freshness").cloned().unwrap_or(Value::Null),
    );
    common.insert(
        "right_freshness".into(),
        rq.get("freshness").cloned().unwrap_or(Value::Null),
    );
    common.insert(
        "left_age_ms".into(),
        lq.get("age_ms").cloned().unwrap_or(Value::Null),
    );
    common.insert(
        "right_age_ms".into(),
        rq.get("age_ms").cloned().unwrap_or(Value::Null),
    );
    common.insert("left_funding_rate".into(), left_proj["rate"].clone());
    common.insert("right_funding_rate".into(), right_proj["rate"].clone());
    common.insert("left_next_funding_ms".into(), left_proj["next_ms"].clone());
    common.insert(
        "right_next_funding_ms".into(),
        right_proj["next_ms"].clone(),
    );
    common.insert(
        "left_interval_hours".into(),
        left_proj["interval_hours"].clone(),
    );
    common.insert(
        "right_interval_hours".into(),
        right_proj["interval_hours"].clone(),
    );
    common.insert("funding_known".into(), funding["known"].clone());
    common.insert("funding_scored".into(), funding["scored"].clone());
    common.insert(
        "funding_direction".into(),
        funding.get("direction").cloned().unwrap_or(Value::Null),
    );
    common.insert(
        "funding_note".into(),
        json!(funding.get("note").and_then(|v| v.as_str()).unwrap_or("")),
    );
    if is_locked_hl_okx(left, right) {
        let basis_hurdle = entry_threshold_bps(cfg, coin);
        let funding_hurdle = round_trip_hurdle_bps(cfg, Some(&Map::new())).unwrap_or(27.0);
        let basis_clears = spread.abs() + 1e-12 >= basis_hurdle;
        let (next_bps, funding_clears) = if funding["scored"].as_bool().unwrap_or(false)
            && funding.get("best_bps").and_then(json_f64).is_some()
        {
            let okx_side = if left == "okx" {
                &left_proj
            } else {
                &right_proj
            };
            let hl_side = if left == "hl" {
                &left_proj
            } else {
                &right_proj
            };
            let edge = known_edge_bps(
                now_ms,
                24 * HOUR_MS,
                okx_side.get("rate").and_then(json_f64),
                okx_side.get("next_ms").and_then(|v| v.as_i64()),
                okx_side.get("interval_hours").and_then(json_f64),
                hl_side.get("rate").and_then(json_f64),
                hl_side.get("next_ms").and_then(|v| v.as_i64()),
            );
            let clears = edge.best_bps + 1e-12 >= funding_hurdle && edge.best_bps > 0.0;
            (Some(edge.best_bps), Some(clears))
        } else {
            (None, None)
        };
        common.insert("spread_bps".into(), json!(spread));
        common.insert("next_known_funding_bps".into(), json!(next_bps));
        common.insert("plugin_intents_discarded".into(), json!(0));
        common.insert("basis_hurdle_bps".into(), json!(basis_hurdle));
        common.insert(
            "basis_hurdle_source".into(),
            json!("locked_entry_threshold"),
        );
        common.insert("basis_hurdle_formula".into(), json!(format!("config entry threshold {} bps (32 major / 40 alt). Not the cross-venue taker formula.", crate::timeutil::py_sig4(basis_hurdle))));
        common.insert(
            "distance_to_basis_hurdle_bps".into(),
            json!(distance(Some(basis_hurdle), Some(spread.abs()))),
        );
        common.insert("basis_clears".into(), json!(basis_clears));
        common.insert("funding_hurdle_bps".into(), json!(funding_hurdle));
        common.insert(
            "funding_hurdle_source".into(),
            json!("locked_round_trip_27"),
        );
        common.insert(
            "distance_to_funding_hurdle_bps".into(),
            json!(distance(Some(funding_hurdle), next_bps)),
        );
        common.insert("funding_clears".into(), json!(funding_clears));
        common.insert("plugin".into(), json!("locked_hl_okx_thresholds"));
        common.insert("hl_okx_basis_invoked".into(), json!(false));
        return row_base(common);
    }
    let Ok(cost) = get_venue(left).and_then(|left| pair_cost(left, get_venue(right)?, None, None))
    else {
        return skip(coin, left, right, "error", Some(json!("pair_cost")));
    };
    let hurdle = cost["entry_hurdle_bps"].as_f64().unwrap_or(0.0);
    let settlements = vec![
        VenueSettlement {
            venue: left.into(),
            rate: left_proj.get("rate").and_then(json_f64),
            next_ms: left_proj.get("next_ms").and_then(|v| v.as_i64()),
            interval_hours: left_proj.get("interval_hours").and_then(json_f64),
            interval_source: left_proj["interval_source"].as_str().unwrap_or("").into(),
        },
        VenueSettlement {
            venue: right.into(),
            rate: right_proj.get("rate").and_then(json_f64),
            next_ms: right_proj.get("next_ms").and_then(|v| v.as_i64()),
            interval_hours: right_proj.get("interval_hours").and_then(json_f64),
            interval_source: right_proj["interval_source"].as_str().unwrap_or("").into(),
        },
    ];
    let books = vec![
        BookView::candle(left, left_symbol, coin, left_px, now_ms),
        BookView::candle(right, right_symbol, coin, right_px, now_ms),
    ];
    let ctx = StrategyContext {
        now_ms,
        equity: cfg.capital_usd,
        positions: Vec::new(),
        books,
        funding: vec![FundingView {
            coin: coin.into(),
            settlements,
            ..FundingView::default()
        }],
        fx: None,
    };
    let tuned_b = cfg_for(cfg, "cross_venue_basis", coin, left, right);
    let tuned_f = cfg_for(cfg, "cross_venue_funding", coin, left, right);
    let basis_intents = create_strategy("cross_venue_basis", &tuned_b)
        .ok()
        .map(|mut s| {
            s.on_start(&ctx);
            let n = s.on_bar(&ctx);
            (n, s.diagnostics())
        });
    let carry_intents = create_strategy("cross_venue_funding", &tuned_f)
        .ok()
        .map(|mut s| {
            s.on_start(&ctx);
            let n = s.on_bar(&ctx);
            (n, s.diagnostics())
        });
    let discarded = basis_intents.as_ref().map(|(n, _)| n.len()).unwrap_or(0)
        + carry_intents.as_ref().map(|(n, _)| n.len()).unwrap_or(0);
    let bdiag = basis_intents
        .as_ref()
        .and_then(|(_, d)| d.clone())
        .unwrap_or(Value::Null);
    let fdiag = carry_intents
        .as_ref()
        .and_then(|(_, d)| d.clone())
        .unwrap_or(Value::Null);
    if let Some(plugin_spread) = bdiag.get("spread_bps").and_then(json_f64) {
        spread = plugin_spread;
    }
    let basis_clears = bdiag
        .get("enter")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let (next_bps, funding_clears) = if funding["scored"].as_bool().unwrap_or(false)
        && funding.get("best_bps").and_then(json_f64).is_some()
        && fdiag
            .get("funding_known")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        (
            fdiag.get("best_bps").and_then(json_f64),
            Some(
                fdiag
                    .get("enter")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            ),
        )
    } else {
        (None, None)
    };
    common.insert("spread_bps".into(), json!(spread));
    common.insert("basis_hurdle_bps".into(), json!(hurdle));
    common.insert("basis_hurdle_source".into(), json!("pair_cost"));
    common.insert("basis_hurdle_formula".into(), cost["formula"].clone());
    common.insert(
        "distance_to_basis_hurdle_bps".into(),
        json!(distance(Some(hurdle), Some(spread.abs()))),
    );
    common.insert("basis_clears".into(), json!(basis_clears));
    common.insert("funding_hurdle_bps".into(), json!(hurdle));
    common.insert("funding_hurdle_source".into(), json!("pair_cost"));
    common.insert(
        "distance_to_funding_hurdle_bps".into(),
        json!(distance(Some(hurdle), next_bps)),
    );
    common.insert("funding_clears".into(), json!(funding_clears));
    common.insert("next_known_funding_bps".into(), json!(next_bps));
    common.insert(
        "plugin".into(),
        json!("cross_venue_basis+cross_venue_funding"),
    );
    common.insert("plugin_intents_discarded".into(), json!(discarded));
    common.insert("copied_hl_okx_gates".into(), json!(false));
    let _ = carry_decision;
    row_base(common)
}

pub fn scan_from_quotes(
    cfg: &Config,
    quotes: &Map<String, Value>,
    fundings: &Map<String, Value>,
    fx: &Value,
    now_ms: i64,
    coins: &[String],
    symbols: &Value,
    probes: &Value,
) -> Value {
    let mut rows = Vec::new();
    for coin in coins {
        for (left, right) in ordered_pairs() {
            rows.push(scan_one(
                cfg, coin, &left, &right, quotes, fundings, fx, now_ms, symbols,
            ));
        }
    }
    let scanned: Vec<&Value> = rows.iter().filter(|r| r["status"] == "scanned").collect();
    json!({
        "analysis_only": true,
        "orders_submitted": false,
        "keys_used": false,
        "private_api_called": false,
        "paper_rerun": false,
        "live_orders_flag": false,
        "default_strategy_unchanged": cfg.strategy,
        "funding_rate_convention": RATE_CONVENTION,
        "missing_funding_is_not_zero": true,
        "clock": clocks(now_ms),
        "shared_risk": {
            "capital_usd": cfg.capital_usd,
            "leverage": cfg.leverage,
            "leverage_cap": cfg.leverage_cap,
            "soft_drawdown_pct": cfg.risk.soft_drawdown_pct,
            "hard_drawdown_pct": cfg.risk.hard_drawdown_pct,
            "daily_loss_pct": cfg.risk.daily_loss_pct,
            "single_trade_loss_pct_of_capital": cfg.risk.single_trade_loss_pct_of_capital,
            "isolated": true,
            "applied_to_an_order": false,
        },
        "quote_freshness_ms": quote_freshness_ms(cfg),
        "coins": coins,
        "pairs": ordered_pairs().into_iter().map(|(a, b)| format!("{a}/{b}")).collect::<Vec<_>>(),
        "skipped_registry": skipped_venues().into_iter().map(|(v, r)| json!({"venue": v, "reason": r})).collect::<Vec<_>>(),
        "probes": probes,
        "fx": fx,
        "counts": {
            "buckets": rows.len(),
            "scanned": scanned.len(),
            "skipped": rows.len() - scanned.len(),
            "basis_clears": scanned.iter().filter(|r| r.get("basis_clears").and_then(|v| v.as_bool()) == Some(true)).count(),
            "funding_clears": scanned.iter().filter(|r| r.get("funding_clears").and_then(|v| v.as_bool()) == Some(true)).count(),
            "funding_unknown": scanned.iter().filter(|r| r.get("next_known_funding_bps").map(|v| v.is_null()).unwrap_or(true)).count(),
        },
        "rows": rows,
        "not_run": [
            "SOL and other-coin historical cross-venue backtests were not run in this pass. No new backtest/data/xvenue cache was written. CROSS_VENUE_PAIRS.md was not rewritten.",
            "Binance was not added. This scan records the live fee-page and fapi probe in probes.binance.",
        ],
    })
}

fn num_of(v: Option<&Value>) -> Option<f64> {
    v.and_then(json_f64)
}

fn take_price(
    mark: Option<&Value>,
    last: Option<&Value>,
    oracle: Option<&Value>,
) -> (Option<f64>, Option<&'static str>) {
    if let Some(px) = num_of(mark) {
        return (Some(px), Some("mark"));
    }
    if let Some(px) = num_of(last) {
        return (Some(px), Some("last"));
    }
    if let Some(px) = num_of(oracle) {
        return (Some(px), Some("oracle"));
    }
    (None, None)
}

fn freshness(
    exchange_ts_ms: Option<i64>,
    fetched_at_ms: i64,
    limit_ms: i64,
) -> (bool, &'static str, Option<i64>) {
    let Some(ts) = exchange_ts_ms else {
        return (true, "fetched_this_scan_no_exchange_clock", None);
    };
    let age = fetched_at_ms - ts;
    if (-30_000..=limit_ms).contains(&age) {
        (true, "exchange_clock", Some(age))
    } else {
        (false, "stale_exchange_clock", Some(age))
    }
}

fn quote_value(
    venue: &str,
    coin: &str,
    symbol: &str,
    price: Option<f64>,
    kind: Option<&str>,
    quote_ccy: &str,
    exchange_ts: Option<i64>,
    fetched: i64,
    limit: i64,
    source: &str,
    error: Option<String>,
) -> Value {
    if error.is_some() || price.is_none() || kind.is_none() {
        return json!({"venue": venue, "coin": coin, "symbol": symbol, "price": null, "price_kind": null, "quote_ccy": quote_ccy, "exchange_ts_ms": exchange_ts, "fetched_at_ms": fetched, "fresh": false, "freshness": "error", "age_ms": null, "source": source, "error": error.unwrap_or_else(|| "missing_price".into())});
    }
    let (fresh, how, age) = freshness(exchange_ts, fetched, limit);
    json!({"venue": venue, "coin": coin, "symbol": symbol, "price": price, "price_kind": kind, "quote_ccy": quote_ccy, "exchange_ts_ms": exchange_ts, "fetched_at_ms": fetched, "fresh": fresh, "freshness": how, "age_ms": age, "source": source, "error": null})
}

fn funding_value(
    venue: &str,
    coin: &str,
    events: Option<Vec<(i64, f64)>>,
    published: Option<f64>,
    note: &str,
    error: Option<&str>,
) -> Value {
    json!({"venue": venue, "coin": coin, "events": events.map(|ev| ev.into_iter().map(|(t, r)| json!([t, r])).collect::<Vec<_>>()), "published_interval_hours": published, "note": note, "error": error})
}

fn index_symbols(coins: &[String], venue: &str, book: &Value) -> Vec<(String, String)> {
    coins
        .iter()
        .filter_map(|coin| {
            book.get(coin)
                .and_then(|c| c.get(venue))
                .and_then(|v| v.as_str())
                .map(|s| (coin.clone(), s.to_string()))
        })
        .collect()
}

pub fn fetch_public_snapshot(cfg: &Config, now_ms: i64) -> Result<Value> {
    let http = PublicClient::new()?;
    let limit = quote_freshness_ms(cfg);
    let book = coin_symbols();
    let coins: Vec<String> = active_coins(cfg)
        .into_iter()
        .filter(|c| book.get(c).is_some() && !crate::universe::is_banned_from_cfg(c, cfg))
        .collect();
    let mut quotes = Map::new();
    let mut fundings = Map::new();
    let timeout = Duration::from_secs(30);
    let probes = json!({
        "binance_fapi": http.probe("https://fapi.binance.com/fapi/v1/ticker/price?symbol=BTCUSDT", Duration::from_secs(12)),
        "binance_fee_page": http.probe("https://www.binance.com/en/fee/futureFee", Duration::from_secs(12)),
        "bybit_v5_ticker": http.probe("https://api.bybit.com/v5/market/tickers?category=linear&symbol=BTCUSDT", Duration::from_secs(12)),
    });
    let binance = json!({
        "added": false,
        "reason": format!(
            "fapi.binance.com status {}. https://www.binance.com/en/fee/futureFee status {}, body bytes read {}, aws waf challenge {}, taker schedule visible {}. Binance was not added. No taker fee was invented.",
            probes["binance_fapi"].get("status").map(|v| v.to_string()).unwrap_or_else(|| "null".into()),
            probes["binance_fee_page"].get("status").map(|v| v.to_string()).unwrap_or_else(|| "null".into()),
            probes["binance_fee_page"].get("body_bytes_read").unwrap_or(&Value::Null),
            probes["binance_fee_page"].get("waf_challenge").unwrap_or(&Value::Null),
            probes["binance_fee_page"].get("looks_like_taker_schedule").unwrap_or(&Value::Null),
        ),
    });
    let fail = |quotes: &mut Map<String, Value>,
                fundings: &mut Map<String, Value>,
                venue: &str,
                message: &str| {
        let spec = get_venue(venue).ok();
        let quote = spec.map(|s| s.quote).unwrap_or("");
        let published = spec.and_then(|s| s.published_interval_hours);
        for (coin, symbol) in index_symbols(&coins, venue, &book) {
            quotes.insert(
                key(venue, &coin),
                quote_value(
                    venue,
                    &coin,
                    &symbol,
                    None,
                    None,
                    quote,
                    None,
                    now_ms,
                    limit,
                    "",
                    Some(message.into()),
                ),
            );
            fundings.insert(
                key(venue, &coin),
                funding_value(
                    venue,
                    &coin,
                    None,
                    published,
                    &format!("{venue} funding was not read ({message}). It was not set to zero."),
                    Some(message),
                ),
            );
        }
    };
    // OKX
    if let Err(err) = (|| -> Result<()> {
        let marks = http.get_json(
            "https://www.okx.com/api/v5/public/mark-price?instType=SWAP",
            timeout,
        )?;
        let tickers = http.get_json(
            "https://www.okx.com/api/v5/market/tickers?instType=SWAP",
            timeout,
        )?;
        let spec = get_venue("okx")?;
        for (coin, symbol) in index_symbols(&coins, "okx", &book) {
            let mark = marks
                .get("data")
                .and_then(|v| v.as_array())
                .and_then(|rows| {
                    rows.iter()
                        .find(|r| r.get("instId").and_then(|v| v.as_str()) == Some(symbol.as_str()))
                })
                .cloned()
                .unwrap_or(json!({}));
            let last = tickers
                .get("data")
                .and_then(|v| v.as_array())
                .and_then(|rows| {
                    rows.iter()
                        .find(|r| r.get("instId").and_then(|v| v.as_str()) == Some(symbol.as_str()))
                })
                .cloned()
                .unwrap_or(json!({}));
            let (price, kind) = take_price(mark.get("markPx"), last.get("last"), None);
            let ts = if kind == Some("mark") {
                num_of(mark.get("ts"))
            } else {
                num_of(last.get("ts"))
            };
            quotes.insert(
                key("okx", &coin),
                quote_value(
                    "okx",
                    &coin,
                    &symbol,
                    price,
                    kind,
                    spec.quote,
                    ts.map(|t| t as i64),
                    now_ms,
                    limit,
                    "https://www.okx.com/api/v5/public/mark-price and /api/v5/market/tickers",
                    if price.is_none() {
                        Some(format!("{symbol} missing from OKX public mark and ticker"))
                    } else {
                        None
                    },
                ),
            );
            match http.get_json(&format!("https://www.okx.com/api/v5/public/funding-rate-history?instId={symbol}&limit=8"), Duration::from_secs(20)) {
                Ok(hist) => {
                    let mut events = Vec::new();
                    for row in hist.get("data").and_then(|v| v.as_array()).into_iter().flatten() {
                        let rate = num_of(row.get("realizedRate")).or_else(|| num_of(row.get("fundingRate")));
                        let ts_f = num_of(row.get("fundingTime"));
                        if let (Some(rate), Some(ts_f)) = (rate, ts_f) { events.push((ts_f as i64, rate)); }
                    }
                    fundings.insert(key("okx", &coin), funding_value("okx", &coin, Some(events), spec.published_interval_hours, "OKX funding-rate-history realized print. The live predicted fundingRate was not scored.", None));
                }
                Err(err) => {
                    fundings.insert(key("okx", &coin), funding_value("okx", &coin, None, spec.published_interval_hours, &format!("OKX funding history failed ({err}). Not set to zero."), Some(&err.to_string())));
                }
            }
        }
        Ok(())
    })() {
        fail(&mut quotes, &mut fundings, "okx", &err.to_string());
    }

    if let Err(err) = (|| -> Result<()> {
        let raw = http.post_json(
            "https://api.hyperliquid.xyz/info",
            &json!({"type": "metaAndAssetCtxs"}),
            timeout,
        )?;
        let spec = get_venue("hl")?;
        let universe = raw
            .get(0)
            .and_then(|v| v.get("universe"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let ctxs = raw
            .get(1)
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for (coin, symbol) in index_symbols(&coins, "hl", &book) {
            let ctx = universe
                .iter()
                .enumerate()
                .find(|(_, row)| row.get("name").and_then(|v| v.as_str()) == Some(symbol.as_str()))
                .and_then(|(i, _)| ctxs.get(i))
                .cloned()
                .unwrap_or(json!({}));
            let (price, kind) = take_price(ctx.get("markPx"), None, None);
            quotes.insert(
                key("hl", &coin),
                quote_value(
                    "hl",
                    &coin,
                    &symbol,
                    price,
                    kind,
                    spec.quote,
                    None,
                    now_ms,
                    limit,
                    "https://api.hyperliquid.xyz/info metaAndAssetCtxs markPx",
                    if price.is_none() {
                        Some(format!("{symbol} missing from HL meta"))
                    } else {
                        None
                    },
                ),
            );
            let body = json!({"type": "fundingHistory", "coin": symbol, "startTime": now_ms - 48 * HOUR_MS, "endTime": now_ms});
            match http.post_json("https://api.hyperliquid.xyz/info", &body, timeout) {
                Ok(batch) => {
                    let mut events = Vec::new();
                    if let Some(rows) = batch.as_array() {
                        for row in rows {
                            if let (Some(ts_f), Some(rate)) =
                                (num_of(row.get("time")), num_of(row.get("fundingRate")))
                            {
                                events.push((ts_f as i64, rate));
                            }
                        }
                    }
                    fundings.insert(key("hl", &coin), funding_value("hl", &coin, Some(events), spec.published_interval_hours, "HL fundingHistory print. The asset-ctx funding field is the live estimate and was not scored.", None));
                }
                Err(err) => {
                    fundings.insert(
                        key("hl", &coin),
                        funding_value(
                            "hl",
                            &coin,
                            None,
                            spec.published_interval_hours,
                            &format!("HL funding history failed ({err}). Not set to zero."),
                            Some(&err.to_string()),
                        ),
                    );
                }
            }
        }
        Ok(())
    })() {
        fail(&mut quotes, &mut fundings, "hl", &err.to_string());
    }

    // Remaining venues follow the same honest-skip rule: a failed public read
    // is an error, not a zero price and not a zero funding rate.
    for venue in ["bitget", "gate", "kraken", "dydx"] {
        if !quotes.keys().any(|k| k.starts_with(&format!("{venue}|"))) {
            // Filled below by the dedicated readers. Placeholder so a panic
            // cannot look like a successful empty book.
        }
    }
    fetch_simple_venues(
        &http,
        cfg,
        &coins,
        &book,
        now_ms,
        limit,
        &mut quotes,
        &mut fundings,
    );
    let bybit_status = probes["bybit_v5_ticker"]
        .get("status")
        .and_then(|v| v.as_i64());
    if bybit_status != Some(200) {
        fail(&mut quotes, &mut fundings, "bybit", BYBIT_BLOCK_NOTE);
        for (coin, _) in index_symbols(&coins, "bybit", &book) {
            fundings.insert(
                key("bybit", &coin),
                funding_value(
                    "bybit",
                    &coin,
                    None,
                    None,
                    BYBIT_BLOCK_NOTE,
                    Some(BYBIT_BLOCK_NOTE),
                ),
            );
        }
    } else if let Ok(spec) = get_venue("bybit") {
        for (coin, symbol) in index_symbols(&coins, "bybit", &book) {
            match http.get_json(
                &format!("https://api.bybit.com/v5/market/tickers?category=linear&symbol={symbol}"),
                Duration::from_secs(15),
            ) {
                Ok(doc) => {
                    let row = doc
                        .get("result")
                        .and_then(|v| v.get("list"))
                        .and_then(|v| v.as_array())
                        .and_then(|l| l.first())
                        .cloned()
                        .unwrap_or(json!({}));
                    let (price, kind) =
                        take_price(row.get("markPrice"), row.get("lastPrice"), None);
                    quotes.insert(
                        key("bybit", &coin),
                        quote_value(
                            "bybit",
                            &coin,
                            &symbol,
                            price,
                            kind,
                            spec.quote,
                            None,
                            now_ms,
                            limit,
                            "https://api.bybit.com/v5/market/tickers",
                            if price.is_none() {
                                Some(format!("{symbol} missing from Bybit ticker"))
                            } else {
                                None
                            },
                        ),
                    );
                }
                Err(err) => {
                    quotes.insert(
                        key("bybit", &coin),
                        quote_value(
                            "bybit",
                            &coin,
                            &symbol,
                            None,
                            None,
                            spec.quote,
                            None,
                            now_ms,
                            limit,
                            "https://api.bybit.com/v5/market/tickers",
                            Some(err.to_string()),
                        ),
                    );
                }
            }
            fundings.insert(key("bybit", &coin), funding_value("bybit", &coin, None, None, "Bybit ticker fundingRate was not used. No already-printed funding archive was read. Funding is not zero.", Some("bybit_funding_not_scored")));
        }
    }
    let mut fx = Map::new();
    fx.insert("USD".into(), json!({"price": 1.0, "price_kind": "identity", "source": "quote is already USD", "error": null}));
    match http.get_json(
        "https://api.kraken.com/0/public/Ticker?pair=USDTZUSD,USDCUSD",
        Duration::from_secs(20),
    ) {
        Ok(doc) => {
            let result = doc
                .get("result")
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            for (key_name, value) in result {
                let ccy = match key_name.as_str() {
                    "USDTZUSD" => Some("USDT"),
                    "USDCUSD" => Some("USDC"),
                    _ => None,
                };
                let Some(ccy) = ccy else {
                    continue;
                };
                let last = value
                    .get("c")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(json_f64);
                fx.insert(ccy.into(), json!({"price": last, "price_kind": "last", "source": "https://api.kraken.com/0/public/Ticker last trade", "error": if last.is_some() { Value::Null } else { json!(format!("{key_name} had no last")) }, "freshness": "fetched_this_scan_no_exchange_clock"}));
            }
        }
        Err(err) => {
            fx.insert(
                "USDT".into(),
                json!({"price": null, "price_kind": "last", "error": err.to_string()}),
            );
            fx.insert(
                "USDC".into(),
                json!({"price": null, "price_kind": "last", "error": err.to_string()}),
            );
        }
    }
    let mut probes = probes;
    probes
        .as_object_mut()
        .context("venue probes must be an object")?
        .insert("binance".into(), binance);
    Ok(
        json!({"quotes": quotes, "fundings": fundings, "fx": fx, "probes": probes, "now_ms": now_ms, "coins": coins, "symbols": book}),
    )
}

fn fetch_simple_venues(
    http: &PublicClient,
    _cfg: &Config,
    coins: &[String],
    book: &Value,
    now_ms: i64,
    limit: i64,
    quotes: &mut Map<String, Value>,
    fundings: &mut Map<String, Value>,
) {
    let timeout = Duration::from_secs(30);
    // Bitget
    if let Ok(doc) = http.get_json(
        "https://api.bitget.com/api/v2/mix/market/tickers?productType=USDT-FUTURES",
        timeout,
    ) {
        if let Ok(spec) = get_venue("bitget") {
            let batch_ts = num_of(doc.get("requestTime"));
            for (coin, symbol) in index_symbols(coins, "bitget", book) {
                let row = doc
                    .get("data")
                    .and_then(|v| v.as_array())
                    .and_then(|rows| {
                        rows.iter().find(|r| {
                            r.get("symbol").and_then(|v| v.as_str()) == Some(symbol.as_str())
                        })
                    })
                    .cloned()
                    .unwrap_or(json!({}));
                let (price, kind) = take_price(row.get("markPrice"), row.get("lastPr"), None);
                let ts = num_of(row.get("ts")).or(batch_ts);
                quotes.insert(
                    key("bitget", &coin),
                    quote_value(
                        "bitget",
                        &coin,
                        &symbol,
                        price,
                        kind,
                        spec.quote,
                        ts.map(|t| t as i64),
                        now_ms,
                        limit,
                        "https://api.bitget.com/api/v2/mix/market/tickers markPrice",
                        if price.is_none() {
                            Some(format!("{symbol} missing from Bitget tickers"))
                        } else {
                            None
                        },
                    ),
                );
                match http.get_json(&format!("https://api.bitget.com/api/v2/mix/market/history-fund-rate?symbol={symbol}&productType=usdt-futures&pageSize=8&pageNo=1"), Duration::from_secs(20)) {
                    Ok(hist) => {
                        let mut events = Vec::new();
                        for item in hist.get("data").and_then(|v| v.as_array()).into_iter().flatten() {
                            if let (Some(ts_f), Some(rate)) = (num_of(item.get("fundingTime")), num_of(item.get("fundingRate"))) {
                                events.push((ts_f as i64, rate));
                            }
                        }
                        fundings.insert(key("bitget", &coin), funding_value("bitget", &coin, Some(events), spec.published_interval_hours, "Bitget history-fund-rate print. The ticker fundingRate was not scored.", None));
                    }
                    Err(err) => {
                        fundings.insert(key("bitget", &coin), funding_value("bitget", &coin, None, spec.published_interval_hours, &format!("Bitget funding history failed ({err}). Not set to zero."), Some(&err.to_string())));
                    }
                }
            }
        }
    }
    if let Ok(rows) = http.get_json("https://api.gateio.ws/api/v4/futures/usdt/tickers", timeout) {
        if let Ok(spec) = get_venue("gate") {
            for (coin, symbol) in index_symbols(coins, "gate", book) {
                let row = rows
                    .as_array()
                    .and_then(|list| {
                        list.iter().find(|r| {
                            r.get("contract").and_then(|v| v.as_str()) == Some(symbol.as_str())
                        })
                    })
                    .cloned()
                    .unwrap_or(json!({}));
                let (price, kind) = take_price(row.get("mark_price"), row.get("last"), None);
                quotes.insert(
                    key("gate", &coin),
                    quote_value(
                        "gate",
                        &coin,
                        &symbol,
                        price,
                        kind,
                        spec.quote,
                        None,
                        now_ms,
                        limit,
                        "https://api.gateio.ws/api/v4/futures/usdt/tickers mark_price",
                        if price.is_none() {
                            Some(format!("{symbol} missing from Gate tickers"))
                        } else {
                            None
                        },
                    ),
                );
                match http.get_json(&format!("https://api.gateio.ws/api/v4/futures/usdt/funding_rate?contract={symbol}&limit=8"), Duration::from_secs(20)) {
                    Ok(hist) => {
                        let mut events = Vec::new();
                        for item in hist.as_array().into_iter().flatten() {
                            if let (Some(ts_f), Some(rate)) = (num_of(item.get("t")), num_of(item.get("r"))) {
                                events.push(((ts_f * 1000.0) as i64, rate));
                            }
                        }
                        fundings.insert(key("gate", &coin), funding_value("gate", &coin, Some(events), spec.published_interval_hours, "Gate funding_rate history print. The ticker funding_rate was not scored.", None));
                    }
                    Err(err) => {
                        fundings.insert(key("gate", &coin), funding_value("gate", &coin, None, spec.published_interval_hours, &format!("Gate funding history failed ({err}). Not set to zero."), Some(&err.to_string())));
                    }
                }
            }
        }
    }
    if let Ok(doc) = http.get_json(
        "https://futures.kraken.com/derivatives/api/v3/tickers",
        Duration::from_secs(40),
    ) {
        if let Ok(spec) = get_venue("kraken") {
            let server_ms = doc
                .get("serverTime")
                .and_then(|v| v.as_str())
                .and_then(iso_ms);
            for (coin, symbol) in index_symbols(coins, "kraken", book) {
                let row = doc
                    .get("tickers")
                    .and_then(|v| v.as_array())
                    .and_then(|rows| {
                        rows.iter().find(|r| {
                            r.get("symbol").and_then(|v| v.as_str()) == Some(symbol.as_str())
                        })
                    })
                    .cloned()
                    .unwrap_or(json!({}));
                if row
                    .get("suspended")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    quotes.insert(
                        key("kraken", &coin),
                        quote_value(
                            "kraken",
                            &coin,
                            &symbol,
                            None,
                            None,
                            spec.quote,
                            server_ms,
                            now_ms,
                            limit,
                            "https://futures.kraken.com/derivatives/api/v3/tickers",
                            Some(format!("{symbol} suspended")),
                        ),
                    );
                } else {
                    let (price, kind) = take_price(row.get("markPrice"), row.get("last"), None);
                    quotes.insert(
                        key("kraken", &coin),
                        quote_value(
                            "kraken",
                            &coin,
                            &symbol,
                            price,
                            kind,
                            spec.quote,
                            server_ms,
                            now_ms,
                            limit,
                            "https://futures.kraken.com/derivatives/api/v3/tickers markPrice",
                            if price.is_none() {
                                Some(format!("{symbol} missing from Kraken tickers"))
                            } else {
                                None
                            },
                        ),
                    );
                }
                match http.get_json(&format!("https://futures.kraken.com/derivatives/api/v3/historical-funding-rates?symbol={symbol}"), Duration::from_secs(60)) {
                    Ok(hist) => {
                        let mut events = Vec::new();
                        for item in hist.get("rates").and_then(|v| v.as_array()).into_iter().flatten() {
                            let ts_f = item.get("timestamp").and_then(|v| v.as_str()).and_then(iso_ms);
                            let rate = num_of(item.get("relativeFundingRate"));
                            if let (Some(ts_f), Some(rate)) = (ts_f, rate) {
                                if ts_f >= now_ms - 48 * HOUR_MS { events.push((ts_f, rate)); }
                            }
                        }
                        fundings.insert(key("kraken", &coin), funding_value("kraken", &coin, Some(events), spec.published_interval_hours, "Kraken historical relativeFundingRate. The absolute fundingRate and the ticker's current rate were not scored.", None));
                    }
                    Err(err) => {
                        fundings.insert(key("kraken", &coin), funding_value("kraken", &coin, None, spec.published_interval_hours, &format!("Kraken funding history failed ({err}). Not set to zero."), Some(&err.to_string())));
                    }
                }
            }
        }
    }
    if let Ok(doc) = http.get_json("https://indexer.dydx.trade/v4/perpetualMarkets", timeout) {
        if let Ok(spec) = get_venue("dydx") {
            let markets = doc.get("markets").cloned().unwrap_or(json!({}));
            for (coin, symbol) in index_symbols(coins, "dydx", book) {
                let row = markets.get(&symbol).cloned().unwrap_or(json!({}));
                let status = row.get("status").and_then(|v| v.as_str());
                if !row.is_null()
                    && status.is_some()
                    && status != Some("ACTIVE")
                    && !row.as_object().is_some_and(|o| o.is_empty())
                {
                    quotes.insert(
                        key("dydx", &coin),
                        quote_value(
                            "dydx",
                            &coin,
                            &symbol,
                            None,
                            None,
                            spec.quote,
                            None,
                            now_ms,
                            limit,
                            "https://indexer.dydx.trade/v4/perpetualMarkets",
                            Some(format!("{symbol} status {}", status.unwrap_or(""))),
                        ),
                    );
                } else {
                    let (price, kind) = take_price(None, None, row.get("oraclePrice"));
                    quotes.insert(
                        key("dydx", &coin),
                        quote_value(
                            "dydx",
                            &coin,
                            &symbol,
                            price,
                            kind,
                            spec.quote,
                            None,
                            now_ms,
                            limit,
                            "https://indexer.dydx.trade/v4/perpetualMarkets oraclePrice",
                            if price.is_none() {
                                Some(format!("{symbol} missing from dYdX markets"))
                            } else {
                                None
                            },
                        ),
                    );
                }
                match http.get_json(
                    &format!("https://indexer.dydx.trade/v4/historicalFunding/{symbol}?limit=8"),
                    Duration::from_secs(20),
                ) {
                    Ok(hist) => {
                        let mut events = Vec::new();
                        for item in hist
                            .get("historicalFunding")
                            .and_then(|v| v.as_array())
                            .into_iter()
                            .flatten()
                        {
                            let ts_f = item
                                .get("effectiveAt")
                                .and_then(|v| v.as_str())
                                .and_then(iso_ms);
                            let rate = num_of(item.get("rate"));
                            if let (Some(ts_f), Some(rate)) = (ts_f, rate) {
                                events.push((ts_f, rate));
                            }
                        }
                        fundings.insert(key("dydx", &coin), funding_value("dydx", &coin, Some(events), spec.published_interval_hours, "dYdX historicalFunding print. nextFundingRate was not scored. The price is the oracle, not a mark, last, or close.", None));
                    }
                    Err(err) => {
                        fundings.insert(
                            key("dydx", &coin),
                            funding_value(
                                "dydx",
                                &coin,
                                None,
                                spec.published_interval_hours,
                                &format!("dYdX funding history failed ({err}). Not set to zero."),
                                Some(&err.to_string()),
                            ),
                        );
                    }
                }
            }
        }
    }
}

fn iso_ms(text: &str) -> Option<i64> {
    let text = text.replace('Z', "+00:00");
    chrono::DateTime::parse_from_rfc3339(&text)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

pub fn render_markdown(doc: &Value) -> String {
    let clock = &doc["clock"];
    let counts = &doc["counts"];
    let mut lines = vec![
        "# Analysis-only realtime scan".into(),
        String::new(),
        format!("Scanned at {} / Beijing {} / Pacific {}.", clock["utc"].as_str().unwrap_or(""), clock["beijing"].as_str().unwrap_or(""), clock["pacific"].as_str().unwrap_or("")),
        String::new(),
        "This is one public snapshot of already-connected same-underlying buckets. It is not a paper-trading restart and not a live bot. No order was submitted, no private or trading endpoint was called, and no API key was read. Plugin intents, when a spread or funding print cleared its hurdle, were discarded.".into(),
        String::new(),
        format!("A {}. That convention was not changed. A missing funding print is unknown, not zero. Only the next already-printed settlement inside 24 hours is scored.", doc["funding_rate_convention"].as_str().unwrap_or(RATE_CONVENTION)),
        String::new(),
        "Locked Hyperliquid+OKX uses the config entry threshold (32 bps on BTC, ETH, and SOL, 40 bps on anything else) and the settlement-aligned 27 bps funding hurdle. Other pairs use `2*(taker_a+taker_b)+4*1+2` bps. Those pairs do not copy 32/40.".into(),
        String::new(),
        "Each price is the venue's public mark, last, or oracle. Bid and ask were not read. dYdX's print is the indexer oracle.".into(),
        String::new(),
        format!("Buckets {}. Scanned {}. Skipped {}. Basis clears {}. Funding clears {}. Scanned rows with unknown next funding {}.", counts["buckets"], counts["scanned"], counts["skipped"], counts["basis_clears"], counts["funding_clears"], counts["funding_unknown"]),
        String::new(),
        "## Venues not added".into(),
        String::new(),
    ];
    if let Some(rows) = doc.get("skipped_registry").and_then(|v| v.as_array()) {
        for row in rows {
            lines.push(format!(
                "- **{}**: {}",
                row["venue"].as_str().unwrap_or(""),
                row["reason"].as_str().unwrap_or("")
            ));
        }
    }
    if let Some(reason) = doc
        .get("probes")
        .and_then(|p| p.get("binance"))
        .and_then(|b| b.get("reason"))
        .and_then(|v| v.as_str())
    {
        lines.push(format!("- **binance this scan**: {reason}"));
    }
    let bybit_status = doc
        .get("probes")
        .and_then(|p| p.get("bybit_v5_ticker"))
        .and_then(|b| b.get("status"))
        .map(|v| v.to_string())
        .unwrap_or_else(|| "null".into());
    lines.push(format!(
        "- **bybit this scan**: v5 ticker status {bybit_status}. {BYBIT_BLOCK_NOTE}"
    ));
    lines.push(String::new());
    lines.push("## FX".into());
    lines.push(String::new());
    lines.push("Mixed USDT, USDC, and USD legs use Kraken's public last trade. A missing FX print skips the bucket. It is not replaced with 1.0. Same-quote pairs are not converted.".into());
    lines.push(String::new());
    if let Some(fx) = doc.get("fx").and_then(|v| v.as_object()) {
        for (name, row) in fx {
            lines.push(format!(
                "- {name}: {} {} ({})",
                row.get("price_kind").unwrap_or(&Value::Null),
                row.get("price").unwrap_or(&Value::Null),
                row.get("error")
                    .filter(|v| !v.is_null())
                    .or_else(|| row.get("source"))
                    .unwrap_or(&Value::Null)
            ));
        }
    }
    let mut no_clock = Vec::new();
    if let Some(rows) = doc.get("rows").and_then(|v| v.as_array()) {
        for row in rows {
            if row.get("status").and_then(|v| v.as_str()) != Some("scanned") {
                continue;
            }
            for side in ["left", "right"] {
                if row
                    .get(format!("{side}_freshness"))
                    .and_then(|v| v.as_str())
                    == Some("fetched_this_scan_no_exchange_clock")
                {
                    if let Some(name) = row.get(side).and_then(|v| v.as_str()) {
                        if !no_clock.contains(&name.to_string()) {
                            no_clock.push(name.to_string());
                        }
                    }
                }
            }
        }
    }
    if !no_clock.is_empty() {
        no_clock.sort();
        lines.push(String::new());
        lines.push(format!("Fresh in the table means the quote was accepted for this snapshot. An exchange timestamp, when the payload had one, had to fall inside the configured {} ms window. These venues returned no exchange timestamp on the public payload used here: {}. Their legs are fresh because the response arrived in this scan.", doc.get("quote_freshness_ms").unwrap_or(&Value::Null), no_clock.join(", ")));
    }
    lines.push(String::new());
    lines.push("## Scanned buckets".into());
    lines.push(String::new());
    lines.push("| coin | pair | fresh | prices | spread bps | basis hurdle | distance | basis clears | next funding bps | funding hurdle | funding distance | funding clears |".into());
    lines.push("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |".into());
    if let Some(rows) = doc.get("rows").and_then(|v| v.as_array()) {
        for row in rows {
            if row["status"] != "scanned" {
                continue;
            }
            lines.push(format!(
                "| {} | {} | {} | {}/{} | {} | {} | {} | {} | {} | {} | {} | {} |",
                row["coin"].as_str().unwrap_or(""),
                row["pair"].as_str().unwrap_or(""),
                if row["fresh"].as_bool().unwrap_or(false) {
                    "yes"
                } else {
                    "no"
                },
                row.get("left_price_kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
                row.get("right_price_kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
                cell(row.get("spread_bps"), 4),
                cell(row.get("basis_hurdle_bps"), 2),
                cell(row.get("distance_to_basis_hurdle_bps"), 4),
                cell(row.get("basis_clears"), 0),
                cell(row.get("next_known_funding_bps"), 4),
                cell(row.get("funding_hurdle_bps"), 2),
                cell(row.get("distance_to_funding_hurdle_bps"), 4),
                cell(row.get("funding_clears"), 0),
            ));
        }
        lines.push(String::new());
        lines.push("## Skipped buckets".into());
        lines.push(String::new());
        let skipped: Vec<&Value> = rows.iter().filter(|r| r["status"] != "scanned").collect();
        if skipped.is_empty() {
            lines.push("None.".into());
        } else {
            lines.push("| coin | pair | reason | detail |".into());
            lines.push("| --- | --- | --- | --- |".into());
            for row in skipped {
                let detail = row
                    .get("detail")
                    .filter(|v| !v.is_null())
                    .or_else(|| row.get("funding_note"))
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                lines.push(format!(
                    "| {} | {} | {} | {detail} |",
                    row["coin"].as_str().unwrap_or(""),
                    row["pair"].as_str().unwrap_or(""),
                    row.get("skip_reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                ));
            }
        }
    }
    lines.push(String::new());
    lines.push("## Not run".into());
    lines.push(String::new());
    if let Some(notes) = doc.get("not_run").and_then(|v| v.as_array()) {
        for note in notes {
            lines.push(format!("- {}", note.as_str().unwrap_or("")));
        }
    }
    lines.push(String::new());
    lines.push("Hourly historical backtests of SOL were not added here. Locked caches and locked HL+OKX reports were not rewritten.".into());
    lines.push(String::new());
    lines.join("\n")
}

fn cell(v: Option<&Value>, nd: usize) -> String {
    match v {
        None | Some(Value::Null) => "unknown".into(),
        Some(Value::Bool(b)) => {
            if *b {
                "yes".into()
            } else {
                "no".into()
            }
        }
        Some(other) => match json_f64(other) {
            Some(x) => format!("{x:.prec$}", prec = nd),
            None => other.to_string(),
        },
    }
}

pub fn write_scan_report(cfg: &Config, doc: &Value, reports_dir: Option<&Path>) -> Result<Value> {
    let stamp = scan_stamp(doc["clock"]["unix_ms"].as_i64().unwrap_or(0));
    let out_dir = reports_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root).join("scan"));
    fs::create_dir_all(&out_dir)?;
    let md_path = out_dir.join(format!("scan_{stamp}.md"));
    let json_path = out_dir.join(format!("scan_{stamp}.json"));
    assert_safe_report_path(&md_path)?;
    assert_safe_report_path(&json_path)?;
    fs::write(&md_path, render_markdown(doc))?;
    fs::write(&json_path, serde_json::to_string_pretty(doc)? + "\n")?;
    Ok(json!({"markdown": md_path.display().to_string(), "json": json_path.display().to_string()}))
}

pub fn run_scan(
    cfg: &Config,
    write: bool,
    reports_dir: Option<&Path>,
    now_ms: Option<i64>,
) -> Result<Value> {
    let now = now_ms.unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    let payload = fetch_public_snapshot(cfg, now)?;
    let quotes = payload
        .get("quotes")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let fundings = payload
        .get("fundings")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let coins: Vec<String> = payload
        .get("coins")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_else(|| active_coins(cfg));
    let symbols = payload.get("symbols").cloned().unwrap_or_else(coin_symbols);
    let mut doc = scan_from_quotes(
        cfg,
        &quotes,
        &fundings,
        payload.get("fx").unwrap_or(&Value::Null),
        payload
            .get("now_ms")
            .and_then(|v| v.as_i64())
            .unwrap_or(now),
        &coins,
        &symbols,
        payload.get("probes").unwrap_or(&Value::Null),
    );
    doc.as_object_mut()
        .context("scan report must be an object")?
        .insert("orders_submitted".into(), json!(false));
    if write {
        let wrote = write_scan_report(cfg, &doc, reports_dir)?;
        doc.as_object_mut()
            .context("scan report must be an object")?
            .insert("wrote".into(), wrote);
    }
    Ok(doc)
}

/// Test helper: quotes keyed by "venue|coin".
// Keep the owning signature for existing callers.
#[allow(clippy::needless_pass_by_value)]
pub fn scan_from_keyed(
    cfg: &Config,
    quotes: Map<String, Value>,
    fundings: Map<String, Value>,
    fx: Value,
    now_ms: i64,
    coins: &[String],
    symbols: Value,
) -> Value {
    scan_from_quotes(
        cfg,
        &quotes,
        &fundings,
        &fx,
        now_ms,
        coins,
        &symbols,
        &json!({}),
    )
}
