//! Run the hedge plugins on every cached linear pair. Reads caches only.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

use crate::config::Config;
use crate::sim::{json_f64, run_backtest};
use crate::venues::paths::rust_reports_dir;

const ARB: &[&str] = &[
    "hl_okx_basis",
    "funding_carry",
    "patient_funding_carry",
    "overlap_carry_screen",
];

pub fn cached_coins(cfg: &Config) -> Vec<String> {
    let root = cfg.repo_root.join("backtest/data");
    let banned = |coin: &str| crate::universe::is_banned_from_cfg(coin, cfg);
    let mut coins = Vec::new();
    if !banned("BTC") {
        coins.push("BTC".into());
    }
    let Ok(rd) = fs::read_dir(&root) else {
        return coins;
    };
    let mut names = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.ends_with("_30d.json")
            && name != "btc_30d.json"
            && name != "btc_30d_refresh.json"
            && !name.contains("expiry")
            && !name.contains("refresh")
        {
            names.push(name);
        }
    }
    names.sort();
    for name in names {
        let coin = name.trim_end_matches("_30d.json").to_uppercase();
        if !coin.is_empty() && !banned(&coin) && !coins.iter().any(|c| c == &coin) {
            coins.push(coin);
        }
    }
    coins
}

fn fmt5(v: &Value) -> String {
    match json_f64(v) {
        Some(x) => format!("{x:.5}"),
        None => v.to_string(),
    }
}

pub fn run_universe(
    cfg: &Config,
    days: i64,
    write: bool,
    reports_dir: Option<&Path>,
) -> Result<i32> {
    let mut rows = Vec::new();
    for coin in cached_coins(cfg) {
        for name in ARB {
            let report = run_backtest(cfg, Some(name), days, false, reports_dir, write, &coin)
                .with_context(|| format!("universe {coin} {name} {days}d archive"))?;
            let perf = &report["performance"];
            let stats = &report["spread_stats_bps"];
            rows.push(json!({
                "strategy": name,
                "coin": coin,
                "trades": perf["trades"],
                "end_equity": perf["end_equity"],
                "pnl": perf["pnl"],
                "max_drawdown_pct": perf["max_drawdown_pct"],
                "soft_circuit": perf["soft_circuit"],
                "hard_circuit": perf["hard_circuit"],
                "mean": stats.get("mean").cloned().unwrap_or(Value::Null),
                "median": stats.get("median").cloned().unwrap_or(Value::Null),
                "min": stats.get("min").cloned().unwrap_or(Value::Null),
                "max": stats.get("max").cloned().unwrap_or(Value::Null),
                "known_edge_bps": report.get("known_next_settlement").and_then(|v| v.get("max_best_edge_bps")).cloned().unwrap_or(Value::Null),
                "days": days,
                "bars": report["sample"]["matched_hourly_bars"],
            }));
            println!(
                "{name} {coin} {days} trades {} pnl {}",
                perf["trades"], perf["pnl"]
            );
        }
    }
    if !crate::universe::is_banned_from_cfg("BTC", cfg) {
        let expiry = run_backtest(
            cfg,
            Some("okx_perp_vs_expiry"),
            days,
            false,
            reports_dir,
            write,
            "BTC",
        )?;
        rows.push(json!({
            "strategy": "okx_perp_vs_expiry",
            "coin": "BTC",
            "trades": expiry["performance"]["trades"],
            "end_equity": expiry["performance"]["end_equity"],
            "pnl": expiry["performance"]["pnl"],
            "max_drawdown_pct": expiry["performance"]["max_drawdown_pct"],
            "soft_circuit": expiry["performance"]["soft_circuit"],
            "hard_circuit": expiry["performance"]["hard_circuit"],
        }));
    }
    if write {
        let out_dir = reports_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root));
        fs::create_dir_all(&out_dir)?;
        let suffix = if days == 30 {
            String::new()
        } else {
            format!("_{days}D")
        };
        let md = out_dir.join(format!("MULTI_PAIR{suffix}.md"));
        let mut lines = vec![
            format!("# Multi-pair public backtests ({days} day caches)"),
            String::new(),
            "Locked BTC cache `backtest/data/btc_30d.json` is not overwritten. Thresholds were not loosened. Majors enter basis at 32 bps. Every other pair enters basis at 40 bps. Funding entry is the next OKX settlement plus the next HL hour versus 27 bps.".into(),
            String::new(),
            "| strategy | coin | trades | end equity | pnl | max dd % | soft | hard | mean | median | min | max |".into(),
            "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |".into(),
        ];
        for row in &rows {
            lines.push(format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                row["strategy"].as_str().unwrap_or(""),
                row["coin"].as_str().unwrap_or(""),
                row["trades"],
                fmt5(&row["end_equity"]),
                fmt5(&row["pnl"]),
                fmt5(&row["max_drawdown_pct"]),
                row["soft_circuit"],
                row["hard_circuit"],
                row.get("mean").map(fmt5).unwrap_or_default(),
                row.get("median").map(fmt5).unwrap_or_default(),
                row.get("min").map(fmt5).unwrap_or_default(),
                row.get("max").map(fmt5).unwrap_or_default(),
            ));
        }
        lines.push(String::new());
        lines.push("None of these samples is a 30% annualized claim.".into());
        lines.push(String::new());
        fs::write(&md, lines.join("\n"))?;
        fs::write(
            md.with_extension("json"),
            serde_json::to_string_pretty(&rows)? + "\n",
        )?;
        println!("wrote {}", md.display());
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn universe_excludes_banned_caches_and_reports_bad_archives() -> Result<()> {
        let mut cfg = crate::config::load_config(None)?;
        let root = crate::download::report_directory(&std::env::temp_dir())?;
        cfg.repo_root = root.clone();
        let data = root.join("backtest/data");
        fs::create_dir_all(&data)?;
        for name in [
            "eth_30d.json",
            "skhy_30d.json",
            "skhynix_perp_30d.json",
            "skhx_30d.json",
        ] {
            fs::write(data.join(name), "{broken")?;
        }
        assert_eq!(cached_coins(&cfg), ["BTC", "ETH"]);
        let missing = format!("{:#}", run_universe(&cfg, 30, false, None).unwrap_err());
        assert!(missing.contains("universe BTC") && missing.contains("missing cache"));
        cfg.blacklist.exact_tokens.push("BTC".into());
        let malformed = format!("{:#}", run_universe(&cfg, 30, false, None).unwrap_err());
        assert!(
            malformed.contains("universe ETH") && malformed.contains("line 1"),
            "{malformed}"
        );
        fs::remove_file(data.join("eth_30d.json"))?;
        fs::create_dir(data.join("eth_30d.json"))?;
        let unreadable = format!("{:#}", run_universe(&cfg, 30, false, None).unwrap_err());
        fs::remove_dir_all(root)?;
        assert!(
            unreadable.contains("universe ETH") && unreadable.contains("eth_30d.json"),
            "{unreadable}"
        );
        Ok(())
    }
}
