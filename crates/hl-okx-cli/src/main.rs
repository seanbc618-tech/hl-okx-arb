//! Rust CLI for the HL x OKX paper and backtest program.
//!
//! Public market data only. This binary does not attach API keys, does not
//! send orders. Paper execution is simulated against public books. New reports go under
//! `paper/reports/rust/` so already-landed Python reports stay untouched.

use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use hl_okx_core::config::load_config;
use hl_okx_core::expiry::run_expiry_backtest;
use hl_okx_core::global::{
    scan::{run_global_scan, GlobalScanConfig, VENUES},
    AssetClass,
};
use hl_okx_core::intrabar;
use hl_okx_core::sim::{run_backtest, run_backtest_with_csv};
use hl_okx_core::strategy::{list_strategies, resolve_strategy_name};
use hl_okx_core::stress;
use hl_okx_core::universe_run::run_universe;
use hl_okx_core::venues::cross_sim::run_venue_shortlist;
use hl_okx_core::venues::edge_report::run_edge_search;
use hl_okx_core::venues::scan::run_scan;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "hl-okx-arb",
    about = "HL-OKX paper/backtest CLI (public data only, Rust)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Rank public global spreads and verify top candidates with L2 depth.
    GlobalScan {
        /// Select ondo_perp, ondo_spot, hl_hip3, lighter, paradex, aster or ostium (default all).
        #[arg(long)]
        venue: Vec<String>,
        #[arg(long, default_value = "xyz")]
        hip3_dex: String,
        #[arg(long, value_parser = ["crypto", "equity", "etf", "commodity", "fx"])]
        asset_class: Vec<String>,
        #[arg(long)]
        asset: Vec<String>,
        #[arg(long, default_value_t = 1000.0, allow_negative_numbers = true)]
        notional_usd: f64,
        #[arg(long, default_value_t = 10)]
        verify_top: usize,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Print registered strategy plugins. Default remains hl_okx_basis.
    ListStrategies,
    /// Run all five offline preflight checks.
    Doctor {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Run six deterministic offline L2 stress scenarios.
    StressL2 {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Validate the paper configuration without writing any files.
    ConfigCheck {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Validate and atomically pack recorded L2 sessions into a new JSONL file.
    SnapshotsPack {
        #[arg(long, required = true)]
        input: Vec<PathBuf>,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, allow_negative_numbers = true)]
        start_ms: Option<i64>,
        #[arg(long, allow_negative_numbers = true)]
        end_ms: Option<i64>,
        #[arg(long, value_delimiter = ',')]
        coins: Option<Vec<String>>,
    },
    /// Inspect recorded L2 snapshot sessions offline.
    SnapshotsInspect {
        #[arg(long, required = true)]
        input: Vec<PathBuf>,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
        #[arg(long)]
        strict: bool,
    },
    /// Audit archive coverage without modifying input files.
    ArchiveInspect {
        #[arg(long)]
        path: PathBuf,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
        #[arg(long)]
        strict: bool,
    },
    /// Summarize one or more watch logs offline.
    WatchReport {
        #[arg(long, required = true)]
        input: Vec<PathBuf>,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Summarize a paper run directory offline.
    PaperReport {
        #[arg(long)]
        run_dir: PathBuf,
        #[arg(long)]
        compare_dir: Vec<PathBuf>,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Replay recorded public L2 frames offline.
    ReplayL2 {
        #[arg(long, required = true)]
        input: Vec<PathBuf>,
        #[arg(long, allow_negative_numbers = true)]
        start_ms: Option<i64>,
        #[arg(long, allow_negative_numbers = true)]
        end_ms: Option<i64>,
        #[arg(long)]
        strategy: Option<String>,
        #[arg(long, conflicts_with = "strategy")]
        compare_strategies: bool,
        #[arg(long)]
        entry_bps_grid: Option<String>,
        /// Export per-frame equity and simulated trade and funding CSVs.
        #[arg(long)]
        export_csv: bool,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Run the deterministic paper acceptance replay.
    Accept,
    /// Archive a public market research snapshot.
    ResearchSnapshot {
        /// Archive contract overlap, raw per-coin books and seven-day funding as well.
        #[arg(long)]
        detailed: bool,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Download public hourly HL and OKX history into a new archive.
    Download {
        #[arg(long, default_value = "BTC")]
        coin: String,
        #[arg(long, default_value_t = 30, allow_negative_numbers = true)]
        days: i64,
        #[arg(long)]
        output_dir: PathBuf,
    },
    /// Archive a public cross-venue hourly history window.
    DownloadVenue {
        #[arg(long)]
        venue: String,
        #[arg(long)]
        coin: String,
        #[arg(long, allow_negative_numbers = true)]
        start_ms: i64,
        #[arg(long, allow_negative_numbers = true)]
        end_ms: i64,
        #[arg(long)]
        output_dir: PathBuf,
    },
    /// Archive public Kraken USDT/USD and USDC/USD hourly close data.
    DownloadFx {
        #[arg(long, allow_negative_numbers = true)]
        start_ms: i64,
        #[arg(long, allow_negative_numbers = true)]
        end_ms: i64,
        #[arg(long)]
        output_dir: PathBuf,
    },
    /// Compare strategies across read-only linear or cross-venue archives.
    BacktestCompare {
        #[arg(long, required_unless_present = "venue_archive_dir")]
        archive: Vec<PathBuf>,
        #[arg(long, conflicts_with_all = ["archive", "days"])]
        venue_archive_dir: Option<PathBuf>,
        #[arg(long, requires = "venue_archive_dir")]
        coin: Vec<String>,
        #[arg(long, requires = "venue_archive_dir")]
        pair: Vec<String>,
        #[arg(long)]
        strategy: Vec<String>,
        #[arg(long, allow_negative_numbers = true)]
        days: Option<i64>,
        /// Export hourly equity and closed trades for linear backtests.
        #[arg(long, conflicts_with = "venue_archive_dir")]
        export_csv: bool,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Run the BTC backtest against the frozen cache.
    BacktestBtc {
        #[arg(long, default_value_t = 30, allow_negative_numbers = true)]
        days: i64,
        #[arg(long)]
        strategy: Option<String>,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Analysis-only public scan. No orders and no keys.
    Scan {
        #[arg(long)]
        watch: bool,
        #[arg(long, default_value_t = 300, requires = "watch")]
        duration_seconds: u64,
        #[arg(
            long,
            default_value_t = 15.0,
            allow_negative_numbers = true,
            requires = "watch"
        )]
        interval_seconds: f64,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Hourly-close backtest against an existing cache. Does not rewrite the cache.
    Backtest {
        #[arg(long)]
        strategy: Option<String>,
        #[arg(long, default_value_t = 30, allow_negative_numbers = true)]
        days: i64,
        #[arg(long, default_value = "BTC")]
        coin: String,
        /// Refused. Locked caches are read-only.
        #[arg(long)]
        refresh: bool,
        /// Replay a complete HL/OKX linear archive from the download command.
        #[arg(long, conflicts_with = "refresh")]
        archive: Option<PathBuf>,
        /// Replay downloaded cross-venue and optional FX archives from this directory.
        #[arg(long,conflicts_with_all=["refresh","archive"])]
        venue_archive_dir: Option<PathBuf>,
        #[arg(long)]
        left: Option<String>,
        #[arg(long)]
        right: Option<String>,
        /// Export hourly equity and closed trades for linear backtests.
        #[arg(long)]
        export_csv: bool,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Every cached linear pair. Writes under paper/reports/rust, not over MULTI_PAIR.
    BacktestUniverse {
        #[arg(long, default_value_t = 30, allow_negative_numbers = true)]
        days: i64,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Cross-venue shortlist. Reads xvenue caches. Does not rewrite them.
    BacktestVenues {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// SOL and other liquid coins: hourly-close shortlist plus one public book snapshot.
    /// Does not rewrite locked caches or landed reports. Does not place orders.
    EdgeSearch {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Alt close-fill stress. Does not rewrite the landed stress report.
    StressAltBasis {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// 1m/5m check using frozen data or a freshly archived public snapshot.
    StressAltIntrabar {
        #[arg(long)]
        fetch: bool,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Run a finite, public-market paper simulation.
    Paper {
        #[arg(long, default_value_t = 120)]
        duration_seconds: u64,
        #[arg(long, default_value_t = 10.0, allow_negative_numbers = true)]
        interval_seconds: f64,
        #[arg(long)]
        strategy: Option<String>,
        /// Use an isolated directory for logs and state.
        #[arg(long)]
        run_dir: Option<PathBuf>,
        /// Append complete public L2 frames to snapshots.jsonl.
        #[arg(long)]
        record_books: bool,
    },
    /// Measure public endpoint latency (five samples per endpoint).
    Rtt {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let destination = match &cli.cmd {
        Cmd::ResearchSnapshot { reports_dir, .. }
        | Cmd::Backtest { reports_dir, .. }
        | Cmd::BacktestBtc { reports_dir, .. }
        | Cmd::BacktestUniverse { reports_dir, .. }
        | Cmd::BacktestVenues { reports_dir }
        | Cmd::EdgeSearch { reports_dir }
        | Cmd::Rtt { reports_dir }
        | Cmd::Scan {
            reports_dir,
            watch: false,
            ..
        }
        | Cmd::StressAltBasis { reports_dir }
        | Cmd::StressAltIntrabar { reports_dir, .. } => reports_dir.as_deref(),
        _ => None,
    };
    if let Some(dir) = destination {
        validate_report_dir(dir)?;
    }
    let output = |destination: Option<&std::path::Path>| -> Result<PathBuf> {
        let cfg = load_config(None)?;
        let default = hl_okx_core::sim::default_reports(&cfg);
        let dir = hl_okx_core::download::report_directory(destination.unwrap_or(&default))?;
        println!("reports {}", dir.display());
        Ok(dir)
    };
    let report_dir = match &cli.cmd {
        Cmd::ListStrategies
        | Cmd::GlobalScan { .. }
        | Cmd::Doctor { .. }
        | Cmd::ConfigCheck { .. }
        | Cmd::StressL2 { .. }
        | Cmd::Paper { .. }
        | Cmd::Scan { watch: true, .. }
        | Cmd::ReplayL2 { .. }
        | Cmd::PaperReport { .. }
        | Cmd::WatchReport { .. }
        | Cmd::ArchiveInspect { .. }
        | Cmd::SnapshotsInspect { .. }
        | Cmd::SnapshotsPack { .. }
        | Cmd::BacktestCompare { .. }
        | Cmd::Download { .. }
        | Cmd::DownloadVenue { .. }
        | Cmd::DownloadFx { .. }
        | Cmd::Accept
        | Cmd::Backtest { .. }
        | Cmd::BacktestBtc { .. }
        | Cmd::BacktestUniverse { .. } => None,
        _ => Some(output(destination)?),
    };
    let code = match cli.cmd {
        Cmd::GlobalScan {
            venue,
            hip3_dex,
            asset_class,
            asset,
            notional_usd,
            verify_top,
            reports_dir,
        } => {
            let venues = if venue.is_empty() {
                VENUES.to_vec()
            } else {
                venue
                    .iter()
                    .map(|name| {
                        VENUES
                            .into_iter()
                            .find(|id| id.as_str() == name)
                            .with_context(|| format!("unknown --venue {name:?}"))
                    })
                    .collect::<Result<Vec<_>>>()?
            };
            let asset_classes = asset_class
                .iter()
                .map(|class| match class.as_str() {
                    "crypto" => Ok(AssetClass::Crypto),
                    "equity" => Ok(AssetClass::Equity),
                    "etf" => Ok(AssetClass::Etf),
                    "commodity" => Ok(AssetClass::Commodity),
                    "fx" => Ok(AssetClass::Fx),
                    _ => bail!("unknown --asset-class {class:?}"),
                })
                .collect::<Result<Vec<_>>>()?;
            let cfg = load_config(None)?;
            let options = GlobalScanConfig {
                venues,
                hip3_dex,
                asset_classes,
                assets: asset,
                notional_usd,
                verify_top,
                ..GlobalScanConfig::default()
            };
            let report = run_global_scan(&cfg, &options, reports_dir.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            0
        }
        Cmd::ListStrategies => cmd_list(),
        Cmd::Doctor { reports_dir } => {
            if let Some(dir) = reports_dir.as_deref() {
                let root = hl_okx_core::config::default_repo_root()?;
                validate_report_dir_under_with_rust_output(&root, dir, true)?;
            }
            let report = hl_okx_core::doctor::run_doctor(reports_dir.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            i32::from(!report.ok)
        }
        Cmd::StressL2 { reports_dir } => {
            let cfg = load_config(None)?;
            if let Some(dir) = reports_dir.as_deref() {
                validate_report_dir_under_with_rust_output(&cfg.repo_root, dir, true)?;
            }
            let report =
                hl_okx_core::paper::stress_l2::run_stress_l2(&cfg, reports_dir.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.ok {
                bail!(
                    "L2 stress suite passed {} of {} scenarios",
                    report.scenarios_passed,
                    report.scenarios_total
                );
            }
            0
        }
        Cmd::ConfigCheck { config } => {
            let report = hl_okx_core::config_check::check_config(config.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.ok {
                let failed = report
                    .checks
                    .iter()
                    .filter(|check| !check.ok)
                    .map(|check| check.name)
                    .collect::<Vec<_>>();
                bail!("configuration failed checks: {}", failed.join(", "));
            }
            0
        }
        Cmd::SnapshotsPack {
            input,
            output,
            start_ms,
            end_ms,
            coins,
        } => {
            let parent = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            validate_report_dir(parent)?;
            let cfg = load_config(None)?;
            let summary = hl_okx_core::paper::pack::pack_snapshots(
                &cfg,
                &input,
                &output,
                start_ms,
                end_ms,
                coins.as_deref(),
            )?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
            0
        }
        Cmd::SnapshotsInspect {
            input,
            reports_dir,
            strict,
        } => {
            use hl_okx_core::paper::inspect_snapshots::{inspect_snapshots, write_report};
            let cfg = load_config(None)?;
            if let Some(dir) = reports_dir.as_deref() {
                validate_report_dir_under_with_rust_output(&cfg.repo_root, dir, true)?;
            }
            let mut report = inspect_snapshots(&cfg, &input)?;
            let failed = strict && !report.ok;
            if let Some(dir) = reports_dir.as_deref().filter(|_| !failed) {
                write_report(&mut report, dir)?;
            }
            println!("{}", serde_json::to_string_pretty(&report)?);
            if failed {
                bail!("snapshot inspection failed strict validation");
            }
            0
        }
        Cmd::ArchiveInspect {
            path,
            reports_dir,
            strict,
        } => {
            if let Some(dir) = reports_dir.as_deref() {
                let cfg = load_config(None)?;
                validate_report_dir_under_with_rust_output(&cfg.repo_root, dir, true)?;
            }
            let mut doc = hl_okx_core::inspect::inspect_archives(&path)?;
            let failed = strict && doc["complete"] != true;
            if !failed {
                if let Some(dir) = reports_dir.as_deref() {
                    hl_okx_core::inspect::write_inspection(&mut doc, dir)?;
                }
            }
            println!("{}", serde_json::to_string_pretty(&doc)?);
            if failed {
                bail!("archive inspection failed strict validation");
            }
            0
        }
        Cmd::WatchReport { input, reports_dir } => {
            let cfg = load_config(None)?;
            let default = hl_okx_core::sim::default_reports(&cfg);
            let destination = reports_dir.as_deref().unwrap_or(&default);
            validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
            let doc = hl_okx_core::venues::watch::summarize_watch_logs(&cfg, &input, destination)?;
            println!("{}", serde_json::to_string_pretty(&doc)?);
            0
        }
        Cmd::PaperReport {
            run_dir,
            compare_dir,
            reports_dir,
        } => {
            let cfg = load_config(None)?;
            let default = hl_okx_core::sim::default_reports(&cfg);
            let destination = reports_dir.as_deref().unwrap_or(&default);
            validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
            let summary = if compare_dir.is_empty() {
                serde_json::to_string_pretty(&hl_okx_core::paper::report::summarize_run(
                    &run_dir,
                    destination,
                )?)?
            } else {
                let dirs: Vec<_> = std::iter::once(run_dir).chain(compare_dir).collect();
                serde_json::to_string_pretty(&hl_okx_core::paper::report::compare_runs(
                    &dirs,
                    destination,
                )?)?
            };
            println!("{summary}");
            0
        }
        Cmd::ReplayL2 {
            input,
            start_ms,
            end_ms,
            strategy,
            compare_strategies,
            entry_bps_grid,
            export_csv,
            reports_dir,
        } => {
            let mut cfg = load_config(None)?;
            cfg.strategy = resolve_strategy_name(&cfg, strategy.as_deref())?;
            let default = hl_okx_core::sim::default_reports(&cfg);
            let destination = reports_dir.as_deref().unwrap_or(&default);
            validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
            let options = hl_okx_core::paper::replay::ReplayOptions {
                start_ms,
                end_ms,
                export_csv,
            };
            let summary = if compare_strategies || entry_bps_grid.is_some() {
                serde_json::to_string_pretty(
                    &hl_okx_core::paper::replay::replay_batch_with_options(
                        &cfg,
                        &input,
                        destination,
                        compare_strategies,
                        entry_bps_grid.as_deref(),
                        options,
                    )?,
                )?
            } else {
                serde_json::to_string_pretty(&hl_okx_core::paper::replay::replay_with_options(
                    cfg,
                    &input,
                    destination,
                    options,
                )?)?
            };
            println!("{summary}");
            0
        }
        Cmd::Download {
            coin,
            days,
            output_dir,
        } => {
            validate_report_dir(&output_dir)?;
            let file =
                hl_okx_core::download::linear(&load_config(None)?, &coin, days, &output_dir)?;
            println!("{}", file.display());
            0
        }
        Cmd::DownloadVenue {
            venue,
            coin,
            start_ms,
            end_ms,
            output_dir,
        } => {
            validate_report_dir(&output_dir)?;
            let cfg = load_config(None)?;
            let path = hl_okx_core::download::venue_history(
                &cfg,
                &venue,
                &coin,
                start_ms,
                end_ms,
                &output_dir,
            )?;
            println!("{}", path.display());
            0
        }
        Cmd::DownloadFx {
            start_ms,
            end_ms,
            output_dir,
        } => {
            validate_report_dir(&output_dir)?;
            println!(
                "{}",
                hl_okx_core::download::fx_history(start_ms, end_ms, &output_dir)?.display()
            );
            0
        }
        Cmd::ResearchSnapshot { detailed, .. } => {
            let cfg = load_config(None)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?;
            let snapshot = hl_okx_core::venues::scan::fetch_public_snapshot(&cfg, now)?;
            let dir = report_dir
                .as_deref()
                .context("missing research snapshot report directory")?;
            hl_okx_core::download::write_new_json(&dir.join("public_snapshot.json"), &snapshot)?;
            if detailed {
                hl_okx_core::research::collect(&cfg, dir)?;
            }
            0
        }
        Cmd::Accept => {
            let result = hl_okx_core::paper::acceptance::check(&load_config(None)?)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            0
        }
        Cmd::BacktestCompare {
            archive,
            venue_archive_dir,
            coin,
            pair,
            strategy,
            days,
            export_csv,
            reports_dir,
        } => {
            let cfg = load_config(None)?;
            let default = hl_okx_core::sim::default_reports(&cfg);
            let destination = reports_dir.as_deref().unwrap_or(&default);
            let json = if let Some(dir) = venue_archive_dir {
                serde_json::to_string_pretty(&hl_okx_core::compare::compare_venue_archives(
                    &cfg,
                    &dir,
                    &coin,
                    &pair,
                    &strategy,
                    destination,
                )?)?
            } else {
                serde_json::to_string_pretty(&hl_okx_core::compare::compare_archives_with_options(
                    &cfg,
                    &archive,
                    &strategy,
                    days,
                    destination,
                    export_csv,
                )?)?
            };
            println!("{json}");
            0
        }
        Cmd::BacktestBtc {
            days,
            strategy,
            reports_dir,
        } => {
            ensure!(days > 0, "days must be positive");
            let cfg = load_config(None)?;
            let strategy = resolve_strategy_name(&cfg, strategy.as_deref())?;
            let report_dir = Some(output(reports_dir.as_deref())?);
            let report = run_backtest(
                &cfg,
                Some(&strategy),
                days,
                false,
                report_dir.as_deref(),
                true,
                "BTC",
            )?;
            println!("{}", report["performance"]);
            0
        }
        Cmd::Scan {
            watch: true,
            duration_seconds,
            interval_seconds,
            reports_dir,
        } => {
            let cfg = load_config(None)?;
            let default = hl_okx_core::sim::default_reports(&cfg);
            let destination = reports_dir.as_deref().unwrap_or(&default);
            validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
            let doc = hl_okx_core::venues::watch::run_scan_watch(
                &cfg,
                duration_seconds,
                interval_seconds,
                destination,
            )?;
            println!("{}", serde_json::to_string_pretty(&doc)?);
            0
        }
        Cmd::Scan { .. } => {
            let cfg = load_config(None)?;
            let doc = run_scan(&cfg, true, report_dir.as_deref(), None)?;
            let counts = &doc["counts"];
            println!(
                "scan {} beijing {} scanned {} skipped {} basis_clears {} funding_clears {} orders_submitted {}",
                doc["clock"]["utc"].as_str().unwrap_or(""),
                doc["clock"]["beijing"].as_str().unwrap_or(""),
                counts["scanned"],
                counts["skipped"],
                counts["basis_clears"],
                counts["funding_clears"],
                doc["orders_submitted"]
            );
            if let Some(wrote) = doc.get("wrote") {
                println!("wrote {}", wrote["markdown"].as_str().unwrap_or(""));
                println!("wrote {}", wrote["json"].as_str().unwrap_or(""));
            }
            0
        }
        Cmd::Backtest {
            strategy,
            days,
            coin,
            refresh,
            archive,
            venue_archive_dir,
            left,
            right,
            export_csv,
            reports_dir,
        } => {
            if refresh {
                bail!("refusing --refresh: locked caches are read-only in this port");
            }
            let mut cfg = load_config(None)?;
            let name = resolve_strategy_name(&cfg, strategy.as_deref())?;
            ensure!(days > 0, "days must be positive");
            ensure!(
                !hl_okx_core::universe::is_banned_from_cfg(&coin, &cfg),
                "blacklisted coin {coin}"
            );
            let cross_venue = matches!(name.as_str(), "cross_venue_basis" | "cross_venue_funding");
            ensure!(
                venue_archive_dir.is_none() || cross_venue,
                "--venue-archive-dir requires a cross-venue strategy"
            );
            ensure!(
                (left.is_none() && right.is_none()) || cross_venue,
                "--left and --right require a cross-venue strategy"
            );
            ensure!(
                archive.is_none() || !(cross_venue || name == "okx_perp_vs_expiry"),
                "this archive format is for Hyperliquid/OKX linear perpetuals"
            );
            for venue in [left.as_deref(), right.as_deref()].into_iter().flatten() {
                hl_okx_core::venues::registry::get_venue(venue)?;
            }
            ensure!(
                !export_csv || !(cross_venue || name == "okx_perp_vs_expiry"),
                "--export-csv requires a linear strategy"
            );
            let report_dir = Some(output(reports_dir.as_deref())?);
            cfg.strategy = name.clone();
            if name.starts_with("cross_venue") {
                let params = cfg.params_mut(&name);
                if let Some(left) = &left {
                    params.insert("left".into(), serde_json::Value::String(left.clone()));
                }
                if let Some(right) = &right {
                    params.insert("right".into(), serde_json::Value::String(right.clone()));
                }
                if !coin.is_empty() {
                    params.insert("coin".into(), serde_json::Value::String(coin.clone()));
                }
            }
            let report = if let Some(directory) = venue_archive_dir.as_deref() {
                hl_okx_core::venues::cross_sim::run_cross_backtest_from_archive(
                    &cfg,
                    &name,
                    Some(&coin),
                    left.as_deref(),
                    right.as_deref(),
                    true,
                    report_dir.as_deref(),
                    Some(directory),
                )?
            } else if name == "okx_perp_vs_expiry" && archive.is_none() {
                run_expiry_backtest(&cfg, report_dir.as_deref(), true)?
            } else {
                run_backtest_with_csv(
                    &cfg,
                    Some(&name),
                    days,
                    report_dir.as_deref(),
                    true,
                    &coin,
                    archive.as_deref(),
                    export_csv,
                )?
            };
            let perf = &report["performance"];
            println!(
                "strategy {} trades {} pnl {} max_dd_pct {} entered {}",
                report["strategy"].as_str().unwrap_or(&name),
                perf["trades"],
                perf["pnl"],
                perf["max_drawdown_pct"],
                perf["entered"]
            );
            if let Some(text) = report.get("conclusion").and_then(|v| v.as_str()) {
                println!("{text}");
            }
            if let Some(wrote) = report.get("_wrote").and_then(|v| v.as_str()) {
                println!("wrote {wrote}");
            }
            0
        }
        Cmd::BacktestUniverse { days, reports_dir } => {
            ensure!(days > 0, "days must be positive");
            let report_dir = Some(output(reports_dir.as_deref())?);
            let cfg = load_config(None)?;
            run_universe(&cfg, days, true, report_dir.as_deref())?
        }
        Cmd::BacktestVenues { .. } => {
            let cfg = load_config(None)?;
            run_venue_shortlist(&cfg, true, report_dir.as_deref())?
        }
        Cmd::EdgeSearch { .. } => {
            let cfg = load_config(None)?;
            let doc = run_edge_search(&cfg, true, report_dir.as_deref())?;
            println!("{}", doc["verdict"].as_str().unwrap_or(""));
            if let Some(wrote) = doc.get("wrote") {
                println!("wrote {}", wrote["markdown"].as_str().unwrap_or(""));
                println!("wrote {}", wrote["json"].as_str().unwrap_or(""));
            }
            0
        }
        Cmd::StressAltBasis { .. } => {
            let cfg = load_config(None)?;
            let doc = stress::build_document(&cfg)?;
            let (md, js) = stress::write_reports(&cfg, &doc, report_dir.as_deref())?;
            println!("{}", doc["verdict"].as_str().unwrap_or(""));
            println!("wrote {}", md.display());
            println!("wrote {}", js.display());
            0
        }
        Cmd::StressAltIntrabar { fetch, .. } => {
            let cfg = load_config(None)?;
            let pack = if fetch {
                hl_okx_core::download::intrabar(
                    &cfg,
                    report_dir
                        .as_deref()
                        .context("missing intrabar report directory")?,
                )?
            } else {
                intrabar::load_pack(&cfg)?
            };
            let doc = intrabar::build_document(&cfg, &pack)?;
            intrabar::write_reports(&cfg, &doc, report_dir.as_deref())?;
            println!("spread_measured {}", doc["spread_measured"]);
            println!("{}", doc["stop"].as_str().unwrap_or(""));
            0
        }
        Cmd::Paper {
            duration_seconds,
            interval_seconds,
            strategy,
            run_dir,
            record_books,
        } => {
            if let Some(dir) = &run_dir {
                validate_report_dir(dir)?;
            }
            let mut cfg = load_config(None)?;
            cfg.strategy = resolve_strategy_name(&cfg, strategy.as_deref())?;
            hl_okx_core::paper::runtime::run(
                cfg,
                duration_seconds,
                interval_seconds,
                run_dir.as_deref(),
                record_books,
            )?;
            0
        }
        Cmd::Rtt { .. } => {
            if hl_okx_core::paper::runtime::rtt(&load_config(None)?, report_dir.as_deref())? {
                0
            } else {
                2
            }
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

fn cmd_list() -> i32 {
    for row in list_strategies() {
        let default = if row.default { " default" } else { "" };
        let directional = if row.directional { " directional" } else { "" };
        println!("{}{default}{directional}", row.name);
        if !row.summary.is_empty() {
            println!("  {}", row.summary);
        }
    }
    0
}

fn validate_report_dir(dir: &std::path::Path) -> Result<()> {
    let cfg = load_config(None)?;
    validate_report_dir_under(&cfg.repo_root, dir)
}

fn validate_report_dir_under(repo_root: &std::path::Path, dir: &std::path::Path) -> Result<()> {
    validate_report_dir_under_with_rust_output(repo_root, dir, false)
}

fn validate_report_dir_under_with_rust_output(
    repo_root: &std::path::Path,
    dir: &std::path::Path,
    allow_rust: bool,
) -> Result<()> {
    hl_okx_core::venues::paths::resolve_output_dir(repo_root, dir, allow_rust).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::validate_report_dir_under;
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn validate_report_dir_rejects_protected_and_parent_traversal() {
        let root = repo_root();
        assert!(validate_report_dir_under(&root, &root.join("backtest/data")).is_err());
        assert!(validate_report_dir_under(&root, &root.join("paper/reports/new_sub")).is_err());
        assert!(
            validate_report_dir_under(&root, &root.join("nonexistent_dir/../backtest/data"))
                .is_err()
        );
        assert!(
            validate_report_dir_under(&root, &root.join("nonexistent_dir/../research/sub"))
                .is_err()
        );
        assert!(
            validate_report_dir_under(&root, &std::env::temp_dir().join("hl-okx-test-out")).is_ok()
        );
    }
}
