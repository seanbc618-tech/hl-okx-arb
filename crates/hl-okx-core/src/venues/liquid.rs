//! Hourly-close shortlist for coins the BTC/ETH xvenue pass did not pull.
//!
//! Reads `backtest/data/xvenue/{coin}_{venue}.json`. Does not write those
//! files and does not rewrite BTC/ETH, FX, or CROSS_VENUE_PAIRS. A fill, when
//! one is simulated, is the next hour's USD close. It is not a book.

use anyhow::Result;
use serde_json::{json, Value};
use std::path::Path;

use super::cross_sim::{run_cross_backtest, xvenue_dir, PAIRS, STRATEGIES};
use super::paths::assert_safe_report_path;
use super::registry::is_locked_hl_okx;
use crate::config::Config;
use crate::risk::assert_shared_caps;
use crate::sim::json_f64;

pub const EXTENSION_COINS: &[&str] = &[
    "SOL", "XRP", "DOGE", "LINK", "LTC", "ADA", "DOT", "AVAX", "SUI", "NEAR", "BNB", "ARB", "OP",
    "AAVE", "HYPE",
];

pub fn extension_report_name(stamp: &str) -> String {
    format!("edge_search_{stamp}.md")
}

pub fn assert_extension_report_name(name: &str) -> Result<()> {
    assert_safe_report_path(Path::new(name))
}

fn cache_path(root: &Path, coin: &str, venue: &str) -> std::path::PathBuf {
    root.join(format!("{}_{}.json", coin.to_lowercase(), venue))
}

pub fn run_liquid_closes(cfg: &Config) -> Result<Value> {
    assert_shared_caps(cfg)?;
    let root = xvenue_dir(cfg);
    let mut rows = Vec::new();
    for coin in EXTENSION_COINS {
        if crate::universe::is_banned_from_cfg(coin, cfg) {
            continue;
        }
        for (left, right) in PAIRS {
            if is_locked_hl_okx(left, right) {
                rows.push(json!({
                    "strategy": "cross_venue_basis",
                    "coin": coin,
                    "left": left,
                    "right": right,
                    "status": "refused",
                    "skip_reason": "locked_hl_okx",
                    "executable_book": false,
                    "price_kind": "hourly_close",
                }));
                continue;
            }
            let left_path = cache_path(&root, coin, left);
            let right_path = cache_path(&root, coin, right);
            if !left_path.exists() || !right_path.exists() {
                let missing = if !left_path.exists() { left } else { right };
                for name in STRATEGIES {
                    rows.push(json!({
                        "strategy": name,
                        "coin": coin,
                        "left": left,
                        "right": right,
                        "status": "missing_cache",
                        "skip_reason": format!("missing {missing} cache; not treated as a zero spread"),
                        "executable_book": false,
                        "price_kind": "hourly_close",
                        "fill_rule": "not run",
                    }));
                }
                continue;
            }
            for name in STRATEGIES {
                match run_cross_backtest(
                    cfg,
                    name,
                    Some(coin),
                    Some(left),
                    Some(right),
                    false,
                    None,
                ) {
                    Ok(report) if report["status"] == "INVALID_DECLARED_GAP" => {
                        rows.push(json!({"coin":coin,"strategy":name,"left":left,"right":right,"status":report["status"],"skip_reason":report["conclusion"],"pnl":null,"max_known_edge_bps":null,"trades":null}));
                    }
                    Ok(report) => {
                        let perf = &report["performance"];
                        let hurdle = report["costs"]["entry_hurdle_bps"].as_f64().unwrap_or(0.0);
                        let max_abs = report["spread"]["max_abs_bps"].as_f64().unwrap_or(0.0);
                        let notes = report
                            .get("funding_notes")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();
                        let left_interval = report["funding"]["left_interval_hours"].clone();
                        let right_interval = report["funding"]["right_interval_hours"].clone();
                        let funding_known = notes.is_empty()
                            && left_interval.as_f64().is_some()
                            && right_interval.as_f64().is_some();
                        let next_edge = if funding_known {
                            report["funding"]["max_known_edge_bps"].clone()
                        } else {
                            Value::Null
                        };
                        let distance = if *name == "cross_venue_funding" {
                            next_edge
                                .as_f64()
                                .map(|edge| json!(hurdle - edge))
                                .unwrap_or(Value::Null)
                        } else {
                            json!(hurdle - max_abs)
                        };
                        rows.push(json!({
                            "strategy": name,
                            "coin": coin,
                            "left": left,
                            "right": right,
                            "status": "ran",
                            "executable_book": false,
                            "price_kind": "hourly_usd_close",
                            "fill_rule": "next hour USD close after the signal; not a bid, ask, or L2",
                            "hurdle_bps": hurdle,
                            "formula": report["costs"]["formula"],
                            "all_in_cost_bps": report["costs"]["all_in_cost_bps"],
                            "maker_not_used": true,
                            "bars": report["coverage"]["matched_bars"],
                            "dropped_missing_fx": report["coverage"]["dropped_missing_fx"],
                            "window_start_bjt": report["coverage"]["start_bjt"],
                            "window_end_bjt": report["coverage"]["end_bjt"],
                            "max_abs_spread_bps": max_abs,
                            "hours_ge_hurdle": report["spread"]["hours_ge_hurdle"],
                            "distance_to_hurdle_bps": distance,
                            "funding_scored": funding_known,
                            "max_known_edge_bps": next_edge,
                            "left_interval_hours": left_interval,
                            "right_interval_hours": right_interval,
                            "left_interval_source": report["funding"]["left_interval_source"].clone(),
                            "right_interval_source": report["funding"]["right_interval_source"].clone(),
                            "hindsight_24h_bps": report["funding"]["max_rolling_24h_hindsight_bps"],
                            "hindsight_is_not_a_fill": true,
                            "trades": perf["trades"],
                            "fills_clearing_all_in_cost": perf["fills_clearing_all_in_cost"],
                            "end_equity": perf["end_equity"],
                            "pnl": perf["pnl"],
                            "max_drawdown_pct": perf["max_drawdown_pct"],
                            "soft_circuit": perf["soft_circuit"],
                            "hard_circuit": perf["hard_circuit"],
                            "shared_risk": report["shared_risk"],
                            "funding_notes": report["funding_notes"],
                            "conclusion": report["conclusion"],
                            "orders_submitted": false,
                        }));
                    }
                    Err(err) => {
                        rows.push(json!({
                            "strategy": name,
                            "coin": coin,
                            "left": left,
                            "right": right,
                            "status": "error",
                            "skip_reason": err.to_string(),
                            "executable_book": false,
                            "price_kind": "hourly_close",
                        }));
                    }
                }
            }
        }
    }
    let ran: Vec<&Value> = rows.iter().filter(|r| r["status"] == "ran").collect();
    let best_basis = ran
        .iter()
        .filter(|r| r["strategy"] == "cross_venue_basis")
        .filter_map(|r| json_f64(r.get("max_abs_spread_bps").unwrap_or(&Value::Null)))
        .fold(None, |acc: Option<f64>, v| {
            Some(acc.map_or(v, |a| a.max(v)))
        });
    let best_funding = ran
        .iter()
        .filter(|r| r["strategy"] == "cross_venue_funding")
        .filter_map(|r| json_f64(r.get("max_known_edge_bps").unwrap_or(&Value::Null)))
        .fold(None, |acc: Option<f64>, v| {
            Some(acc.map_or(v, |a| a.max(v)))
        });
    let any_positive_fill = ran.iter().any(|r| {
        r["fills_clearing_all_in_cost"].as_u64().unwrap_or(0) > 0
            && r["pnl"].as_f64().unwrap_or(0.0) > 0.0
    });
    Ok(json!({
        "measurement": "hourly USD close, next-hour fill. Not a book.",
        "executable_book": false,
        "coins": EXTENSION_COINS,
        "locked_hl_okx_refused": true,
        "btc_eth_caches_not_used_as_extension": true,
        "fx": "existing fx_usdtusd.json and fx_usdcusd.json. Missing hours are dropped. Not forward-filled and not replaced with 1.0.",
        "bybit": "No extension Bybit cache is written. A missing Bybit file is a skip, not a zero.",
        "rows": rows,
        "ran": ran.len(),
        "missing_or_skipped": rows.len() - ran.len(),
        "max_abs_close_spread_bps": best_basis,
        "max_next_settlement_edge_bps": best_funding,
        "any_sample_pnl_positive_after_costs": any_positive_fill,
        "supports_30pct_annualized": false,
        "orders_submitted": false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_config;
    use crate::venues::costs::pair_cost;
    use crate::venues::registry::get_venue;

    #[test]
    fn extension_does_not_use_the_locked_hl_okx_gate() {
        assert!(assert_extension_report_name("edge_search_20261128T000000Z.md").is_ok());
        assert!(assert_extension_report_name("CROSS_VENUE_PAIRS.md").is_err());
        assert!(assert_extension_report_name("BTC_BACKTEST_30D.md").is_err());
        assert!(!PAIRS.iter().any(|(a, b)| is_locked_hl_okx(a, b)));
        assert!(!EXTENSION_COINS.contains(&"BTC"));
        assert!(!EXTENSION_COINS.contains(&"ETH"));
        assert!(!EXTENSION_COINS.iter().any(|c| c.contains("SKHY")));
        let cost = pair_cost(
            get_venue("okx").unwrap(),
            get_venue("bitget").unwrap(),
            None,
            None,
        )
        .unwrap();
        assert!((cost["entry_hurdle_bps"].as_f64().unwrap() - 28.0).abs() < 1e-9);
        let cfg = load_config(None).unwrap();
        assert!((cfg.fees.major_entry_threshold_bps - 32.0).abs() < 1e-9);
        assert!((cfg.fees.alt_entry_threshold_bps - 40.0).abs() < 1e-9);
    }
}
