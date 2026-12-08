//! Compare strategies on existing linear HL/OKX or cross-venue archives.

use crate::{
    download::report_directory,
    sim::{read_linear_archive, run_backtest_capturing},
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equity_csv: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trades_csv: Option<PathBuf>,
}

/// Run every archive and strategy before creating the comparison report.
pub fn compare_archives(
    cfg: &Config,
    archives: &[PathBuf],
    strategies: &[String],
    days: Option<i64>,
    reports_dir: &Path,
) -> Result<BacktestCompareReport> {
    compare_archives_with_options(cfg, archives, strategies, days, reports_dir, false)
}

/// Compare linear archive runs and optionally write equity and trade CSVs for each row.
pub fn compare_archives_with_options(
    cfg: &Config,
    archives: &[PathBuf],
    strategies: &[String],
    days: Option<i64>,
    reports_dir: &Path,
    export_csv: bool,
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
    let mut exports = Vec::new();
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
            let mut artifacts = None;
            let doc = run_backtest_capturing(
                cfg,
                Some(name),
                archive_days,
                false,
                None,
                false,
                coin,
                Some(archive),
                export_csv.then_some(&mut artifacts),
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
                equity_csv: None,
                trades_csv: None,
            });
            if let Some(artifacts) = artifacts {
                exports.push(artifacts);
            }
        }
    }
    let report_dir = report_directory(&destination)?;
    for (index, (row, artifacts)) in runs.iter_mut().zip(exports).enumerate() {
        let suffix = format!(
            "_{:02}_{}_{}",
            index + 1,
            row.coin.to_ascii_lowercase(),
            row.strategy
        );
        let (equity, trades) = artifacts.write_csv(&report_dir, &suffix)?;
        row.equity_csv = Some(equity);
        row.trades_csv = Some(trades);
    }
    let report = BacktestCompareReport {
        report_dir,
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

/// Results for a cross-venue comparison over one archive directory.
#[derive(Serialize)]
pub struct VenueCompareReport {
    pub report_dir: PathBuf,
    pub venue_archive_dir: PathBuf,
    pub strategies: Vec<String>,
    pub runs: Vec<serde_json::Value>,
}

/// Discover available pairs and compare cross-venue strategies without modifying the archives.
pub fn compare_venue_archives(
    cfg: &Config,
    venue_archive_dir: &Path,
    coins: &[String],
    pairs: &[String],
    strategies: &[String],
    reports_dir: &Path,
) -> Result<VenueCompareReport> {
    use crate::venues::{
        cross_sim::{ordered_pair_or_sorted, run_cross_backtest_from_archive},
        registry::{get_venue, is_locked_hl_okx, require_not_locked},
    };
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};

    let destination = resolve_output_dir(&cfg.repo_root, reports_dir, true)?;
    ensure!(
        venue_archive_dir.is_dir(),
        "venue archive directory does not exist: {}",
        venue_archive_dir.display()
    );
    let names = if strategies.is_empty() {
        vec!["cross_venue_basis".to_owned()]
    } else {
        strategies
            .iter()
            .map(|name| {
                let resolved = resolve_strategy_name(cfg, Some(name))?;
                ensure!(
                    matches!(
                        resolved.as_str(),
                        "cross_venue_basis" | "cross_venue_funding"
                    ),
                    "strategy {resolved} does not support cross-venue archives"
                );
                Ok(resolved)
            })
            .collect::<Result<Vec<_>>>()?
    };
    let mut selected_coins = BTreeSet::new();
    for coin in coins {
        let coin = coin.trim().to_ascii_uppercase();
        ensure!(!is_banned_from_cfg(&coin, cfg), "blacklisted coin {coin}");
        ensure!(
            !coin.is_empty() && coin.bytes().all(|b| b.is_ascii_alphanumeric()),
            "invalid coin {coin:?}"
        );
        selected_coins.insert(coin);
    }
    let mut selected_pairs = BTreeSet::new();
    for pair in pairs {
        let (left, right) = pair
            .split_once([':', '/'])
            .with_context(|| format!("invalid pair {pair:?}; use left:right or left/right"))?;
        let left = get_venue(left.trim())?.name;
        let right = get_venue(right.trim())?.name;
        ensure!(left != right, "pair venues must differ: {pair}");
        require_not_locked(left, right)?;
        selected_pairs.insert(ordered_pair_or_sorted(left, right));
    }

    let mut available = BTreeMap::<String, BTreeSet<&str>>::new();
    for entry in fs::read_dir(venue_archive_dir)? {
        let entry = entry?;
        let filename = entry.file_name();
        let Some((coin, venue)) = filename
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .and_then(|stem| stem.split_once('_'))
        else {
            continue;
        };
        let Ok(spec) = get_venue(venue) else { continue };
        let upper = coin.to_ascii_uppercase();
        if coin == "fx"
            || coin.is_empty()
            || !coin.bytes().all(|b| b.is_ascii_alphanumeric())
            || is_banned_from_cfg(&upper, cfg)
            || (!selected_coins.is_empty() && !selected_coins.contains(&upper))
            || coin != upper.to_ascii_lowercase()
            || venue != spec.name
            || !entry.path().is_file()
        {
            continue;
        }
        available.entry(upper).or_default().insert(spec.name);
    }

    let mut runs = Vec::new();
    for (coin, venues) in available {
        for &left in &venues {
            for &right in venues
                .range::<&str, _>((std::ops::Bound::Excluded(left), std::ops::Bound::Unbounded))
            {
                if is_locked_hl_okx(left, right) {
                    continue;
                }
                let pair = ordered_pair_or_sorted(left, right);
                if !selected_pairs.is_empty() && !selected_pairs.contains(&pair) {
                    continue;
                }
                for strategy in &names {
                    let (left, right) = (&pair.0, &pair.1);
                    let doc = run_cross_backtest_from_archive(
                        cfg,
                        strategy,
                        Some(&coin),
                        Some(left),
                        Some(right),
                        false,
                        None,
                        Some(venue_archive_dir),
                    )
                    .with_context(|| format!("{coin} {left}/{right} {strategy}"))?;
                    let performance = &doc["performance"];
                    let return_pct = performance["pnl"]
                        .as_f64()
                        .zip(doc["shared_risk"]["capital_usd"].as_f64())
                        .map(|(pnl, capital)| pnl / capital * 100.0);
                    runs.push(json!({
                        "coin": coin, "left": left, "right": right, "strategy": strategy,
                        "bars": doc["coverage"]["matched_bars"], "trades": performance["trades"],
                        "net_pnl": performance["pnl"], "return_pct": return_pct,
                        "max_drawdown_pct": performance["max_drawdown_pct"],
                        "max_abs_close_spread_bps": doc["spread"]["max_abs_bps"],
                        "hurdle_bps": doc["costs"]["entry_hurdle_bps"],
                        "cost_clears": performance["fills_clearing_all_in_cost"],
                        "status": doc["status"].as_str().unwrap_or("ran"),
                    }));
                }
            }
        }
    }
    ensure!(
        !runs.is_empty(),
        "no valid coin and venue pair combinations found"
    );
    let report = VenueCompareReport {
        report_dir: report_directory(&destination)?,
        venue_archive_dir: venue_archive_dir.to_owned(),
        strategies: names,
        runs,
    };
    fs::write(
        report.report_dir.join("backtest_compare_venues.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    let mut markdown = String::from("# Cross-venue backtest comparison\n\n| Coin | Pair | Strategy | Bars | Trades | Net PnL $ | Return % | Max DD % | Max Close bps | Hurdle bps | Cost Clears | Status |\n|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|\n");
    for row in &report.runs {
        let cell = |key: &str| match &row[key] {
            serde_json::Value::Null => "—".into(),
            serde_json::Value::String(s) => s.clone(),
            value => value.to_string(),
        };
        writeln!(
            markdown,
            "| {} | {}/{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            cell("coin"),
            cell("left"),
            cell("right"),
            cell("strategy"),
            cell("bars"),
            cell("trades"),
            cell("net_pnl"),
            cell("return_pct"),
            cell("max_drawdown_pct"),
            cell("max_abs_close_spread_bps"),
            cell("hurdle_bps"),
            cell("cost_clears"),
            cell("status"),
        )?;
    }
    fs::write(
        report.report_dir.join("backtest_compare_venues.md"),
        markdown,
    )?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::run_backtest_from_archive;

    #[test]
    fn csv_exports_distinguish_duplicate_archive_runs() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let archive = cfg.repo_root.join("backtest/data/btc_30d.json");
        let archives = [archive.clone(), archive];
        let strategies = ["hl_okx_basis".into()];
        let root = report_directory(&std::env::temp_dir())?;
        let plain = compare_archives(&cfg, &archives, &strategies, None, &root)?;
        let exported =
            compare_archives_with_options(&cfg, &archives, &strategies, None, &root, true)?;
        assert_eq!(fs::read_dir(&plain.report_dir)?.count(), 2);
        assert_eq!(fs::read_dir(&exported.report_dir)?.count(), 6);
        assert_eq!(
            fs::read(plain.report_dir.join("backtest_compare.md"))?,
            fs::read(exported.report_dir.join("backtest_compare.md"))?
        );
        for (index, (before, after)) in plain.runs.iter().zip(&exported.runs).enumerate() {
            let before = serde_json::to_value(before)?;
            let mut after = serde_json::to_value(after)?;
            for kind in ["equity", "trades"] {
                let field = format!("{kind}_csv");
                assert!(before.get(&field).is_none());
                let file = exported.report_dir.join(format!(
                    "backtest_{kind}_{:02}_btc_hl_okx_basis.csv",
                    index + 1
                ));
                assert_eq!(
                    after.as_object_mut().unwrap().remove(&field),
                    Some(serde_json::to_value(&file)?)
                );
                let rows = fs::read_to_string(file)?.lines().count() - 1;
                assert_eq!(
                    serde_json::json!(rows),
                    before[if kind == "equity" { "bars" } else { "trades" }]
                );
            }
            assert_eq!(before, after);
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn venue_comparison_matches_direct_runs() -> Result<()> {
        use crate::{timeutil::HOUR_MS, venues::cross_sim::run_cross_backtest_from_archive};
        use serde_json::json;

        let cfg = crate::config::load_config(None)?;
        let root = report_directory(&std::env::temp_dir())?;
        let start = 8 * HOUR_MS;
        let candles: Vec<_> = (0..24)
            .map(|i| json!({"ts": start + i * HOUR_MS, "close": 100.0}))
            .collect();
        for venue in ["okx", "hl", "bitget"] {
            let interval = if venue == "hl" { 1 } else { 8 };
            let funding: Vec<_> = (0..24)
                .step_by(interval)
                .map(|i| json!({"ts": start + i as i64 * HOUR_MS, "rate": 0.0}))
                .collect();
            fs::write(
                root.join(format!("btc_{venue}.json")),
                serde_json::to_vec(&json!({
                    "venue":venue, "coin":"BTC", "symbol":"BTC", "coverage_status":"COMPLETE",
                    "window_start_ms":start, "window_end_ms":start + 24 * HOUR_MS,
                    "published_interval_hours":interval, "candles":candles, "funding":funding
                }))?,
            )?;
        }
        for quote in ["usdcusd", "usdtusd"] {
            let candles: Vec<_> = (0..24)
                .map(|i| json!({"ts": start + i * HOUR_MS, "close": 1.0}))
                .collect();
            fs::write(
                root.join(format!("fx_{quote}.json")),
                serde_json::to_vec(&json!({
                    "pair":quote.to_uppercase(), "coverage_status":"COMPLETE", "candles":candles
                }))?,
            )?;
        }
        let reports = root.join("reports");
        let out = compare_venue_archives(&cfg, &root, &[], &[], &[], &reports)?;
        assert_eq!(out.runs.len(), 2);
        let pairs: std::collections::BTreeSet<_> = out
            .runs
            .iter()
            .map(|row| {
                (
                    row["left"].as_str().unwrap(),
                    row["right"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(pairs, [("hl", "bitget"), ("okx", "bitget")].into());
        for row in &out.runs {
            let direct = run_cross_backtest_from_archive(
                &cfg,
                "cross_venue_basis",
                Some("BTC"),
                row["left"].as_str(),
                row["right"].as_str(),
                false,
                None,
                Some(&root),
            )?;
            assert_eq!(row["status"], "ran");
            assert_eq!(row["bars"], 24);
            assert_eq!(row["trades"], direct["performance"]["trades"]);
            assert_eq!(row["net_pnl"], direct["performance"]["pnl"]);
            assert_eq!(row["hurdle_bps"], direct["costs"]["entry_hurdle_bps"]);
        }
        for extension in ["json", "md"] {
            assert!(out
                .report_dir
                .join(format!("backtest_compare_venues.{extension}"))
                .is_file());
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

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
