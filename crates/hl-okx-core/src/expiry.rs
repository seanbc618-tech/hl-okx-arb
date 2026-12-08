//! OKX USDT linear perp versus one OKX USD_UM dated future.
//! Four OKX taker legs are 20 bps plus 8 bps slip = 28 bps cost. Entry stays
//! at 32 bps. Hold is 24h/48h, not to expiry. Inverse BTC-USD is not used.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::config::{entry_threshold_bps, Config};
use crate::risk::{per_venue_notional, round_trip_hurdle_bps, RiskState};
use crate::sim::{json_f64, json_i64};
use crate::timeutil::{bjt_full, fmt_nd, mean, median};
use crate::venues::paths::rust_reports_dir;

const EXPIRY_ROUND_TRIP_BPS: f64 = 5.0 * 4.0 + 8.0;

fn close_map(rows: &Value) -> BTreeMap<i64, f64> {
    let mut out = BTreeMap::new();
    for r in rows.as_array().into_iter().flatten() {
        let Some((ts, close)) = r.get(0).and_then(json_i64).zip(r.get(4).and_then(json_f64)) else {
            continue;
        };
        if ts >= 0 && close.is_finite() && close > 0.0 {
            out.insert(ts, close);
        }
    }
    out
}

struct Pos {
    opened: i64,
    dir: String,
    perp: f64,
    expiry: f64,
    qty: f64,
    fees: f64,
    reason: String,
}

fn realized(pos: &Pos, px_perp: f64, px_exp: f64) -> f64 {
    if pos.dir == "long_perp" {
        (px_perp - pos.perp) * pos.qty + (pos.expiry - px_exp) * pos.qty
    } else {
        (pos.perp - px_perp) * pos.qty + (px_exp - pos.expiry) * pos.qty
    }
}

pub fn run_expiry_backtest(cfg: &Config, reports_dir: Option<&Path>, write: bool) -> Result<Value> {
    let path = cfg
        .repo_root
        .join("backtest/data/btc_okx_perp_expiry_30d.json");
    if !path.exists() {
        return Ok(json!({
            "strategy": "okx_perp_vs_expiry",
            "coin": "BTC",
            "skipped": true,
            "blocker": format!("missing {}", path.file_name().unwrap_or_default().to_string_lossy()),
            "performance": {"trades": 0, "pnl": 0.0, "end_equity": cfg.capital_usd, "max_drawdown_pct": 0.0, "entered": false, "soft_circuit": false, "hard_circuit": false, "hard_reason": "", "fees": 0.0, "funding": 0.0, "price_pnl": 0.0, "pnl_pct_on_capital": 0.0},
            "spread_stats_bps": {"n": 0, "mean": null, "median": null, "min": null, "max": null},
            "conclusion": "Skipped: dated-future cache is not in the repo.",
            "supports_30pct_annualized": false,
            "directional": false,
        }));
    }
    let pack: Value = serde_json::from_str(
        &fs::read_to_string(&path).with_context(|| path.display().to_string())?,
    )?;
    let perp = close_map(pack.get("okx_candles").unwrap_or(&Value::Null));
    let exp = close_map(pack.get("expiry_candles").unwrap_or(&Value::Null));
    let mut bars = Vec::new();
    for (ts, op) in &perp {
        let Some(ep) = exp.get(ts) else {
            continue;
        };
        let mid = (op + ep) / 2.0;
        if !mid.is_finite() || mid == 0.0 {
            continue;
        }
        bars.push((*ts, *op, *ep, (op - ep) / mid * 10000.0));
    }
    anyhow::ensure!(
        !bars.is_empty(),
        "INVALID_DECLARED_GAP: no usable paired expiry candles"
    );
    let spreads: Vec<f64> = bars.iter().map(|b| b.3).collect();
    let stats = json!({
        "n": spreads.len(),
        "mean": mean(&spreads),
        "median": median(&spreads),
        "min": spreads.iter().copied().reduce(f64::min),
        "max": spreads.iter().copied().reduce(f64::max),
        "max_abs": spreads.iter().map(|x| x.abs()).reduce(f64::max),
        "frac_abs_ge_32": if spreads.is_empty() { None } else { Some(spreads.iter().filter(|x| x.abs() >= 32.0).count() as f64 / spreads.len() as f64) },
    });
    let thr = entry_threshold_bps(cfg, "BTC");
    let capital = cfg.capital_usd;
    let mut risk = RiskState::new(cfg);
    let mut cash = capital;
    let mut peak = capital;
    let mut max_dd: f64 = 0.0;
    let mut pos: Option<Pos> = None;
    let mut trades: Vec<Pos> = Vec::new();
    let leg_ntl = per_venue_notional(cfg, None)? / 2.0;
    let cost_bps = EXPIRY_ROUND_TRIP_BPS.max(round_trip_hurdle_bps(cfg, None)?);
    for (ts, px_perp, px_exp, sp) in &bars {
        let mut equity = cash;
        if let Some(p) = &pos {
            equity += realized(p, *px_perp, *px_exp);
        }
        if equity > peak {
            peak = equity;
        }
        if peak != 0.0 {
            max_dd = max_dd.max((peak - equity) / peak);
        }
        risk.observe_equity(equity);
        if pos.is_some() && (risk.hard_circuit || equity - capital <= -0.008 * capital) {
            let reason = if risk.hard_circuit {
                "hard_circuit"
            } else {
                "mtm_stop"
            };
            if let Some(mut p) = pos.take() {
                cash += realized(&p, *px_perp, *px_exp);
                p.reason = reason.into();
                trades.push(p);
            }
            continue;
        }
        if let Some(p) = &pos {
            let age_h = (*ts - p.opened) as f64 / 3_600_000.0;
            let reason = if age_h >= 48.0 {
                Some("hard_hold_cap")
            } else if age_h >= 24.0 {
                Some("max_hold_cap")
            } else if sp.abs() <= 4.0 {
                Some("converged")
            } else {
                None
            };
            if let Some(reason) = reason {
                if let Some(mut p) = pos.take() {
                    cash += realized(&p, *px_perp, *px_exp);
                    p.reason = reason.into();
                    trades.push(p);
                }
            }
            continue;
        }
        if risk.can_open().0 && sp.abs() >= thr {
            let qty = leg_ntl / px_perp.max(*px_exp);
            let fee = qty * px_perp * cost_bps / 10000.0;
            cash -= fee;
            pos = Some(Pos {
                opened: *ts,
                dir: if *sp < 0.0 { "long_perp" } else { "short_perp" }.into(),
                perp: *px_perp,
                expiry: *px_exp,
                qty,
                fees: -fee,
                reason: String::new(),
            });
        }
    }
    if let (Some(mut p), Some(last)) = (pos.take(), bars.last()) {
        cash += realized(&p, last.1, last.2);
        p.reason = "eod_flatten".into();
        trades.push(p);
    }
    let end_equity = cash;
    let pnl = end_equity - capital;
    let fees: f64 = trades.iter().map(|t| t.fees).sum();
    let reached = !spreads.is_empty()
        && (spreads
            .iter()
            .copied()
            .reduce(f64::min)
            .unwrap_or(0.0)
            .abs()
            >= thr
            || spreads.iter().copied().reduce(f64::max).unwrap_or(0.0) >= thr);
    let expiry_inst = pack
        .get("expiry_inst")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let conclusion = format!(
        "BTC OKX perp vs {expiry_inst} hourly mid mean {}, median {}, min {} (negative extreme only), max {} (positive extreme). {} the {thr:.0} bps entry. Round trip charged at {cost_bps:.0} bps (four OKX taker legs plus 8 bps slip), not maker fees. Hold is 24h/48h, not to expiry. Trades {}. Not a 30% annualized claim.",
        fmt_nd(stats.get("mean").and_then(json_f64), 5),
        fmt_nd(stats.get("median").and_then(json_f64), 5),
        fmt_nd(stats.get("min").and_then(json_f64), 5),
        fmt_nd(stats.get("max").and_then(json_f64), 5),
        if reached { "A side reached" } else { "Neither side reached" },
        trades.len(),
    );
    let start_ms = pack.get("start_ms").and_then(|v| v.as_i64());
    let end_ms = pack.get("end_ms").and_then(|v| v.as_i64());
    let mut limitations = vec![
        "Hourly closes are not executable books.".to_string(),
        "The dated contract is BTC-USD_UM-261225 only. A 30-day window is not a continuous rolled future.".into(),
        "Inverse BTC-USD futures were excluded because the payoff is not the linear USDT perp.".into(),
        "Hold is 24h/48h, so the backtest does not carry the basis to expiry.".into(),
    ];
    if let (Some(a), Some(b)) = (start_ms, end_ms) {
        limitations.push(format!("{} to {}", bjt_full(a), bjt_full(b)));
    }
    let report = json!({
        "strategy": "okx_perp_vs_expiry",
        "coin": "BTC",
        "directional": false,
        "skipped": false,
        "not_live_trading": true,
        "window": {
            "start_ms": pack.get("start_ms").cloned().unwrap_or(Value::Null),
            "end_ms": pack.get("end_ms").cloned().unwrap_or(Value::Null),
            "days": 30,
            "cache": "backtest/data/btc_okx_perp_expiry_30d.json",
            "refreshed": false,
            "window_bjt": pack.get("window_bjt").cloned().unwrap_or(Value::Null),
            "expiry_inst": pack.get("expiry_inst").cloned().unwrap_or(Value::Null),
            "perp_inst": pack.get("perp_inst").cloned().unwrap_or(Value::Null),
        },
        "sample": {"matched_hourly_bars": bars.len(), "okx_funding_events": pack.get("okx_funding").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0), "hl_funding_events": 0, "okx_interval_hours": null, "okx_interval_source": "expiry_has_no_funding"},
        "costs": {
            "taker_four_leg_bps": 20.0,
            "slip_buffer_bps": 8.0,
            "entry_hurdle_bps": cost_bps,
            "maker_not_used": true,
            "basis_entry_threshold_bps": thr,
            "note": "Both legs are OKX. Inverse BTC-USD futures were not used. One this_month USD_UM contract, not a rolled series.",
        },
        "spread_stats_bps": stats,
        "known_next_settlement": {"max_best_edge_bps": null, "hl_hourly_times_8_used": false, "scored": "no HL leg"},
        "ex_post_funding": {"full_sample": {}, "last_7d": {}, "max_rolling_24h_best_static_bps": null},
        "performance": {
            "end_equity": end_equity,
            "pnl": pnl,
            "pnl_pct_on_capital": pnl / capital * 100.0,
            "fees": fees,
            "funding": 0.0,
            "price_pnl": pnl - fees,
            "max_drawdown_pct": max_dd * 100.0,
            "trades": trades.len(),
            "entered": !trades.is_empty(),
            "soft_circuit": risk.soft_circuit,
            "hard_circuit": risk.hard_circuit,
            "hard_reason": risk.hard_reason,
        },
        "shared_risk": {
            "capital_usd": capital,
            "leverage": cfg.leverage,
            "leverage_cap": cfg.leverage_cap,
            "soft_drawdown_pct": cfg.risk.soft_drawdown_pct,
            "hard_drawdown_pct": cfg.risk.hard_drawdown_pct,
            "daily_loss_pct": cfg.risk.daily_loss_pct,
            "single_trade_loss_pct_of_capital": cfg.risk.single_trade_loss_pct_of_capital,
            "patient_exempt_from_24h_48h": false,
        },
        "conclusion": conclusion,
        "trades": trades.iter().map(|t| json!({"opened_ms": t.opened, "dir": t.dir, "fees": t.fees, "reason": t.reason})).collect::<Vec<_>>(),
        "supports_30pct_annualized": false,
        "limitations": limitations,
    });
    if write {
        let out_dir = reports_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root));
        fs::create_dir_all(&out_dir)?;
        fs::write(
            out_dir.join("backtest_okx_perp_vs_expiry.json"),
            serde_json::to_string_pretty(&report)? + "\n",
        )?;
        fs::write(out_dir.join("backtest_okx_perp_vs_expiry.md"), format!("# Backtest `okx_perp_vs_expiry`\n\n{conclusion}\n\nThis sample is not a 30% annualized claim.\n"))?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_map_skips_malformed_candles() {
        assert!(close_map(&json!([])).is_empty());
        assert_eq!(
            close_map(&json!([
                {},
                [1],
                [2, 0, 0, 0, "NaN"],
                [-1, 0, 0, 0, 20],
                [3, 0, 0, 0, 0],
                [4, 0, 0, 0, "20"]
            ])),
            BTreeMap::from([(4, 20.0)])
        );
    }
}
