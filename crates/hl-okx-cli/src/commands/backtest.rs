use crate::paths::{default_reports_dir, output, validate_report_dir, validated_output};
use anyhow::{bail, ensure, Context, Result};
use hl_okx_core::{
    config::load_config,
    expiry::run_expiry_backtest,
    intrabar,
    sim::{run_backtest, run_backtest_with_csv},
    strategy::resolve_strategy_name,
    stress,
    universe_run::run_universe,
    venues::cross_sim::run_venue_shortlist,
};
use std::path::PathBuf;

#[derive(clap::Args)]
pub(crate) struct BacktestCompareArgs {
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
}

#[derive(clap::Args)]
pub(crate) struct BacktestArgs {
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
}

pub(crate) fn backtest_compare(args: BacktestCompareArgs) -> Result<i32> {
    let BacktestCompareArgs {
        archive,
        venue_archive_dir,
        coin,
        pair,
        strategy,
        days,
        export_csv,
        reports_dir,
    } = args;
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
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
    Ok(0)
}

pub(crate) fn backtest_btc(
    days: i64,
    strategy: Option<String>,
    reports_dir: Option<PathBuf>,
) -> Result<i32> {
    if let Some(dir) = reports_dir.as_deref() {
        validate_report_dir(dir)?;
    }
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
    Ok(0)
}

pub(crate) fn backtest(args: BacktestArgs) -> Result<i32> {
    let BacktestArgs {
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
    } = args;
    if let Some(dir) = reports_dir.as_deref() {
        validate_report_dir(dir)?;
    }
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
    Ok(0)
}

pub(crate) fn backtest_universe(days: i64, reports_dir: Option<PathBuf>) -> Result<i32> {
    if let Some(dir) = reports_dir.as_deref() {
        validate_report_dir(dir)?;
    }
    ensure!(days > 0, "days must be positive");
    let report_dir = Some(output(reports_dir.as_deref())?);
    let cfg = load_config(None)?;
    run_universe(&cfg, days, true, report_dir.as_deref())
}

pub(crate) fn backtest_venues(reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
    let cfg = load_config(None)?;
    run_venue_shortlist(&cfg, true, report_dir.as_deref())
}

pub(crate) fn stress_alt_basis(reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
    let cfg = load_config(None)?;
    let doc = stress::build_document(&cfg)?;
    let (md, js) = stress::write_reports(&cfg, &doc, report_dir.as_deref())?;
    println!("{}", doc["verdict"].as_str().unwrap_or(""));
    println!("wrote {}", md.display());
    println!("wrote {}", js.display());
    Ok(0)
}

pub(crate) fn stress_alt_intrabar(fetch: bool, reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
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
    Ok(0)
}
