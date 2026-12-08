//! Compare strategies on existing linear HL/OKX archives.

use crate::{
    download::report_directory,
    sim::{read_linear_archive, run_backtest_from_archive},
    strategy::resolve_strategy_name,
    universe::is_banned_from_cfg,
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

const DEFAULT_STRATEGIES: &[&str] = &["hl_okx_basis", "funding_carry", "patient_funding_carry"];

#[derive(Serialize)]
pub struct BacktestCompareReport {
    pub report_dir: PathBuf,
    pub archives: Vec<PathBuf>,
    pub strategies: Vec<String>,
    pub runs: Vec<BacktestCompareRow>,
}

#[derive(Serialize)]
pub struct BacktestCompareRow {
    pub archive: PathBuf,
    pub coin: String,
    pub strategy: String,
    pub bars: usize,
    pub trades: usize,
    pub start_equity: f64,
    pub end_equity: f64,
    pub net_pnl: f64,
    pub return_pct: f64,
    pub spread_pnl: f64,
    pub funding_pnl: f64,
    pub fees: f64,
    pub max_drawdown_pct: f64,
    pub max_abs_close_spread_bps: Option<f64>,
    pub soft_circuit: bool,
    pub hard_circuit: bool,
}

/// Run every archive and strategy before creating the comparison report.
pub fn compare_archives(
    cfg: &Config,
    archives: &[PathBuf],
    strategies: &[String],
    days: Option<i64>,
    reports_dir: &Path,
) -> Result<BacktestCompareReport> {
    let destination = resolve_output_dir(&cfg.repo_root, reports_dir, true)?;
    ensure!(!archives.is_empty(), "at least one archive is required");
    ensure!(days.is_none_or(|d| d > 0), "days must be positive");
    let names = if strategies.is_empty() {
        DEFAULT_STRATEGIES.iter().map(|s| (*s).into()).collect()
    } else {
        strategies
            .iter()
            .map(|name| {
                ensure!(!name.trim().is_empty(), "strategy must not be empty");
                let name = resolve_strategy_name(cfg, Some(name))?;
                ensure!(
                    !matches!(
                        name.as_str(),
                        "cross_venue_basis" | "cross_venue_funding" | "okx_perp_vs_expiry"
                    ),
                    "strategy {name} does not support linear HL/OKX archives"
                );
                Ok(name)
            })
            .collect::<Result<Vec<_>>>()?
    };
    let mut runs = Vec::new();
    for archive in archives {
        let (meta, _) = read_linear_archive(cfg, archive)?;
        let coin = meta["coin"]
            .as_str()
            .filter(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric()))
            .with_context(|| format!("missing or invalid archive coin in {}", archive.display()))?;
        let spec = cfg.specs.get(coin);
        ensure!(
            ![
                Some(coin),
                meta["okx_inst_id"].as_str(),
                spec.map(|s| s.hl_coin.as_str()),
                spec.map(|s| s.okx_inst_id.as_str())
            ]
            .into_iter()
            .flatten()
            .any(|symbol| is_banned_from_cfg(symbol, cfg)),
            "blacklisted coin or contract in {}",
            archive.display()
        );
        let archive_days = meta["days"]
            .as_i64()
            .filter(|d| *d > 0)
            .with_context(|| format!("missing or invalid archive days in {}", archive.display()))?;
        ensure!(
            days.is_none_or(|d| d == archive_days),
            "--days must match the full {archive_days}-day archive {}",
            archive.display()
        );
        for name in &names {
            let doc = run_backtest_from_archive(
                cfg,
                Some(name),
                archive_days,
                false,
                None,
                false,
                coin,
                Some(archive),
            )
            .with_context(|| format!("{name} on {}", archive.display()))?;
            ensure!(
                doc["status"] != "INVALID_DECLARED_GAP",
                "INVALID_DECLARED_GAP: {} ({name})",
                archive.display()
            );
            let performance = &doc["performance"];
            let number = |key: &str| {
                performance[key]
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .with_context(|| {
                        format!(
                            "missing or invalid {key} for {name} on {}",
                            archive.display()
                        )
                    })
            };
            let boolean = |key: &str| {
                performance[key]
                    .as_bool()
                    .with_context(|| format!("missing {key} for {name} on {}", archive.display()))
            };
            runs.push(BacktestCompareRow {
                archive: archive.clone(),
                coin: coin.into(),
                strategy: name.clone(),
                bars: doc["sample"]["matched_hourly_bars"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .context("missing bar count")?,
                trades: performance["trades"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .context("missing trade count")?,
                start_equity: cfg.capital_usd,
                end_equity: number("end_equity")?,
                net_pnl: number("pnl")?,
                return_pct: number("pnl_pct_on_capital")?,
                spread_pnl: number("price_pnl")?,
                funding_pnl: number("funding")?,
                fees: number("fees")?,
                max_drawdown_pct: number("max_drawdown_pct")?,
                max_abs_close_spread_bps: doc["spread_stats_bps"]["max_abs"].as_f64(),
                soft_circuit: boolean("soft_circuit")?,
                hard_circuit: boolean("hard_circuit")?,
            });
        }
    }
    let report = BacktestCompareReport {
        report_dir: report_directory(&destination)?,
        archives: archives.to_vec(),
        strategies: names,
        runs,
    };
    fs::write(
        report.report_dir.join("backtest_compare.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    let mut md = String::from("# Linear archive backtest comparison\n\n| Archive | Coin | Strategy | Bars | Trades | Start equity | End equity | Net PnL | Return % | Spread PnL | Funding PnL | Fees | Max drawdown % | Max abs close spread bps | Soft circuit | Hard circuit |\n|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|\n");
    for row in &report.runs {
        writeln!(md,"| {} | {} | {} | {} | {} | {:.6} | {:.6} | {:.6} | {:.6} | {:.6} | {:.6} | {:.6} | {:.6} | {} | {} | {} |",
            row.archive.to_string_lossy().replace('|',"\\|").replace(['\r','\n']," "),row.coin,row.strategy,row.bars,row.trades,row.start_equity,
            row.end_equity,row.net_pnl,row.return_pct,row.spread_pnl,row.funding_pnl,row.fees,row.max_drawdown_pct,
            row.max_abs_close_spread_bps.map_or_else(||"—".into(),|value|format!("{value:.6}")),row.soft_circuit,row.hard_circuit)?;
    }
    fs::write(report.report_dir.join("backtest_compare.md"), md)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_archive_comparison_matches_individual_archive_runs() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let archive = cfg.repo_root.join("backtest/data/btc_30d.json");
        let original = fs::read(&archive)?;
        let root = report_directory(&std::env::temp_dir())?;
        let result = compare_archives(&cfg, std::slice::from_ref(&archive), &[], None, &root)?;
        assert_eq!(result.strategies, DEFAULT_STRATEGIES);
        assert_eq!(result.runs.len(), 3);
        assert!(result.report_dir.join("backtest_compare.json").is_file());
        assert!(result.report_dir.join("backtest_compare.md").is_file());
        for row in &result.runs {
            let direct = run_backtest_from_archive(
                &cfg,
                Some(&row.strategy),
                30,
                false,
                None,
                false,
                "BTC",
                Some(&archive),
            )?;
            let perf = &direct["performance"];
            assert_eq!(
                row.bars as u64,
                direct["sample"]["matched_hourly_bars"].as_u64().unwrap()
            );
            assert_eq!(row.trades as u64, perf["trades"].as_u64().unwrap());
            for (number, key) in [
                (row.end_equity, "end_equity"),
                (row.net_pnl, "pnl"),
                (row.return_pct, "pnl_pct_on_capital"),
                (row.spread_pnl, "price_pnl"),
                (row.funding_pnl, "funding"),
                (row.fees, "fees"),
                (row.max_drawdown_pct, "max_drawdown_pct"),
            ] {
                assert_eq!(number.to_bits(), perf[key].as_f64().unwrap().to_bits());
            }
            assert_eq!(
                row.max_abs_close_spread_bps,
                direct["spread_stats_bps"]["max_abs"].as_f64()
            );
            assert_eq!(row.soft_circuit, perf["soft_circuit"]);
            assert_eq!(row.hard_circuit, perf["hard_circuit"]);
        }
        assert_eq!(fs::read(archive)?, original);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn invalid_second_archive_never_publishes_partial_output() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let dir = report_directory(&std::env::temp_dir())?;
        let archive = cfg.repo_root.join("backtest/data/btc_30d.json");
        let banned = dir.join("banned.json");
        fs::write(&banned, r#"{"coin":"SKHYNIX","days":30}"#)?;
        let output = dir.join("reports");
        let error = compare_archives(
            &cfg,
            &[archive, banned],
            &["hl_okx_basis".into()],
            None,
            &output,
        )
        .err()
        .context("expected refusal")?;
        assert!(error.to_string().contains("blacklisted"));
        assert!(!output.exists());
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
