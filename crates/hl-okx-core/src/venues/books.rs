//! One public bid/ask snapshot. Marks, lasts, hourly closes, and the dYdX
//! oracle are not books and are not scored here.
//!
//! A row clears only when the walked bid/ask fills the shared per-venue
//! notional and that USD (or same-quote) edge is at least the pair's own
//! entry hurdle. The hurdle is not reduced because a book was readable.
//! Maker fees are not used. Missing FX skips the bucket.

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::time::Duration;

use crate::config::{entry_threshold_bps, quote_freshness_ms, Config};
use crate::http::PublicClient;
use crate::risk::{assert_shared_caps, per_venue_notional};
use crate::sim::{json_f64, json_i64};
use crate::timeutil::{clocks, py_sig4};
use crate::universe::is_banned_from_cfg;
use crate::venues::costs::pair_cost;
use crate::venues::cross_sim::{ordered_pair_or_sorted, PAIRS};
use crate::venues::registry::{get_venue, is_locked_hl_okx, skipped_venues};

const BOOK_NOTE: &str = "public bid/ask snapshot; not an hourly close, mark, last, or oracle";

#[derive(Clone, Debug)]
struct Level {
    px: f64,
    sz_base: f64,
}

#[derive(Clone, Copy, Debug)]
struct FxTop {
    bid: f64,
    ask: f64,
    bid_size_quote: f64,
    ask_size_quote: f64,
}

fn pos(v: Option<&Value>) -> Option<f64> {
    json_f64(v.unwrap_or(&Value::Null)).filter(|n| n.is_finite() && *n > 0.0)
}

fn sort_book(mut bids: Vec<Level>, mut asks: Vec<Level>) -> (Vec<Level>, Vec<Level>) {
    bids.sort_by(|a, b| b.px.partial_cmp(&a.px).unwrap_or(std::cmp::Ordering::Equal));
    asks.sort_by(|a, b| a.px.partial_cmp(&b.px).unwrap_or(std::cmp::Ordering::Equal));
    (bids, asks)
}

fn level(px: Option<f64>, sz: Option<f64>, mult: f64) -> Option<Level> {
    let px = px.filter(|p| p.is_finite() && *p > 0.0)?;
    let sz = sz.filter(|s| s.is_finite() && *s > 0.0)?;
    let sz_base = sz * mult;
    if !sz_base.is_finite() || sz_base <= 0.0 {
        return None;
    }
    Some(Level { px, sz_base })
}

fn levels_json(levels: &[Level]) -> Value {
    Value::Array(levels.iter().map(|lv| json!([lv.px, lv.sz_base])).collect())
}

/// Walk one side until `notional_target` of the comparison currency is filled.
/// Returns the VWAP in that currency.
fn walk_vwap(
    levels: &[Level],
    notional_target: f64,
    px_of: impl Fn(f64) -> Option<f64>,
) -> Option<f64> {
    if notional_target <= 0.0 {
        return None;
    }
    let mut left = notional_target;
    let mut spent = 0.0;
    let mut base = 0.0;
    for lv in levels {
        let px = px_of(lv.px)?;
        if px <= 0.0 {
            return None;
        }
        let room = lv.sz_base * px;
        if room <= left + 1e-8 {
            spent += room;
            base += lv.sz_base;
            left -= room;
        } else {
            let take = left / px;
            spent += left;
            base += take;
            left = 0.0;
            break;
        }
        if left <= 0.01 {
            left = 0.0;
            break;
        }
    }
    if left > 0.01 || base <= 0.0 {
        return None;
    }
    Some(spent / base)
}

fn edge_bps(sell_vwap: f64, buy_vwap: f64) -> Option<f64> {
    let mid = (sell_vwap + buy_vwap) / 2.0;
    if mid <= 0.0 || !sell_vwap.is_finite() || !buy_vwap.is_finite() {
        return None;
    }
    Some((sell_vwap - buy_vwap) / mid * 10_000.0)
}

fn fx_of(fx: &Value, quote: &str) -> Option<FxTop> {
    if quote == "USD" {
        return None;
    }
    let row = fx.get(quote)?;
    Some(FxTop {
        bid: pos(row.get("bid"))?,
        ask: pos(row.get("ask"))?,
        bid_size_quote: pos(row.get("bid_size_quote")).unwrap_or(0.0),
        ask_size_quote: pos(row.get("ask_size_quote")).unwrap_or(0.0),
    })
}

fn book_side(book: &Value, side: &str) -> Vec<Level> {
    book.get(side)
        .and_then(|v| v.as_array())
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let arr = row.as_array()?;
                    level(pos(arr.first()), pos(arr.get(1)), 1.0)
                })
                .collect()
        })
        .unwrap_or_default()
}

struct DirScore {
    edge_bps: Option<f64>,
    fillable: bool,
}

fn direction(
    buy_asks: &[Level],
    sell_bids: &[Level],
    buy_quote: &str,
    sell_quote: &str,
    fx: &Value,
    notional_usd: f64,
    same_quote: bool,
) -> DirScore {
    if same_quote {
        let target = if buy_quote == "USD" {
            notional_usd
        } else {
            match fx_of(fx, buy_quote) {
                Some(fx) => notional_usd / fx.bid,
                None => {
                    return DirScore {
                        edge_bps: None,
                        fillable: false,
                    }
                }
            }
        };
        let buy = walk_vwap(buy_asks, target, Some);
        let sell = walk_vwap(sell_bids, target, Some);
        let (Some(buy), Some(sell)) = (buy, sell) else {
            return DirScore {
                edge_bps: None,
                fillable: false,
            };
        };
        return DirScore {
            edge_bps: edge_bps(sell, buy),
            fillable: true,
        };
    }
    let buy_fx = if buy_quote == "USD" {
        None
    } else {
        match fx_of(fx, buy_quote) {
            Some(v) => Some(v),
            None => {
                return DirScore {
                    edge_bps: None,
                    fillable: false,
                }
            }
        }
    };
    let sell_fx = if sell_quote == "USD" {
        None
    } else {
        match fx_of(fx, sell_quote) {
            Some(v) => Some(v),
            None => {
                return DirScore {
                    edge_bps: None,
                    fillable: false,
                }
            }
        }
    };
    let buy = walk_vwap(buy_asks, notional_usd, |px| match buy_fx {
        Some(fx) => Some(px * fx.ask),
        None => Some(px),
    });
    let sell = walk_vwap(sell_bids, notional_usd, |px| match sell_fx {
        Some(fx) => Some(px * fx.bid),
        None => Some(px),
    });
    let (Some(buy), Some(sell)) = (buy, sell) else {
        return DirScore {
            edge_bps: None,
            fillable: false,
        };
    };
    DirScore {
        edge_bps: edge_bps(sell, buy),
        fillable: true,
    }
}

fn top_edge(
    left_bids: &[Level],
    left_asks: &[Level],
    right_bids: &[Level],
    right_asks: &[Level],
    left_quote: &str,
    right_quote: &str,
    fx: &Value,
) -> Option<f64> {
    let same = left_quote == right_quote;
    let l_ask = left_asks.first()?.px;
    let l_bid = left_bids.first()?.px;
    let r_ask = right_asks.first()?.px;
    let r_bid = right_bids.first()?.px;
    let (l_ask_c, l_bid_c, r_ask_c, r_bid_c) = if same {
        (l_ask, l_bid, r_ask, r_bid)
    } else {
        let conv = |px: f64, quote: &str, buy: bool| -> Option<f64> {
            if quote == "USD" {
                return Some(px);
            }
            let fx = fx_of(fx, quote)?;
            Some(if buy { px * fx.ask } else { px * fx.bid })
        };
        (
            conv(l_ask, left_quote, true)?,
            conv(l_bid, left_quote, false)?,
            conv(r_ask, right_quote, true)?,
            conv(r_bid, right_quote, false)?,
        )
    };
    let a = edge_bps(r_bid_c, l_ask_c);
    let b = edge_bps(l_bid_c, r_ask_c);
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        _ => None,
    }
}

fn depth_within_bps(levels: &[Level], touch: f64, bps: f64, side: &str) -> f64 {
    if touch <= 0.0 {
        return 0.0;
    }
    let mut total = 0.0;
    for lv in levels {
        let move_bps = if side == "ask" {
            (lv.px - touch) / touch * 10_000.0
        } else {
            (touch - lv.px) / touch * 10_000.0
        };
        if move_bps <= bps + 1e-9 {
            total += lv.px * lv.sz_base;
        } else {
            break;
        }
    }
    total
}

fn skip_row(coin: &str, left: &str, right: &str, reason: &str, hurdle: Option<f64>) -> Value {
    json!({
        "coin": coin,
        "left": left,
        "right": right,
        "pair": format!("{left}/{right}"),
        "status": "skipped",
        "skip_reason": reason,
        "executable_book": false,
        "price_kind": "bid_ask",
        "hurdle_bps": hurdle,
        "clears_shared_notional": false,
        "orders_submitted": false,
        "maker_not_used": true,
        "fill_rule": "no fill; bucket skipped",
    })
}

fn load_book<'a>(books: &'a Map<String, Value>, venue: &str, coin: &str) -> Option<&'a Value> {
    books.get(&format!("{venue}|{coin}"))
}

/// Score already-normalized books. Sizes are base coin. Prices are the venue quote.
pub fn score_books(
    cfg: &Config,
    books: &Map<String, Value>,
    fx: &Value,
    now_ms: i64,
    coins: &[String],
) -> Result<Value> {
    assert_shared_caps(cfg)?;
    let notional = per_venue_notional(cfg, None)?;
    let fresh_ms = quote_freshness_ms(cfg);
    let mut rows = Vec::new();
    let mut locked_rows = Vec::new();
    for coin in coins {
        if is_banned_from_cfg(coin, cfg) {
            rows.push(skip_row(coin, "", "", "blacklist", None));
            continue;
        }
        for (left_name, right_name) in PAIRS {
            if is_locked_hl_okx(left_name, right_name) {
                rows.push(skip_row(
                    coin,
                    left_name,
                    right_name,
                    "locked_hl_okx_refused",
                    None,
                ));
                continue;
            }
            rows.push(score_pair(
                cfg, books, fx, now_ms, fresh_ms, notional, coin, left_name, right_name, false,
            )?);
        }
        locked_rows.push(score_pair(
            cfg, books, fx, now_ms, fresh_ms, notional, coin, "hl", "okx", true,
        )?);
    }
    Ok(json!({
        "measurement": BOOK_NOTE,
        "executable_book": true,
        "hourly_close": false,
        "mark_last_oracle": false,
        "notional_usd_per_venue": notional,
        "notional_source": "capital_usd/2 * leverage, shared wrapper, not raised",
        "quote_freshness_ms": fresh_ms,
        "fx_rule": "Kraken public USDT/USD and USDC/USD bid/ask. Missing FX skips the bucket. 1.0 is not assumed. Same-quote pairs are not crossed through the FX spread.",
        "hurdle_rule": "Other pairs use 2*(taker_a+taker_b)+4*1+2. The 4 bp slip and 2 bp buffer stay in the hurdle even though the walk already pays the book. Locked HL+OKX uses 32 bps for BTC/ETH/SOL and 40 bps otherwise, plus the existing 2 bp depth multiple. It is not passed to cross_venue_basis or cross_venue_funding.",
        "maker_not_used": true,
        "orders_submitted": false,
        "rows": rows,
        "locked_hl_okx_rows": locked_rows,
    }))
}

fn score_pair(
    cfg: &Config,
    books: &Map<String, Value>,
    fx: &Value,
    now_ms: i64,
    fresh_ms: i64,
    notional: f64,
    coin: &str,
    left_name: &str,
    right_name: &str,
    locked_hl_okx: bool,
) -> Result<Value> {
    let (left_name, right_name) = if locked_hl_okx {
        ("hl".to_string(), "okx".to_string())
    } else {
        ordered_pair_or_sorted(left_name, right_name)
    };
    if !locked_hl_okx && is_locked_hl_okx(&left_name, &right_name) {
        return Ok(skip_row(
            coin,
            &left_name,
            &right_name,
            "locked_hl_okx_refused",
            None,
        ));
    }
    let hurdle = if locked_hl_okx {
        entry_threshold_bps(cfg, coin)
    } else {
        let cost = pair_cost(get_venue(&left_name)?, get_venue(&right_name)?, None, None)?;
        cost["entry_hurdle_bps"].as_f64().unwrap_or(0.0)
    };
    let formula = if locked_hl_okx {
        format!("locked HL+OKX entry {} bps", py_sig4(hurdle))
    } else {
        pair_cost(get_venue(&left_name)?, get_venue(&right_name)?, None, None)?["formula"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    let Some(left) = load_book(books, &left_name, coin) else {
        return Ok(skip_row(
            coin,
            &left_name,
            &right_name,
            "missing_book",
            Some(hurdle),
        ));
    };
    let Some(right) = load_book(books, &right_name, coin) else {
        return Ok(skip_row(
            coin,
            &left_name,
            &right_name,
            "missing_book",
            Some(hurdle),
        ));
    };
    if left.get("error").is_some_and(|v| !v.is_null())
        || right.get("error").is_some_and(|v| !v.is_null())
    {
        return Ok(skip_row(
            coin,
            &left_name,
            &right_name,
            "book_error",
            Some(hurdle),
        ));
    }
    if left.get("size_known").and_then(|v| v.as_bool()) == Some(false)
        || right.get("size_known").and_then(|v| v.as_bool()) == Some(false)
    {
        return Ok(skip_row(
            coin,
            &left_name,
            &right_name,
            "size_unit_unknown",
            Some(hurdle),
        ));
    }
    let lq = left.get("quote").and_then(|v| v.as_str()).unwrap_or("");
    let rq = right.get("quote").and_then(|v| v.as_str()).unwrap_or("");
    if lq.is_empty() || rq.is_empty() {
        return Ok(skip_row(
            coin,
            &left_name,
            &right_name,
            "missing_quote",
            Some(hurdle),
        ));
    }
    let same = lq == rq;
    if !same || lq != "USD" {
        for quote in [lq, rq] {
            if quote != "USD" && fx_of(fx, quote).is_none() {
                return Ok(skip_row(
                    coin,
                    &left_name,
                    &right_name,
                    &format!("missing_{}_fx", quote.to_lowercase()),
                    Some(hurdle),
                ));
            }
            if quote != "USD" {
                let top = fx_of(fx, quote).unwrap();
                let need = notional / top.bid;
                if top.bid_size_quote + 1e-6 < need || top.ask_size_quote + 1e-6 < need {
                    return Ok(skip_row(
                        coin,
                        &left_name,
                        &right_name,
                        &format!("{}_fx_top_smaller_than_notional", quote.to_lowercase()),
                        Some(hurdle),
                    ));
                }
            }
        }
    }
    let lb = book_side(left, "bids");
    let la = book_side(left, "asks");
    let rb = book_side(right, "bids");
    let ra = book_side(right, "asks");
    if lb.is_empty() || la.is_empty() || rb.is_empty() || ra.is_empty() {
        return Ok(skip_row(
            coin,
            &left_name,
            &right_name,
            "empty_book",
            Some(hurdle),
        ));
    }
    if lb[0].px >= la[0].px || rb[0].px >= ra[0].px {
        return Ok(skip_row(
            coin,
            &left_name,
            &right_name,
            "crossed_book",
            Some(hurdle),
        ));
    }
    let stale = |book: &Value| -> (bool, Value) {
        match book.get("exchange_ts_ms").and_then(json_i64) {
            Some(ts) => {
                let age = now_ms - ts;
                (age > fresh_ms || age < -60_000, json!(age))
            }
            None => (false, Value::Null),
        }
    };
    let (left_stale, left_age) = stale(left);
    let (right_stale, right_age) = stale(right);
    let arrival_only = left.get("exchange_ts_ms").is_none()
        || left.get("exchange_ts_ms").is_some_and(|v| v.is_null())
        || right.get("exchange_ts_ms").is_none()
        || right.get("exchange_ts_ms").is_some_and(|v| v.is_null());
    let buy_left = direction(&la, &rb, lq, rq, fx, notional, same);
    let buy_right = direction(&ra, &lb, rq, lq, fx, notional, same);
    let best_fillable = match (
        buy_left.fillable.then_some(buy_left.edge_bps).flatten(),
        buy_right.fillable.then_some(buy_right.edge_bps).flatten(),
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        _ => None,
    };
    let top = top_edge(&lb, &la, &rb, &ra, lq, rq, fx);
    let fresh_ok = !left_stale && !right_stale;
    let volume_supports = |book: &Value| -> Option<bool> {
        let published = book.get("quote_volume_24h").and_then(json_f64)?;
        Some(published + 1e-6 >= notional)
    };
    // Published 24h volume below the shared notional does not show that this
    // venue traded the required size. A missing volume field is not a zero
    // and does not, by itself, veto the row.
    let volume_ok = volume_supports(left).unwrap_or(true) && volume_supports(right).unwrap_or(true);
    let clears =
        fresh_ok && volume_ok && best_fillable.map(|e| e + 1e-9 >= hurdle).unwrap_or(false);
    let mut depth_ok = Value::Null;
    let mut clears_with_depth = clears;
    if locked_hl_okx {
        // losh: buy OKX ask, sell HL bid. lhso: buy HL ask, sell OKX bid.
        // The books here are ordered hl (left) / okx (right) for this branch.
        let okx_touch_ask = ra.first().map(|lv| lv.px).unwrap_or(0.0);
        let okx_touch_bid = rb.first().map(|lv| lv.px).unwrap_or(0.0);
        let hl_touch_ask = la.first().map(|lv| lv.px).unwrap_or(0.0);
        let hl_touch_bid = lb.first().map(|lv| lv.px).unwrap_or(0.0);
        let okx_ask_depth = depth_within_bps(&ra, okx_touch_ask, 2.0, "ask");
        let okx_bid_depth = depth_within_bps(&rb, okx_touch_bid, 2.0, "bid");
        let hl_ask_depth = depth_within_bps(&la, hl_touch_ask, 2.0, "ask");
        let hl_bid_depth = depth_within_bps(&lb, hl_touch_bid, 2.0, "bid");
        let general = cfg.risk.depth_multiple_general;
        let sol_mult = if coin == "SOL" {
            Some(cfg.risk.sol_depth_2bps_multiple)
        } else {
            None
        };
        let to_usd = |quote: &str, amount: f64| -> Option<f64> {
            if quote == "USD" {
                return Some(amount);
            }
            Some(amount * fx_of(fx, quote)?.bid)
        };
        let hl_bid_usd = to_usd(lq, hl_bid_depth);
        let hl_ask_usd = to_usd(lq, hl_ask_depth);
        let okx_bid_usd = to_usd(rq, okx_bid_depth);
        let okx_ask_usd = to_usd(rq, okx_ask_depth);
        let need = sol_mult.unwrap_or(general) * notional;
        let losh_depth = match (okx_ask_usd, hl_bid_usd) {
            (Some(a), Some(b)) => Some(a.min(b)),
            _ => None,
        };
        let lhso_depth = match (hl_ask_usd, okx_bid_usd) {
            (Some(a), Some(b)) => Some(a.min(b)),
            _ => None,
        };
        let depth_pass = losh_depth.map(|d| d >= need - 1e-6).unwrap_or(false)
            || lhso_depth.map(|d| d >= need - 1e-6).unwrap_or(false);
        let depth_usd_known = losh_depth.is_some() && lhso_depth.is_some();
        clears_with_depth = clears && depth_pass && depth_usd_known;
        depth_ok = json!({
            "band_bps": 2.0,
            "multiple": sol_mult.unwrap_or(general),
            "need_usd": need,
            "hl_bid_depth_quote": hl_bid_depth,
            "hl_ask_depth_quote": hl_ask_depth,
            "okx_bid_depth_quote": okx_bid_depth,
            "okx_ask_depth_quote": okx_ask_depth,
            "hl_bid_depth_usd": hl_bid_usd,
            "hl_ask_depth_usd": hl_ask_usd,
            "okx_bid_depth_usd": okx_bid_usd,
            "okx_ask_depth_usd": okx_ask_usd,
            "passes_existing_depth_rule": depth_pass,
            "depth_is_quote_currency": true,
        });
    }
    let distance = best_fillable.or(top).map(|e| hurdle - e);
    let mut row = json!({
        "coin": coin,
        "left": left_name,
        "right": right_name,
        "pair": format!("{left_name}/{right_name}"),
        "status": "scored",
        "locked_hl_okx": locked_hl_okx,
        "executable_book": true,
        "price_kind": "bid_ask",
        "hourly_close": false,
        "hurdle_bps": hurdle,
        "formula": formula,
        "all_in_note": "Entry hurdle is unchanged. A clear means the walked book edge is at least that hurdle. Fees are not subtracted a second time.",
        "notional_usd": notional,
        "buy_left_sell_right_bps": buy_left.edge_bps,
        "buy_left_fillable": buy_left.fillable,
        "buy_right_sell_left_bps": buy_right.edge_bps,
        "buy_right_fillable": buy_right.fillable,
        "best_fillable_edge_bps": best_fillable,
        "top_of_book_edge_bps": top,
        "top_of_book_is_not_shared_notional": true,
        "distance_to_hurdle_bps": distance,
        "stale": left_stale || right_stale,
        "left_age_ms": left_age,
        "right_age_ms": right_age,
        "freshness": if arrival_only { "response_arrival_only" } else if left_stale || right_stale { "stale_exchange_clock" } else { "exchange_clock" },
        "clears_shared_notional": if locked_hl_okx { clears_with_depth && volume_ok } else { clears },
        "depth_2bps": depth_ok,
        "orders_submitted": false,
        "maker_not_used": true,
        "fill_rule": "walk public asks on the buy leg and bids on the sell leg until the shared per-venue notional is filled; one snapshot, not a backtest",
        "left_symbol": left.get("symbol").cloned().unwrap_or(Value::Null),
        "right_symbol": right.get("symbol").cloned().unwrap_or(Value::Null),
        "left_best_bid": lb[0].px,
        "left_best_ask": la[0].px,
        "right_best_bid": rb[0].px,
        "right_best_ask": ra[0].px,
        "left_levels": {"bids": lb.len(), "asks": la.len()},
        "right_levels": {"bids": rb.len(), "asks": ra.len()},
    });
    if let Some(obj) = row.as_object_mut() {
        obj.insert(
            "quote_volume_24h_left".into(),
            left.get("quote_volume_24h").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "quote_volume_24h_right".into(),
            right
                .get("quote_volume_24h")
                .cloned()
                .unwrap_or(Value::Null),
        );
        obj.insert("volume_supports_shared_notional".into(), json!(volume_ok));
    }
    Ok(row)
}

fn push_levels(out: &mut Vec<Level>, px: Option<f64>, sz: Option<f64>, mult: f64) {
    if let Some(lv) = level(px, sz, mult) {
        out.push(lv);
    }
}

fn parse_okx_rows(rows: &[Value], mult: f64) -> Vec<Level> {
    let mut out = Vec::new();
    for row in rows {
        let arr = row.as_array();
        let Some(arr) = arr else { continue };
        push_levels(&mut out, pos(arr.first()), pos(arr.get(1)), mult);
    }
    out
}

fn book_value(
    venue: &str,
    coin: &str,
    symbol: &str,
    quote: &str,
    bids: Vec<Level>,
    asks: Vec<Level>,
    ts: Option<i64>,
    size_note: &str,
    source: &str,
) -> Value {
    let (bids, asks) = sort_book(bids, asks);
    json!({
        "venue": venue,
        "coin": coin,
        "symbol": symbol,
        "quote": quote,
        "bids": levels_json(&bids),
        "asks": levels_json(&asks),
        "exchange_ts_ms": ts,
        "size_known": true,
        "size_note": size_note,
        "source": source,
        "error": null,
        "executable_book": true,
        "price_kind": "bid_ask",
    })
}

fn error_book(venue: &str, coin: &str, symbol: &str, err: String) -> Value {
    json!({
        "venue": venue,
        "coin": coin,
        "symbol": symbol,
        "bids": [],
        "asks": [],
        "size_known": false,
        "error": err,
        "executable_book": false,
        "price_kind": "bid_ask",
    })
}

fn symbol_for(coin: &str, venue: &str) -> String {
    let coin = coin.to_uppercase();
    match venue {
        "okx" => format!("{coin}-USDT-SWAP"),
        "bitget" => format!("{coin}USDT"),
        "gate" => format!("{coin}_USDT"),
        "hl" => coin,
        "kraken" => {
            if coin == "BTC" {
                "PF_XBTUSD".into()
            } else {
                format!("PF_{coin}USD")
            }
        }
        "dydx" => format!("{coin}-USD"),
        _ => coin,
    }
}

fn fetch_one(http: &PublicClient, coin: &str, venue: &str) -> Value {
    let symbol = symbol_for(coin, venue);
    let timeout = Duration::from_secs(20);
    let result = (|| -> Result<Value> {
        match venue {
            "okx" => {
                let inst = http.get_json(
                    &format!("https://www.okx.com/api/v5/public/instruments?instType=SWAP&instId={symbol}"),
                    timeout,
                )?;
                let row = inst
                    .get("data")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .cloned()
                    .context("okx instrument missing")?;
                let ct_ccy = row.get("ctValCcy").and_then(|v| v.as_str()).unwrap_or("");
                if !ct_ccy.eq_ignore_ascii_case(coin) {
                    anyhow::bail!("okx ctValCcy {ct_ccy} is not {coin}");
                }
                let mult = pos(row.get("ctVal")).context("okx ctVal missing")?;
                let book = http.get_json(
                    &format!("https://www.okx.com/api/v5/market/books?instId={symbol}&sz=400"),
                    timeout,
                )?;
                let data = book
                    .get("data")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .context("okx book missing")?;
                let bids = parse_okx_rows(
                    data.get("bids")
                        .and_then(|v| v.as_array())
                        .map(|a| a.as_slice())
                        .unwrap_or(&[]),
                    mult,
                );
                let asks = parse_okx_rows(
                    data.get("asks")
                        .and_then(|v| v.as_array())
                        .map(|a| a.as_slice())
                        .unwrap_or(&[]),
                    mult,
                );
                let ts = json_i64(data.get("ts").unwrap_or(&Value::Null));
                Ok(book_value(
                    venue,
                    coin,
                    &symbol,
                    "USDT",
                    bids,
                    asks,
                    ts,
                    &format!("OKX books sz * ctVal {mult} {ct_ccy}"),
                    "https://www.okx.com/api/v5/market/books",
                ))
            }
            "bitget" => {
                let meta = http.get_json(
                    &format!("https://api.bitget.com/api/v2/mix/market/contracts?productType=USDT-FUTURES&symbol={symbol}"),
                    timeout,
                )?;
                let row = meta
                    .get("data")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .context("bitget contract missing")?;
                if row.get("symbolStatus").and_then(|v| v.as_str()) != Some("normal") {
                    anyhow::bail!("bitget {symbol} not normal");
                }
                let taker =
                    pos(row.get("takerFeeRate")).context("bitget taker missing")? * 10_000.0;
                if (taker - 6.0).abs() > 0.01 {
                    anyhow::bail!(
                        "bitget taker {taker} bps does not match the cited 6.0; book not scored"
                    );
                }
                let book = http.get_json(
                    &format!("https://api.bitget.com/api/v2/mix/market/orderbook?symbol={symbol}&productType=USDT-FUTURES&limit=100"),
                    timeout,
                )?;
                let data = book.get("data").context("bitget book missing")?;
                let mut bids = Vec::new();
                let mut asks = Vec::new();
                for row in data
                    .get("bids")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    let arr = row.as_array();
                    let Some(arr) = arr else { continue };
                    push_levels(&mut bids, pos(arr.first()), pos(arr.get(1)), 1.0);
                }
                for row in data
                    .get("asks")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    let arr = row.as_array();
                    let Some(arr) = arr else { continue };
                    push_levels(&mut asks, pos(arr.first()), pos(arr.get(1)), 1.0);
                }
                let ts = json_i64(data.get("ts").unwrap_or(&Value::Null));
                Ok(book_value(venue, coin, &symbol, "USDT", bids, asks, ts, "Bitget v2 mix orderbook size is base coin. The contract sizeMultiplier is the order step, not a face value. Taker on this contract matched 6.0 bps.", "https://api.bitget.com/api/v2/mix/market/orderbook"))
            }
            "gate" => {
                let meta = http.get_json(
                    &format!("https://api.gateio.ws/api/v4/futures/usdt/contracts/{symbol}"),
                    timeout,
                )?;
                if meta.get("in_delisting").and_then(|v| v.as_bool()) == Some(true) {
                    anyhow::bail!("gate {symbol} delisting");
                }
                let taker =
                    pos(meta.get("taker_fee_rate")).context("gate taker missing")? * 10_000.0;
                if (taker - 7.5).abs() > 0.01 {
                    anyhow::bail!(
                        "gate taker {taker} bps does not match the cited 7.5; book not scored"
                    );
                }
                let quanto = pos(meta.get("quanto_multiplier")).context("gate quanto missing")?;
                let book = http.get_json(
                    &format!("https://api.gateio.ws/api/v4/futures/usdt/order_book?contract={symbol}&limit=100"),
                    timeout,
                )?;
                let mut bids = Vec::new();
                let mut asks = Vec::new();
                for row in book
                    .get("bids")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    push_levels(&mut bids, pos(row.get("p")), pos(row.get("s")), quanto);
                }
                for row in book
                    .get("asks")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    push_levels(&mut asks, pos(row.get("p")), pos(row.get("s")), quanto);
                }
                let ts = json_f64(book.get("current_us").unwrap_or(&Value::Null))
                    .map(|us| us as i64 / 1000)
                    .or_else(|| {
                        json_f64(book.get("current").unwrap_or(&Value::Null))
                            .map(|s| (s * 1000.0) as i64)
                    });
                Ok(book_value(
                    venue,
                    coin,
                    &symbol,
                    "USDT",
                    bids,
                    asks,
                    ts,
                    &format!(
                        "Gate order size * quanto_multiplier {quanto}. Taker matched 7.5 bps."
                    ),
                    "https://api.gateio.ws/api/v4/futures/usdt/order_book",
                ))
            }
            "hl" => {
                let book = http.post_json(
                    "https://api.hyperliquid.xyz/info",
                    &json!({"type": "l2Book", "coin": symbol}),
                    timeout,
                )?;
                let levels = book
                    .get("levels")
                    .and_then(|v| v.as_array())
                    .context("hl book missing")?;
                let mut bids = Vec::new();
                let mut asks = Vec::new();
                for row in levels
                    .first()
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    push_levels(&mut bids, pos(row.get("px")), pos(row.get("sz")), 1.0);
                }
                for row in levels
                    .get(1)
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    push_levels(&mut asks, pos(row.get("px")), pos(row.get("sz")), 1.0);
                }
                let ts = json_i64(book.get("time").unwrap_or(&Value::Null));
                Ok(book_value(venue, coin, &symbol, "USDC", bids, asks, ts, "Hyperliquid l2Book sz is base coin. The public book returns 20 levels. If those levels cannot fill the shared notional, the row does not clear.", "https://api.hyperliquid.xyz/info l2Book"))
            }
            "kraken" => {
                let book = http.get_json(
                    &format!(
                        "https://futures.kraken.com/derivatives/api/v3/orderbook?symbol={symbol}"
                    ),
                    timeout,
                )?;
                if book.get("result").and_then(|v| v.as_str()) != Some("success") {
                    anyhow::bail!("kraken orderbook result not success");
                }
                let ob = book.get("orderBook").context("kraken orderBook missing")?;
                let mut bids = Vec::new();
                let mut asks = Vec::new();
                for row in ob
                    .get("bids")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    let arr = row.as_array();
                    let Some(arr) = arr else { continue };
                    push_levels(&mut bids, pos(arr.first()), pos(arr.get(1)), 1.0);
                }
                for row in ob
                    .get("asks")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    let arr = row.as_array();
                    let Some(arr) = arr else { continue };
                    push_levels(&mut asks, pos(arr.first()), pos(arr.get(1)), 1.0);
                }
                let ts = book.get("serverTime").and_then(|v| {
                    json_i64(v).or_else(|| {
                        v.as_str().and_then(|s| {
                            chrono::DateTime::parse_from_rfc3339(s)
                                .ok()
                                .map(|dt| dt.timestamp_millis())
                        })
                    })
                });
                Ok(book_value(venue, coin, &symbol, "USD", bids, asks, ts, "Kraken futures orderbook size is base coin. Bids are sorted by price descending so a far bid is not treated as the touch.", "https://futures.kraken.com/derivatives/api/v3/orderbook"))
            }
            "dydx" => {
                let book = http.get_json(
                    &format!("https://indexer.dydx.trade/v4/orderbooks/perpetualMarket/{symbol}"),
                    timeout,
                )?;
                let mut bids = Vec::new();
                let mut asks = Vec::new();
                for row in book
                    .get("bids")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    push_levels(&mut bids, pos(row.get("price")), pos(row.get("size")), 1.0);
                }
                for row in book
                    .get("asks")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    push_levels(&mut asks, pos(row.get("price")), pos(row.get("size")), 1.0);
                }
                Ok(book_value(venue, coin, &symbol, "USD", bids, asks, None, "dYdX indexer order book size is base coin. This response has no exchange timestamp in the payload read here, so freshness is response arrival only.", "https://indexer.dydx.trade/v4/orderbooks/perpetualMarket"))
            }
            _ => anyhow::bail!("no public book reader for {venue}"),
        }
    })();
    match result {
        Ok(v) => v,
        Err(err) => error_book(venue, coin, &symbol, err.to_string()),
    }
}

fn fetch_fx(http: &PublicClient) -> Value {
    let timeout = Duration::from_secs(20);
    let doc = match http.get_json(
        "https://api.kraken.com/0/public/Ticker?pair=USDTZUSD,USDCUSD",
        timeout,
    ) {
        Ok(v) => v,
        Err(err) => {
            return json!({"error": err.to_string(), "USDT": null, "USDC": null});
        }
    };
    let result = doc.get("result").cloned().unwrap_or(json!({}));
    let mut out = Map::new();
    if let Some(obj) = result.as_object() {
        for (key, row) in obj {
            let upper = key.to_uppercase();
            let quote = if upper.contains("USDT") {
                "USDT"
            } else if upper.contains("USDC") {
                "USDC"
            } else {
                continue;
            };
            let ask = row.get("a").and_then(|v| v.as_array());
            let bid = row.get("b").and_then(|v| v.as_array());
            out.insert(
                quote.into(),
                json!({
                    "pair_key": key,
                    "bid": bid.and_then(|a| pos(a.first())),
                    "ask": ask.and_then(|a| pos(a.first())),
                    "bid_size_quote": bid.and_then(|a| pos(a.get(1))),
                    "ask_size_quote": ask.and_then(|a| pos(a.get(1))),
                    "source": "https://api.kraken.com/0/public/Ticker bid/ask, not last and not 1.0",
                }),
            );
        }
    }
    if !out.contains_key("USDT") {
        out.insert("USDT".into(), Value::Null);
    }
    if !out.contains_key("USDC") {
        out.insert("USDC".into(), Value::Null);
    }
    Value::Object(out)
}

fn add_dydx_volume(http: &PublicClient, coins: &[String], books: &mut Map<String, Value>) {
    if let Ok(markets) = http.get_json(
        "https://indexer.dydx.trade/v4/perpetualMarkets",
        Duration::from_secs(20),
    ) {
        for coin in coins {
            let Some(book) = books.get_mut(&format!("dydx|{coin}")) else {
                continue;
            };
            let vol = markets
                .get("markets")
                .and_then(|v| v.get(format!("{coin}-USD")))
                .and_then(|row| row.get("volume24H"))
                .and_then(json_f64);
            if let Some(obj) = book.as_object_mut() {
                match vol {
                    Some(vol) => {
                        obj.insert("quote_volume_24h".into(), json!(vol));
                        obj.insert(
                            "volume_note".into(),
                            json!("dYdX indexer perpetualMarkets volume24H, USD. A value below the shared notional blocks a fill claim. It is not a zero price."),
                        );
                    }
                    None => {
                        obj.insert(
                            "volume_note".into(),
                            json!("dYdX volume24H was missing. It was not set to zero."),
                        );
                    }
                }
            }
        }
    }
}

pub(super) fn watch_books(cfg: &Config, coins: &[String]) -> Result<Value> {
    let http = PublicClient::new()?;
    let coins: Vec<_> = coins
        .iter()
        .filter(|coin| !is_banned_from_cfg(coin, cfg))
        .cloned()
        .collect();
    std::thread::scope(|scope| {
        let fx = scope.spawn(|| fetch_fx(&http));
        let mut jobs = Vec::new();
        for coin in &coins {
            for venue in ["okx", "bitget", "gate", "hl", "kraken", "dydx"] {
                let client = &http;
                jobs.push((
                    format!("{venue}|{coin}"),
                    scope.spawn(move || fetch_one(client, coin, venue)),
                ));
            }
        }
        let mut books = Map::new();
        for (key, job) in jobs {
            books.insert(
                key,
                job.join()
                    .map_err(|_| anyhow::anyhow!("book worker panicked"))?,
            );
        }
        add_dydx_volume(&http, &coins, &mut books);
        score_books(
            cfg,
            &books,
            &fx.join()
                .map_err(|_| anyhow::anyhow!("FX worker panicked"))?,
            chrono::Utc::now().timestamp_millis(),
            &coins,
        )
    })
}

pub fn fetch_and_score(cfg: &Config, coins: &[String], now_ms: i64) -> Result<Value> {
    let http = PublicClient::new()?;
    let mut books = Map::new();
    for coin in coins {
        if is_banned_from_cfg(coin, cfg) {
            continue;
        }
        for venue in ["okx", "bitget", "gate", "hl", "kraken", "dydx"] {
            let book = fetch_one(&http, coin, venue);
            books.insert(format!("{venue}|{coin}"), book);
        }
    }
    add_dydx_volume(&http, coins, &mut books);
    let fx = fetch_fx(&http);
    let mut scored = score_books(cfg, &books, &fx, now_ms, coins)?;
    let probes = json!({
        "bybit_orderbook": http.probe("https://api.bybit.com/v5/market/orderbook?category=linear&symbol=SOLUSDT&limit=5", Duration::from_secs(12)),
        "binance_book": http.probe("https://fapi.binance.com/fapi/v1/ticker/bookTicker?symbol=SOLUSDT", Duration::from_secs(12)),
        "binance_fee_page": http.probe("https://www.binance.com/en/fee/futureFee", Duration::from_secs(12)),
    });
    scored.as_object_mut().unwrap().insert("fx".into(), fx);
    scored
        .as_object_mut()
        .unwrap()
        .insert("probes".into(), probes);
    scored.as_object_mut().unwrap().insert(
        "skipped_venues".into(),
        json!(skipped_venues()
            .into_iter()
            .map(|(v, r)| json!({"venue": v, "reason": r}))
            .collect::<Vec<_>>()),
    );
    scored
        .as_object_mut()
        .unwrap()
        .insert("bybit".into(), json!("Bybit v5 was probed and was not scored. A 403 is not a zero book and not a zero funding rate."));
    scored
        .as_object_mut()
        .unwrap()
        .insert("clock".into(), clocks(now_ms));
    // Drop the raw books from the returned score; the rows carry the touch.
    // Keep a compact touch list so a reviewer can see the prices without the full ladder.
    let mut touches = Vec::new();
    for (key, book) in &books {
        touches.push(json!({
            "key": key,
            "symbol": book.get("symbol").cloned().unwrap_or(Value::Null),
            "quote": book.get("quote").cloned().unwrap_or(Value::Null),
            "error": book.get("error").cloned().unwrap_or(Value::Null),
            "best_bid": book.get("bids").and_then(|v| v.as_array()).and_then(|a| a.first()).cloned(),
            "best_ask": book.get("asks").and_then(|v| v.as_array()).and_then(|a| a.first()).cloned(),
            "bid_levels": book.get("bids").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
            "ask_levels": book.get("asks").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
            "exchange_ts_ms": book.get("exchange_ts_ms").cloned().unwrap_or(Value::Null),
            "size_note": book.get("size_note").cloned().unwrap_or(Value::Null),
            "source": book.get("source").cloned().unwrap_or(Value::Null),
        }));
    }
    scored
        .as_object_mut()
        .unwrap()
        .insert("touches".into(), json!(touches));
    Ok(scored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_config;
    use serde_json::Map;

    fn cfg() -> Config {
        load_config(None).unwrap()
    }

    fn book(venue: &str, coin: &str, quote: &str, bids: &[[f64; 2]], asks: &[[f64; 2]]) -> Value {
        json!({
            "venue": venue,
            "coin": coin,
            "symbol": format!("{coin}-{venue}"),
            "quote": quote,
            "bids": bids,
            "asks": asks,
            "exchange_ts_ms": 1_700_000_000_000i64,
            "size_known": true,
            "error": null,
        })
    }

    fn fx_ok() -> Value {
        json!({
            "USDT": {"bid": 0.9998, "ask": 0.9999, "bid_size_quote": 5_000_000.0, "ask_size_quote": 5_000_000.0},
            "USDC": {"bid": 0.9998, "ask": 0.9999, "bid_size_quote": 5_000_000.0, "ask_size_quote": 5_000_000.0}
        })
    }

    #[test]
    fn kraken_far_bid_is_not_the_touch() {
        let (bids, asks) = sort_book(
            vec![
                Level {
                    px: 0.01,
                    sz_base: 20_000.0,
                },
                Level {
                    px: 70.23,
                    sz_base: 170.0,
                },
            ],
            vec![
                Level {
                    px: 498.0,
                    sz_base: 2.0,
                },
                Level {
                    px: 70.25,
                    sz_base: 33.0,
                },
            ],
        );
        assert!((bids[0].px - 70.23).abs() < 1e-9);
        assert!((asks[0].px - 70.25).abs() < 1e-9);
    }

    #[test]
    fn okx_contract_multiplier_is_applied_before_notional() {
        let lv = level(Some(100.0), Some(10.0), 0.01).unwrap();
        assert!((lv.sz_base - 0.1).abs() < 1e-12);
        let vwap = walk_vwap(&[lv], 10.0, Some).unwrap();
        assert!((vwap - 100.0).abs() < 1e-9);
        assert!(walk_vwap(
            &[Level {
                px: 100.0,
                sz_base: 0.05
            }],
            10.0,
            Some
        )
        .is_none());
    }

    #[test]
    fn thin_book_does_not_clear_and_missing_fx_skips() {
        let cfg = cfg();
        let now = 1_700_000_000_000i64;
        let mut books = Map::new();
        // 1 SOL at the touch cannot fill 10_000 USD.
        books.insert(
            "okx|SOL".into(),
            book("okx", "SOL", "USDT", &[[70.0, 1.0]], &[[70.01, 1.0]]),
        );
        books.insert(
            "bitget|SOL".into(),
            book("bitget", "SOL", "USDT", &[[80.0, 1.0]], &[[80.01, 1.0]]),
        );
        let scored = score_books(&cfg, &books, &fx_ok(), now, &["SOL".into()]).unwrap();
        let row = scored["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["pair"] == "okx/bitget" && r["coin"] == "SOL")
            .unwrap();
        assert_eq!(row["clears_shared_notional"], false);
        assert_eq!(row["status"], "scored");
        assert!(row["hurdle_bps"].as_f64().unwrap() > 27.0);
        assert!(
            row["top_of_book_edge_bps"].as_f64().unwrap() > row["hurdle_bps"].as_f64().unwrap()
        );
        let mut no_fx = Map::new();
        no_fx.insert(
            "okx|SOL".into(),
            book(
                "okx",
                "SOL",
                "USDT",
                &[[70.0, 10_000.0]],
                &[[70.2, 10_000.0]],
            ),
        );
        no_fx.insert(
            "hl|SOL".into(),
            book(
                "hl",
                "SOL",
                "USDC",
                &[[71.0, 10_000.0]],
                &[[71.2, 10_000.0]],
            ),
        );
        let skipped = score_books(&cfg, &no_fx, &json!({}), now, &["SOL".into()]).unwrap();
        let locked = &skipped["locked_hl_okx_rows"].as_array().unwrap()[0];
        assert_eq!(locked["status"], "skipped");
        assert!(locked["skip_reason"].as_str().unwrap().contains("fx"));
        assert!(skipped["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["pair"] != "hl/okx" || r["status"] == "skipped"));
    }

    #[test]
    fn deep_same_quote_book_clears_only_at_its_own_hurdle() {
        let cfg = cfg();
        let now = 1_700_000_000_000i64;
        let mut books = Map::new();
        // Buy OKX at 100, sell Bitget at 101. Each local book is not crossed.
        books.insert(
            "okx|SOL".into(),
            book("okx", "SOL", "USDT", &[[99.9, 500.0]], &[[100.0, 500.0]]),
        );
        books.insert(
            "bitget|SOL".into(),
            book(
                "bitget",
                "SOL",
                "USDT",
                &[[101.0, 500.0]],
                &[[101.1, 500.0]],
            ),
        );
        let scored = score_books(&cfg, &books, &fx_ok(), now, &["SOL".into()]).unwrap();
        let row = scored["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["coin"] == "SOL" && r["pair"] == "okx/bitget")
            .unwrap();
        assert_eq!(row["clears_shared_notional"], true);
        assert!((row["hurdle_bps"].as_f64().unwrap() - 28.0).abs() < 1e-9);
        assert!(row["best_fillable_edge_bps"].as_f64().unwrap() > 28.0);
        // About 10 bps, deep enough, still under the 28 bp hurdle.
        let mut tight = Map::new();
        tight.insert(
            "okx|SOL".into(),
            book("okx", "SOL", "USDT", &[[99.95, 500.0]], &[[100.0, 500.0]]),
        );
        tight.insert(
            "bitget|SOL".into(),
            book(
                "bitget",
                "SOL",
                "USDT",
                &[[100.05, 500.0]],
                &[[100.10, 500.0]],
            ),
        );
        let tight_score = score_books(&cfg, &tight, &fx_ok(), now, &["SOL".into()]).unwrap();
        let tight_row = tight_score["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["coin"] == "SOL" && r["pair"] == "okx/bitget")
            .unwrap();
        assert_eq!(tight_row["clears_shared_notional"], false);
        assert!(tight_row["best_fillable_edge_bps"].as_f64().unwrap() < 28.0);
        books
            .get_mut("okx|SOL")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("quote_volume_24h".into(), json!(400.0));
        let thin_day = score_books(&cfg, &books, &fx_ok(), now, &["SOL".into()]).unwrap();
        let blocked = thin_day["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["coin"] == "SOL" && r["pair"] == "okx/bitget")
            .unwrap();
        assert_eq!(blocked["volume_supports_shared_notional"], false);
        assert_eq!(blocked["clears_shared_notional"], false);
        assert!(blocked["best_fillable_edge_bps"].as_f64().unwrap() > 28.0);
    }

    #[test]
    fn banned_name_is_not_scored() {
        let cfg = cfg();
        let scored = score_books(&cfg, &Map::new(), &fx_ok(), 0, &["SKHYNIX".into()]).unwrap();
        let row = &scored["rows"].as_array().unwrap()[0];
        assert_eq!(row["skip_reason"], "blacklist");
        assert_eq!(row["clears_shared_notional"], false);
    }
}
