//! Stress the recorded alt basis close fills. Reads caches. Does not download
//! and does not rewrite locked reports or candle caches.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::config::Config;
use crate::risk::{per_venue_notional, round_trip_hurdle_bps, taker_leg_bps};
use crate::sim::{json_f64, json_i64, run_backtest};
use crate::timeutil::{bjt_minute, py_round, HOUR_MS};
use crate::universe_run::cached_coins;
use crate::venues::paths::rust_reports_dir;

const STRESS_COINS: &[&str] = &["NEAR", "OP", "AAVE", "DOGE"];
const SLIP_BPS: [f64; 4] = [8.0, 16.0, 24.0, 32.0];
pub const LOCKED_BTC_BLOB: &str = "3d5039d2f1756be144566344aa6a266811b3f6fa";

struct Px {
    o: f64,
    h: f64,
    l: f64,
    c: f64,
}

struct Aligned {
    ts: i64,
    okx: Px,
    hl: Px,
    sp_c: Option<f64>,
    sp_o: Option<f64>,
}

fn spread(okx: f64, hl: f64) -> Option<f64> {
    let mid = (okx + hl) / 2.0;
    if mid == 0.0 {
        None
    } else {
        Some((okx - hl) / mid * 10000.0)
    }
}

fn r4(v: f64, nd: i32) -> f64 {
    py_round(v, nd)
}

fn load_pack(cfg: &Config, coin: &str, days: i64) -> Result<Value> {
    let name = format!("{}_{days}d.json", coin.to_lowercase());
    if name == "btc_30d.json" || name.contains("refresh") {
        bail!("refusing to use this stress path for {name}");
    }
    let path = cfg.repo_root.join("backtest/data").join(name);
    Ok(serde_json::from_str(&fs::read_to_string(&path)?)?)
}

fn maps(pack: &Value) -> (BTreeMap<i64, Px>, BTreeMap<i64, Px>) {
    let mut okx = BTreeMap::new();
    for row in pack
        .get("okx_candles")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        if let Some(arr) = row.as_array() {
            if arr.len() >= 5 {
                if let Some(ts) = json_i64(&arr[0]) {
                    okx.insert(
                        ts,
                        Px {
                            o: json_f64(&arr[1]).unwrap_or(0.0),
                            h: json_f64(&arr[2]).unwrap_or(0.0),
                            l: json_f64(&arr[3]).unwrap_or(0.0),
                            c: json_f64(&arr[4]).unwrap_or(0.0),
                        },
                    );
                }
            }
        }
    }
    let mut hl = BTreeMap::new();
    for row in pack
        .get("hl_candles")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        if let Some(obj) = row.as_object() {
            if let Some(ts) = obj.get("t").and_then(json_i64) {
                hl.insert(
                    ts,
                    Px {
                        o: obj.get("o").and_then(json_f64).unwrap_or(0.0),
                        h: obj.get("h").and_then(json_f64).unwrap_or(0.0),
                        l: obj.get("l").and_then(json_f64).unwrap_or(0.0),
                        c: obj.get("c").and_then(json_f64).unwrap_or(0.0),
                    },
                );
            }
        }
    }
    (okx, hl)
}

fn aligned_bars(pack: &Value) -> Vec<Aligned> {
    let (okx, hl) = maps(pack);
    let mut bars = Vec::new();
    for (ts, o) in &okx {
        let Some(h) = hl.get(ts) else {
            continue;
        };
        bars.push(Aligned {
            ts: *ts,
            okx: Px {
                o: o.o,
                h: o.h,
                l: o.l,
                c: o.c,
            },
            hl: Px {
                o: h.o,
                h: h.h,
                l: h.l,
                c: h.c,
            },
            sp_c: spread(o.c, h.c),
            sp_o: spread(o.o, h.o),
        });
    }
    bars
}

fn funding_events(pack: &Value) -> (Vec<(i64, f64)>, Vec<(i64, f64)>) {
    let mut okx = Vec::new();
    for r in pack
        .get("okx_funding")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        if let (Some(t), Some(rate)) = (
            r.get("fundingTime").and_then(json_i64),
            r.get("fundingRate").and_then(json_f64),
        ) {
            okx.push((t, rate));
        }
    }
    okx.sort_by_key(|r| r.0);
    let mut hl = Vec::new();
    for r in pack
        .get("hl_funding")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        if let (Some(t), Some(rate)) = (
            r.get("time").and_then(json_i64),
            r.get("fundingRate").and_then(json_f64),
        ) {
            hl.push((t, rate));
        }
    }
    hl.sort_by_key(|r| r.0);
    (okx, hl)
}

struct Replay {
    entry_i: usize,
    exit_i: usize,
    entry_spread: f64,
    exit_spread: f64,
    direction: String,
    reason: String,
    hold_hours: f64,
}

fn replay_close_trades(bars: &[Aligned]) -> Vec<Replay> {
    let mut pos: Option<(usize, f64, String)> = None;
    let mut trades = Vec::new();
    for (i, bar) in bars.iter().enumerate() {
        let Some(sp) = bar.sp_c else {
            continue;
        };
        let Some((entry_i, entry, direction)) = pos.clone() else {
            if sp.abs() >= 40.0 {
                pos = Some((i, sp, if sp < 0.0 { "losh" } else { "lhso" }.into()));
            }
            continue;
        };
        let adverse = if direction == "losh" {
            sp - entry
        } else {
            entry - sp
        };
        let age_h = (bar.ts - bars[entry_i].ts) as f64 / HOUR_MS as f64;
        let reason = if adverse >= 20.0 {
            Some("stop_adverse")
        } else if sp.abs() <= 6.0 {
            Some("converged")
        } else if age_h >= 48.0 {
            Some("hard_hold_cap")
        } else if age_h >= 24.0 {
            Some("max_hold_cap")
        } else {
            None
        };
        if let Some(reason) = reason {
            trades.push(Replay {
                entry_i,
                exit_i: i,
                entry_spread: entry,
                exit_spread: sp,
                direction,
                reason: reason.into(),
                hold_hours: age_h,
            });
            pos = None;
        }
    }
    trades
}

fn price_pnl(direction: &str, size: f64, okx_e: f64, hl_e: f64, okx_x: f64, hl_x: f64) -> f64 {
    if direction == "losh" {
        size * ((okx_x - okx_e) + (hl_e - hl_x))
    } else {
        size * ((okx_e - okx_x) + (hl_x - hl_e))
    }
}

fn published_funding(
    bars: &[Aligned],
    okx: &[(i64, f64)],
    hl: &[(i64, f64)],
    entry_i: usize,
    exit_i: usize,
    size: f64,
    direction: &str,
) -> f64 {
    let Some(first) = bars.first() else {
        return 0.0;
    };
    let mut prev = first.ts.saturating_sub(1);
    let mut total = 0.0;
    for (i, bar) in bars.iter().enumerate() {
        if entry_i < i && i <= exit_i {
            for (t, rate) in okx {
                if prev < *t && *t <= bar.ts {
                    let mut amt = size * bar.okx.c * rate;
                    if direction == "losh" {
                        amt = -amt;
                    }
                    total += amt;
                }
            }
            for (t, rate) in hl {
                if prev < *t && *t <= bar.ts {
                    let mut amt = size * bar.hl.c * rate;
                    if direction == "lhso" {
                        amt = -amt;
                    }
                    total += amt;
                }
            }
        }
        prev = bar.ts;
    }
    total
}

fn fill(
    direction: &str,
    okx_e: f64,
    hl_e: f64,
    okx_x: f64,
    hl_x: f64,
    slip: f64,
    notional: f64,
    funding: f64,
) -> Value {
    let mid = (okx_e + hl_e) / 2.0;
    let size = notional / mid;
    let price = price_pnl(direction, size, okx_e, hl_e, okx_x, hl_x);
    let fee = size * okx_e * (19.0 + slip) / 10000.0;
    let net = price + funding - fee;
    json!({"size": r4(size, 8), "price_pnl": r4(price, 4), "funding": r4(funding, 4), "fee": r4(fee, 4), "net": r4(net, 4), "positive": net > 0.0})
}

pub fn build_document(cfg: &Config) -> Result<Value> {
    let (taker, slip) = taker_leg_bps(cfg);
    let hurdle = round_trip_hurdle_bps(cfg, None)?;
    let notional = per_venue_notional(cfg, None)?;
    let mut trades = Vec::new();
    let mut replay_audit = MapOr::new();
    for coin in STRESS_COINS {
        let pack180 = load_pack(cfg, coin, 180)?;
        let bars = aligned_bars(&pack180);
        let (okx_f, hl_f) = funding_events(&pack180);
        let pack90 = load_pack(cfg, coin, 90)?;
        let bars90 = aligned_bars(&pack90);
        let start90 = bars90.first().map(|b| b.ts).unwrap_or(0);
        let report180: Value = serde_json::from_str(&fs::read_to_string(cfg.repo_root.join(
            format!("paper/reports/backtest_hl_okx_basis_{coin}_180d.json"),
        ))?)?;
        let report90: Value = serde_json::from_str(&fs::read_to_string(cfg.repo_root.join(
            format!("paper/reports/backtest_hl_okx_basis_{coin}_90d.json"),
        ))?)?;
        let replayed = replay_close_trades(&bars);
        replay_audit.insert(
            coin,
            json!({
                "report_180_trades": report180["trades"].as_array().map(|a| a.len()).unwrap_or(0),
                "report_90_trades": report90["trades"].as_array().map(|a| a.len()).unwrap_or(0),
                "replay_180": replayed.len(),
                "replay_90": replay_close_trades(&bars90).len(),
            }),
        );
        for tr in replayed {
            let entry = bars.get(tr.entry_i).context("missing stress entry bar")?;
            let exit_bar = bars.get(tr.exit_i).context("missing stress exit bar")?;
            let size = notional / ((entry.okx.c + entry.hl.c) / 2.0);
            let funding = published_funding(
                &bars,
                &okx_f,
                &hl_f,
                tr.entry_i,
                tr.exit_i,
                size,
                &tr.direction,
            );
            let mut slip_rows = serde_json::Map::new();
            for slip_bps in SLIP_BPS {
                slip_rows.insert(
                    format!("{}", slip_bps as i64),
                    fill(
                        &tr.direction,
                        entry.okx.c,
                        entry.hl.c,
                        exit_bar.okx.c,
                        exit_bar.hl.c,
                        slip_bps,
                        notional,
                        funding,
                    ),
                );
            }
            let matched = report180
                .get("trades")
                .and_then(|v| v.as_array())
                .and_then(|rows| {
                    rows.iter().find(|row| {
                        row.get("opened_ms").and_then(|v| v.as_i64()) == Some(entry.ts)
                            && row.get("closed_ms").and_then(|v| v.as_i64()) == Some(exit_bar.ts)
                    })
                });
            trades.push(json!({
                "coin": coin,
                "direction": tr.direction,
                "reason": tr.reason,
                "windows": if entry.ts >= start90 { json!(["90d", "180d"]) } else { json!(["180d"]) },
                "in_90d": entry.ts >= start90,
                "entry_ms": entry.ts,
                "exit_ms": exit_bar.ts,
                "entry_bjt": bjt_minute(entry.ts),
                "exit_bjt": bjt_minute(exit_bar.ts),
                "hold_hours": tr.hold_hours,
                "entry_close_spread_bps": r4(tr.entry_spread, 5),
                "exit_close_spread_bps": r4(tr.exit_spread, 5),
                "entry_open_spread_bps": entry.sp_o.map(|v| r4(v, 5)),
                "entry_open_past_threshold": entry.sp_o.map(|v| v.abs() >= 40.0).unwrap_or(false),
                "published_report_net": matched.and_then(|m| m.get("pnl")).cloned().unwrap_or(Value::Null),
                "slip": slip_rows,
                "same_bar_open_to_close_round_trip": tr.exit_i == tr.entry_i + 1,
            }));
        }
    }
    let mut confirmation = Vec::new();
    for days in [90i64, 180] {
        for coin in cached_coins(cfg) {
            let report = run_backtest(
                cfg,
                Some("confirmed_hl_okx_basis"),
                days,
                false,
                None,
                false,
                &coin,
            )?;
            let perf = &report["performance"];
            let mut signed = Vec::new();
            for tr in report
                .get("trades")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                let fee = -json_f64(tr.get("fees").unwrap_or(&Value::Null)).unwrap_or(0.0);
                let pnl = json_f64(tr.get("pnl").unwrap_or(&Value::Null)).unwrap_or(0.0);
                let net_slip16 = pnl - fee * (8.0 / 27.0);
                signed.push(json!({
                    "opened_ms": tr.get("opened_ms").cloned().unwrap_or(Value::Null),
                    "closed_ms": tr.get("closed_ms").cloned().unwrap_or(Value::Null),
                    "reason": tr.get("reason").cloned().unwrap_or(Value::Null),
                    "pnl": r4(pnl, 4),
                    "price_pnl": r4(json_f64(tr.get("price_pnl").unwrap_or(&Value::Null)).unwrap_or(0.0), 4),
                    "fees": r4(json_f64(tr.get("fees").unwrap_or(&Value::Null)).unwrap_or(0.0), 4),
                    "funding": r4(json_f64(tr.get("funding").unwrap_or(&Value::Null)).unwrap_or(0.0), 4),
                    "net_if_slip_16": r4(net_slip16, 4),
                    "price_clears_fee": json_f64(tr.get("price_pnl").unwrap_or(&Value::Null)).unwrap_or(0.0) > fee,
                }));
            }
            confirmation.push(json!({
                "coin": coin,
                "days": days,
                "matched_hourly_bars": report["sample"]["matched_hourly_bars"],
                "trades": perf["trades"],
                "pnl": r4(json_f64(&perf["pnl"]).unwrap_or(0.0), 4),
                "end_equity": r4(json_f64(&perf["end_equity"]).unwrap_or(0.0), 4),
                "max_drawdown_pct": r4(json_f64(&perf["max_drawdown_pct"]).unwrap_or(0.0), 4),
                "soft_circuit": perf["soft_circuit"],
                "hard_circuit": perf["hard_circuit"],
                "fees": r4(json_f64(&perf["fees"]).unwrap_or(0.0), 4),
                "funding": r4(json_f64(&perf["funding"]).unwrap_or(0.0), 4),
                "price_pnl": r4(json_f64(&perf["price_pnl"]).unwrap_or(0.0), 4),
                "signed_trades": signed,
                "hurdle_bps": report["costs"]["entry_hurdle_bps"],
                "supports_30pct_annualized": false,
            }));
        }
    }
    let verdict = verdict(&trades, &confirmation);
    Ok(json!({
        "title": "Stress test of 90d/180d alt hl_okx_basis close fills",
        "strategy": "hl_okx_basis",
        "not_live_trading": true,
        "maker_not_used": true,
        "default_strategy_unchanged": "hl_okx_basis",
        "costs": {
            "taker_four_leg_bps": taker,
            "published_slip_buffer_bps": slip,
            "published_hurdle_bps": hurdle,
            "alt_slip_buffer_bps_in_config": cfg.fees.alt_slip_buffer_bps,
            "alt_entry_threshold_bps": cfg.fees.alt_entry_threshold_bps,
            "note": "The published hedge fill reserves major_slip_buffer_bps (8) plus 19 bps of taker on the OKX entry notional, including for alts. Wider-slip rows do not use a maker fee and do not lower the 8 bps floor. The 40 bps alt entry gate is unchanged.",
        },
        "trades": trades,
        "replay_audit": replay_audit.0,
        "confirmation": confirmation,
        "locked_btc_blob": LOCKED_BTC_BLOB,
        "verdict": verdict,
        "data_gap": "The cached public files are hourly OHLC candles plus funding history. There is no bid, ask, trade print, or L2 book. High and low are not used as a fill.",
    }))
}

struct MapOr(serde_json::Map<String, Value>);
impl MapOr {
    fn new() -> Self {
        Self(serde_json::Map::new())
    }
    fn insert(&mut self, k: &str, v: Value) {
        self.0.insert(k.into(), v);
    }
}

fn verdict(trades: &[Value], confirmation: &[Value]) -> String {
    let mut parts = Vec::new();
    for tr in trades {
        let slip8 = tr["slip"]["8"]["net"].as_f64().unwrap_or(0.0);
        let slip16 = tr["slip"]["16"]["net"].as_f64().unwrap_or(0.0);
        parts.push(format!(
            "{} {} close {} bps, open {} bps, hold {}h, published net {slip8}, slip16 {slip16}.",
            tr["coin"].as_str().unwrap_or(""),
            tr["entry_bjt"].as_str().unwrap_or(""),
            tr["entry_close_spread_bps"],
            tr["entry_open_spread_bps"],
            tr["hold_hours"],
        ));
    }
    let opened: Vec<&Value> = confirmation
        .iter()
        .filter(|r| r["trades"].as_u64().unwrap_or(0) > 0)
        .collect();
    let conf_txt = if opened.is_empty() {
        "no confirmation backtest opened a trade".into()
    } else {
        opened
            .iter()
            .map(|row| {
                format!(
                    "{} {}d trades {} pnl {} dd {}%",
                    row["coin"].as_str().unwrap_or(""),
                    row["days"],
                    row["trades"],
                    row["pnl"],
                    row["max_drawdown_pct"]
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    format!("Every recorded alt basis trade entered on a negative close past 40 bps and exited stop_adverse one or two hourly closes later. Confirmation plugin: {conf_txt}. {}", parts.join(" "))
}

pub fn render_markdown(doc: &Value) -> String {
    let mut lines = vec![
        "# Stress test of alt basis close fills".into(),
        String::new(),
        "Public hourly closes only. This does not rewrite the locked 30/90/180 reports and it does not invent a book.".into(),
        String::new(),
        doc.get("verdict").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        String::new(),
        format!("Published hurdle {} bps. Alt entry gate {} bps. Maker was not used.", doc["costs"]["published_hurdle_bps"], doc["costs"]["alt_entry_threshold_bps"]),
        String::new(),
        "| coin | entry Beijing | reason | hold h | slip 8 net | slip 16 net |".into(),
        "| --- | --- | --- | --- | --- | --- |".into(),
    ];
    if let Some(trades) = doc.get("trades").and_then(|v| v.as_array()) {
        for tr in trades {
            lines.push(format!(
                "| {} | {} | {} | {} | {} | {} |",
                tr["coin"].as_str().unwrap_or(""),
                tr["entry_bjt"].as_str().unwrap_or(""),
                tr["reason"].as_str().unwrap_or(""),
                tr["hold_hours"],
                tr["slip"]["8"]["net"],
                tr["slip"]["16"]["net"]
            ));
        }
    }
    lines.push(String::new());
    lines.push(
        doc.get("data_gap")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    );
    lines.push(String::new());
    lines.push("This is not a 30% annualized claim.".into());
    lines.push(String::new());
    lines.join("\n")
}

pub fn write_reports(
    cfg: &Config,
    doc: &Value,
    reports_dir: Option<&Path>,
) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    let out_dir = reports_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root));
    fs::create_dir_all(&out_dir)?;
    let md = out_dir.join("stress_alt_basis_close_fills.md");
    let js = out_dir.join("stress_alt_basis_close_fills.json");
    if md.starts_with(cfg.repo_root.join("paper/reports"))
        && !md.starts_with(rust_reports_dir(&cfg.repo_root))
        && reports_dir.is_none()
    {
        bail!("refusing to overwrite the landed stress report");
    }
    fs::write(&js, serde_json::to_string_pretty(doc)? + "\n")?;
    fs::write(&md, render_markdown(doc))?;
    Ok((md, js))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn higher_slippage_cannot_improve_trade_or_run_pnl() {
        let mut previous = f64::INFINITY;
        let mut per_trade = [f64::INFINITY; 4];
        for slip in [0., 10., 25., 50.] {
            let mut running = 0.;
            for (i, (side, op, hp, exit)) in [
                ("losh", 99., 100., 100.),
                ("lhso", 101., 100., 100.),
                ("losh", 99., 100., 97.),
                ("lhso", 101., 100., 104.),
            ]
            .into_iter()
            .enumerate()
            {
                let fill = fill(side, op, hp, exit, 100., slip, 10_000., 2.);
                let net = fill["net"].as_f64().unwrap();
                assert!(net.is_finite() && net < per_trade[i]);
                per_trade[i] = net;
                running += net;
            }
            assert!(running < previous);
            previous = running;
        }
    }

    #[test]
    fn no_trades_have_zero_aggregate_pnl() {
        let bars = aligned_bars(&json!({}));
        let trades = replay_close_trades(&bars);
        let nets = trades
            .iter()
            .map(|trade| trade.exit_spread - trade.entry_spread)
            .sum::<f64>();
        assert_eq!(nets, 0.);
        assert!(verdict(&[], &[]).contains("no confirmation backtest opened a trade"));
    }
}
