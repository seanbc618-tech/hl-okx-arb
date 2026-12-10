//! Rust CLI for the HL x OKX paper and backtest program.
//!
//! Public market data only. This binary does not attach API keys, does not
//! send orders. Paper execution is simulated against public books. New reports go under
//! `paper/reports/rust/` so already-landed Python reports stay untouched.

mod commands;
mod paths;

use anyhow::Result;
use clap::{Parser, Subcommand};
use commands::{backtest, global, ops, paper, venues};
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
    GlobalScan(global::GlobalScanArgs),
    /// List registered global venue capabilities and optionally probe public RTT.
    GlobalVenues(global::GlobalVenuesArgs),
    /// Replay recorded global L2 observations as an offline shadow portfolio.
    GlobalShadow(global::GlobalShadowArgs),
    /// Evaluate historical settled global funding carry.
    GlobalCarry(global::GlobalCarryArgs),
    /// Rank historical settled funding across assets and venues.
    GlobalCarryMatrix(global::GlobalCarryMatrixArgs),
    /// Allocate a historical funding-carry portfolio offline.
    GlobalPortfolio(global::GlobalPortfolioArgs),
    /// Simulate historical hourly price basis and settled funding.
    GlobalBasisCarry(global::GlobalBasisCarryArgs),
    /// Compare historical price basis and settled funding across a matrix.
    GlobalBasisMatrix(global::GlobalBasisMatrixArgs),
    /// Allocate an hourly basis and settled funding portfolio offline.
    GlobalBasisPortfolio(global::GlobalBasisPortfolioArgs),
    /// Evaluate rolling out-of-sample basis portfolios offline.
    GlobalWalkForward(global::GlobalWalkForwardArgs),
    GlobalScorecard(global::GlobalScorecardArgs),
    GlobalRebalance(global::GlobalRebalanceArgs),
    GlobalPreflight(global::GlobalPreflightArgs),
    GlobalDoctor(global::GlobalDoctorArgs),
    GlobalPaper(global::GlobalPaperArgs),
    GlobalPaperReport(global::GlobalPaperReportArgs),
    GlobalDeskBrief(global::GlobalDeskBriefArgs),
    GlobalStress(global::GlobalStressArgs),
    GlobalAlerts(global::GlobalAlertsArgs),
    GlobalRegime(global::GlobalRegimeArgs),
    GlobalCorrelation(global::GlobalCorrelationArgs),
    GlobalCycle(global::GlobalCycleArgs),
    /// Monitor the persistence of public global L2 opportunities.
    GlobalWatch(global::GlobalWatchArgs),
    /// Aggregate recorded global watch sessions offline.
    GlobalWatchReport(global::GlobalWatchReportArgs),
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
    SnapshotsPack(paper::SnapshotsPackArgs),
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
    ReplayL2(paper::ReplayL2Args),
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
    DownloadVenue(venues::DownloadVenueArgs),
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
    BacktestCompare(backtest::BacktestCompareArgs),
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
    Scan(venues::ScanArgs),
    /// Hourly-close backtest against an existing cache. Does not rewrite the cache.
    Backtest(backtest::BacktestArgs),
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
    Paper(paper::PaperArgs),
    /// Measure public endpoint latency (five samples per endpoint).
    Rtt {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let code = match Cli::parse().cmd {
        Cmd::GlobalScan(args) => global::global_scan(args),
        Cmd::GlobalVenues(args) => global::global_venues(args),
        Cmd::GlobalShadow(args) => global::global_shadow(args),
        Cmd::GlobalCarry(args) => global::global_carry(args),
        Cmd::GlobalCarryMatrix(args) => global::global_carry_matrix(args),
        Cmd::GlobalPortfolio(args) => global::global_portfolio(args),
        Cmd::GlobalBasisCarry(args) => global::global_basis_carry(args),
        Cmd::GlobalBasisMatrix(args) => global::global_basis_matrix(args),
        Cmd::GlobalBasisPortfolio(args) => global::global_basis_portfolio(args),
        Cmd::GlobalWalkForward(args) => global::global_walk_forward(args),
        Cmd::GlobalScorecard(args) => global::global_scorecard(args),
        Cmd::GlobalRebalance(args) => global::global_rebalance(args),
        Cmd::GlobalPreflight(args) => global::global_preflight(args),
        Cmd::GlobalDoctor(args) => global::global_doctor(args),
        Cmd::GlobalPaper(args) => global::global_paper(args),
        Cmd::GlobalPaperReport(args) => global::global_paper_report(args),
        Cmd::GlobalDeskBrief(args) => global::global_desk_brief(args),
        Cmd::GlobalStress(args) => global::global_stress(args),
        Cmd::GlobalAlerts(args) => global::global_alerts(args),
        Cmd::GlobalRegime(args) => global::global_regime(args),
        Cmd::GlobalCorrelation(args) => global::global_correlation(args),
        Cmd::GlobalCycle(args) => global::global_cycle(args),
        Cmd::GlobalWatch(args) => global::global_watch(args),
        Cmd::GlobalWatchReport(args) => global::global_watch_report(args),
        Cmd::ListStrategies => Ok(ops::list()),
        Cmd::Doctor { reports_dir } => ops::doctor(reports_dir),
        Cmd::StressL2 { reports_dir } => paper::stress_l2(reports_dir),
        Cmd::ConfigCheck { config } => ops::config_check(config),
        Cmd::SnapshotsPack(args) => paper::snapshots_pack(args),
        Cmd::SnapshotsInspect {
            input,
            reports_dir,
            strict,
        } => paper::snapshots_inspect(input, reports_dir, strict),
        Cmd::ArchiveInspect {
            path,
            reports_dir,
            strict,
        } => venues::archive_inspect(path, reports_dir, strict),
        Cmd::WatchReport { input, reports_dir } => venues::watch_report(input, reports_dir),
        Cmd::PaperReport {
            run_dir,
            compare_dir,
            reports_dir,
        } => paper::paper_report(run_dir, compare_dir, reports_dir),
        Cmd::ReplayL2(args) => paper::replay_l2(args),
        Cmd::Download {
            coin,
            days,
            output_dir,
        } => venues::download(coin, days, output_dir),
        Cmd::DownloadVenue(args) => venues::download_venue(args),
        Cmd::DownloadFx {
            start_ms,
            end_ms,
            output_dir,
        } => venues::download_fx(start_ms, end_ms, output_dir),
        Cmd::ResearchSnapshot {
            detailed,
            reports_dir,
        } => venues::research_snapshot(detailed, reports_dir),
        Cmd::Accept => ops::accept(),
        Cmd::BacktestCompare(args) => backtest::backtest_compare(args),
        Cmd::BacktestBtc {
            days,
            strategy,
            reports_dir,
        } => backtest::backtest_btc(days, strategy, reports_dir),
        Cmd::Scan(args) => venues::scan(args),
        Cmd::Backtest(args) => backtest::backtest(args),
        Cmd::BacktestUniverse { days, reports_dir } => {
            backtest::backtest_universe(days, reports_dir)
        }
        Cmd::BacktestVenues { reports_dir } => backtest::backtest_venues(reports_dir),
        Cmd::EdgeSearch { reports_dir } => venues::edge_search(reports_dir),
        Cmd::StressAltBasis { reports_dir } => backtest::stress_alt_basis(reports_dir),
        Cmd::StressAltIntrabar { fetch, reports_dir } => {
            backtest::stress_alt_intrabar(fetch, reports_dir)
        }
        Cmd::Paper(args) => paper::paper(args),
        Cmd::Rtt { reports_dir } => venues::rtt(reports_dir),
    }?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}
