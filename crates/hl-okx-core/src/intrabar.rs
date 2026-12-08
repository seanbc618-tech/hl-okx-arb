//! 1m/5m check beside the hourly stress report.
//! Empty Hyperliquid candles stay unmeasured. They are not invented and not zero.

use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::config::Config;
use crate::sim::json_f64;
use crate::venues::paths::rust_reports_dir;

pub const DATA_NAME: &str = "alt_basis_intrabar_1m_5m.json";

fn close_spread(okx_c: f64, hl_c: f64) -> Option<f64> {
    let mid = okx_c / 2.0 + hl_c / 2.0;
    if mid == 0.0 {
        None
    } else {
        Some((okx_c - hl_c) / mid * 10000.0)
    }
}

pub fn measure_paired(okx_bars: &[Value], hl_bars: &[Value]) -> Value {
    measure_with_step(okx_bars, hl_bars, None)
}

fn measure_with_step(okx_bars: &[Value], hl_bars: &[Value], step_ms: Option<u64>) -> Value {
    if okx_bars.is_empty() || hl_bars.is_empty() {
        let mut missing = Vec::new();
        if okx_bars.is_empty() {
            missing.push("okx");
        }
        if hl_bars.is_empty() {
            missing.push("hl");
        }
        return json!({"measured": false, "reason": format!("missing_{}_candles", missing.join("_and_")), "n_paired": 0, "n_past_40": null, "longest_run_bars": null, "longest_run_minutes": null});
    }
    let mut okx = std::collections::BTreeMap::new();
    for row in okx_bars {
        if let Some(arr) = row.as_array() {
            if arr.len() >= 5 {
                if let (Some(ts), Some(c)) = (arr[0].as_i64(), json_f64(&arr[4])) {
                    if c.is_finite() && c > 0.0 {
                        okx.insert(ts, c);
                    }
                }
            }
        }
    }
    let mut hl = std::collections::BTreeMap::new();
    for row in hl_bars {
        if let (Some(ts), Some(c)) = (
            row.get("t").and_then(|v| v.as_i64()),
            row.get("c").and_then(json_f64),
        ) {
            if c.is_finite() && c > 0.0 {
                hl.insert(ts, c);
            }
        }
    }
    let paired: Vec<_> = okx
        .iter()
        .filter_map(|(ts, op)| Some((*ts, *op, *hl.get(ts)?)))
        .collect();
    if paired.is_empty() {
        return json!({"measured": false, "reason": "no_overlapping_stamps", "n_paired": 0, "n_past_40": null, "longest_run_bars": null, "longest_run_minutes": null});
    }
    let past: Vec<bool> = paired
        .iter()
        .map(|(_, op, hp)| close_spread(*op, *hp).is_some_and(|sp| sp.abs() >= 40.0))
        .collect();
    let mut longest = 0i64;
    let mut run = 0i64;
    let step = step_ms.unwrap_or_else(|| {
        okx.keys()
            .zip(okx.keys().skip(1))
            .map(|(a, b)| b.abs_diff(*a))
            .min()
            .unwrap_or(60_000)
    });
    let mut previous = None;
    for ((ts, ..), flag) in paired.iter().zip(&past) {
        if previous.is_some_and(|prev| ts.abs_diff(prev) != step) {
            run = 0;
        }
        if *flag {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
        previous = Some(*ts);
    }
    json!({"measured": true, "reason": "paired_closes", "n_paired": paired.len(), "n_past_40": past.iter().filter(|f| **f).count(), "longest_run_bars": longest, "longest_run_minutes": longest as f64 * step as f64 / 60_000.0})
}

fn hourly_citation(cfg: &Config) -> Result<std::collections::BTreeMap<(String, String), Value>> {
    let path = cfg
        .repo_root
        .join("paper/reports/stress_alt_basis_close_fills.json");
    let doc: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    let mut out = std::collections::BTreeMap::new();
    for trade in doc
        .get("trades")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        let coin = trade["coin"].as_str().unwrap_or("").to_string();
        let entry = trade["entry_bjt"].as_str().unwrap_or("").to_string();
        out.insert((coin, entry), json!({
            "entry_open_spread_bps": trade.get("entry_open_spread_bps").cloned().unwrap_or(Value::Null),
            "entry_close_spread_bps": trade.get("entry_close_spread_bps").cloned().unwrap_or(Value::Null),
            "exit_open_spread_bps": trade.get("exit_open_spread_bps").cloned().unwrap_or(Value::Null),
            "exit_close_spread_bps": trade.get("exit_close_spread_bps").cloned().unwrap_or(Value::Null),
            "hold_hours": trade.get("hold_hours").cloned().unwrap_or(Value::Null),
            "windows": trade.get("windows").cloned().unwrap_or(Value::Null),
        }));
    }
    Ok(out)
}

pub fn build_document(cfg: &Config, pack: &Value) -> Result<Value> {
    let cited = hourly_citation(cfg)?;
    let mut rows = Vec::new();
    for window in pack
        .get("windows")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        let coin = window["coin"].as_str().unwrap_or("").to_string();
        let entry = window["entry_bjt"].as_str().unwrap_or("").to_string();
        let cite = cited
            .get(&(coin.clone(), entry.clone()))
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!("hourly stress report has no trade for {coin} {entry}")
            })?;
        let mut spread = serde_json::Map::new();
        for interval in ["1m", "5m"] {
            let okx_bars = window["okx"][interval]
                .get("bars")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let hl_bars = window["hl"][interval]
                .get("bars")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut measured = measure_with_step(
                &okx_bars,
                &hl_bars,
                Some(if interval == "5m" { 300_000 } else { 60_000 }),
            );
            if let Some(obj) = measured.as_object_mut() {
                obj.insert("okx_n".into(), window["okx"][interval]["n"].clone());
                obj.insert(
                    "hl_n".into(),
                    window["hl"][interval]["n_open_in_window"].clone(),
                );
                obj.insert(
                    "okx_gaps".into(),
                    json!(window["okx"][interval]
                        .get("gaps")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0)),
                );
            }
            spread.insert(interval.into(), measured);
        }
        rows.push(json!({
            "id": window.get("id").cloned().unwrap_or(Value::Null),
            "coin": coin,
            "entry_bjt": entry,
            "hold_hours": window.get("hold_hours").cloned().unwrap_or(Value::Null),
            "cover_hours_bjt": window.get("cover_hours_bjt").cloned().unwrap_or(Value::Null),
            "pulled_start_bjt": window.get("start_bjt").cloned().unwrap_or(Value::Null),
            "pulled_end_exclusive_bjt": window.get("end_bjt").cloned().unwrap_or(Value::Null),
            "hourly_already_reported": cite,
            "okx": {
                "1m": {"n": window["okx"]["1m"]["n"], "status":window["okx"]["1m"]["status"], "gaps": window["okx"]["1m"].get("gaps").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0), "unconfirmed": window["okx"]["1m"].get("unconfirmed").cloned().unwrap_or(Value::Null)},
                "5m": {"n": window["okx"]["5m"]["n"], "status":window["okx"]["5m"]["status"], "gaps": window["okx"]["5m"].get("gaps").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0), "unconfirmed": window["okx"]["5m"].get("unconfirmed").cloned().unwrap_or(Value::Null)},
            },
            "hl": {
                "1m": {"n_returned": window["hl"]["1m"]["n_returned"], "n_open_in_window": window["hl"]["1m"]["n_open_in_window"]},
                "5m": {"n_returned": window["hl"]["5m"]["n_returned"], "n_open_in_window": window["hl"]["5m"]["n_open_in_window"]},
                "1h": {"n_returned": window["hl"]["1h"].get("n_returned").cloned().unwrap_or(Value::Null), "n_open_in_window": window["hl"]["1h"].get("n_open_in_window").cloned().unwrap_or(Value::Null)},
            },
            "spread": spread,
        }));
    }
    let any_measured = rows.iter().any(|row| {
        row["spread"]["1m"]["measured"].as_bool().unwrap_or(false)
            || row["spread"]["5m"]["measured"].as_bool().unwrap_or(false)
    });
    let hl_empty = rows.iter().all(|row| {
        row["hl"]["1m"]["n_open_in_window"].as_i64().unwrap_or(-1) == 0
            && row["hl"]["5m"]["n_open_in_window"].as_i64().unwrap_or(-1) == 0
    });
    let okx_full = rows.iter().all(|row| {
        row["okx"]["1m"]["status"] != "INVALID_DECLARED_GAP"
            && row["okx"]["5m"]["status"] != "INVALID_DECLARED_GAP"
            && row["okx"]["1m"]["n"].as_i64().unwrap_or(0) > 0
            && row["okx"]["5m"]["n"].as_i64().unwrap_or(0) > 0
            && row["okx"]["1m"]["gaps"].as_i64().unwrap_or(1) == 0
            && row["okx"]["5m"]["gaps"].as_i64().unwrap_or(1) == 0
    });
    let stop = if hl_empty && okx_full && !any_measured {
        "Hyperliquid candleSnapshot returned 0 one-minute bars and 0 five-minute bars in every listed window. OKX history-candles returned a complete 1m and 5m grid. The cross-venue spread needs both. No OKX-only path was used as a spread, and no bars were invented for Hyperliquid. Minutes past 40 bps are unknown, not zero."
    } else {
        "See each window. A venue with no 1m or 5m bars stops that slice. Missing bars were not invented."
    };
    let _ = BTreeSet::<i64>::new();
    Ok(json!({
        "title": "Intrabar public-candle check for five alt basis hours",
        "not_a_book": true,
        "not_live_trading": true,
        "funding_hurdle_unchanged_bps": 27,
        "entry_gate_unchanged_bps": {"majors": 32, "alts": 40},
        "spread_measured": any_measured,
        "fetched_at_utc": pack.get("fetched_at_utc").cloned().unwrap_or(Value::Null),
        "fetched_at_bjt": pack.get("fetched_at_bjt").cloned().unwrap_or(Value::Null),
        "sources": pack.get("sources").cloned().unwrap_or(Value::Null),
        "not_used": pack.get("not_used").cloned().unwrap_or(Value::Null),
        "hl_recent_control": pack.get("hl_recent_control").cloned().unwrap_or(Value::Null),
        "data_file": pack["data_file"].as_str().map(str::to_owned).unwrap_or_else(|| format!("backtest/data/{DATA_NAME}")),
        "windows": rows,
        "stop": stop,
    }))
}

pub fn load_pack(cfg: &Config) -> Result<Value> {
    let path = cfg.repo_root.join("backtest/data").join(DATA_NAME);
    Ok(serde_json::from_str(&fs::read_to_string(&path)?)?)
}

pub fn render_markdown(doc: &Value) -> String {
    format!(
        "# Intrabar check: five alt `hl_okx_basis` hours\n\nPublic candles only. This file sits beside the hourly stress report and does not replace its figures.\nNo order book was requested. These 1m and 5m candles would still not be books.\n\nFunding hurdle stays {} bps. Entry gates stay 32/40.\n\nSpread measured: {}.\n\n{}\n\nThis is not a 30% annualized claim.\n",
        doc["funding_hurdle_unchanged_bps"],
        doc["spread_measured"],
        doc["stop"].as_str().unwrap_or("")
    )
}

pub fn write_reports(cfg: &Config, doc: &Value, reports_dir: Option<&Path>) -> Result<()> {
    let out_dir = reports_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root));
    fs::create_dir_all(&out_dir)?;
    let md = out_dir.join("stress_alt_basis_intrabar.md");
    if md.starts_with(cfg.repo_root.join("paper/reports"))
        && !md.starts_with(rust_reports_dir(&cfg.repo_root))
        && reports_dir.is_none()
    {
        bail!("refusing to overwrite the landed intrabar report");
    }
    fs::write(
        out_dir.join("stress_alt_basis_intrabar.json"),
        serde_json::to_string_pretty(doc)? + "\n",
    )?;
    fs::write(md, render_markdown(doc))?;
    Ok(())
}

pub fn refuse_fetch_overwrite(cfg: &Config) -> Result<()> {
    let path = cfg.repo_root.join("backtest/data").join(DATA_NAME);
    if path.exists() {
        bail!(
            "refusing to overwrite locked intrabar cache {}",
            path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_misaligned_hl_bars_remain_unmeasured() {
        let okx = [json!([0, 0, 0, 0, "101"])];
        for (hl, reason) in [
            (vec![], "missing_hl_candles"),
            (vec![json!({"t":1,"c":"100"})], "no_overlapping_stamps"),
            (vec![json!({"t":0,"c":"NaN"})], "no_overlapping_stamps"),
        ] {
            let out = measure_paired(&okx, &hl);
            assert_eq!(out["reason"], reason);
            assert_eq!(out["n_paired"], 0);
            assert!(out["longest_run_minutes"].is_null());
        }
    }

    #[test]
    fn missing_sub_bars_break_streak_at_configured_cadence() {
        for step in [60_000, 300_000] {
            let okx = [0, step, 2 * step, 3 * step].map(|ts| json!([ts, 0, 0, 0, "101"]));
            let hl = [0, 2 * step, 3 * step].map(|ts| json!({"t":ts,"c":"100"}));
            let out = measure_with_step(&okx, &hl, Some(step as u64));
            assert_eq!(out["n_paired"], 3);
            assert_eq!(out["n_past_40"], 3);
            assert_eq!(out["longest_run_bars"], 2);
            assert_eq!(out["longest_run_minutes"], 2. * step as f64 / 60_000.);
        }
    }
}
