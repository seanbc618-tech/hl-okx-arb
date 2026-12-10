use crate::paths::default_reports_dir;
use anyhow::{bail, Context, Result};
use hl_okx_core::{
    config::load_config,
    global::{
        risk::DEFAULT_MAX_INDEX_DIVERGE_BPS,
        scan::{run_global_scan, GlobalScanConfig},
        venues::VENUES,
        watch::{run_global_watch, summarize_global_watch_logs},
        AssetClass, GlobalVenueId,
    },
};
use std::path::PathBuf;

#[derive(clap::Args)]
pub(crate) struct GlobalScanArgs {
    /// Select a registered global venue (default all).
    #[arg(long)]
    venue: Vec<String>,
    /// Select one or more HIP-3 builders (repeatable).
    #[arg(long, default_value = "xyz")]
    hip3_dex: Vec<String>,
    #[arg(long, value_parser = ["crypto", "equity", "pre_ipo", "etf", "commodity", "fx"])]
    asset_class: Vec<String>,
    #[arg(long)]
    asset: Vec<String>,
    #[arg(long, default_value_t = 1000.0, allow_negative_numbers = true)]
    notional_usd: f64,
    #[arg(long, default_value_t = 10)]
    verify_top: usize,
    /// Exclude comparability hazards and RWA market-hours warnings.
    #[arg(long)]
    clean_only: bool,
    /// Maximum raw reference-index divergence in bps before flagging a hazard.
    #[arg(long, default_value_t = DEFAULT_MAX_INDEX_DIVERGE_BPS, allow_negative_numbers = true)]
    max_index_diverge_bps: f64,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

#[derive(clap::Args)]
pub(crate) struct GlobalWatchArgs {
    #[arg(long, default_value_t = 300)]
    duration_seconds: u64,
    #[arg(long, default_value_t = 15.0, allow_negative_numbers = true)]
    interval_seconds: f64,
    #[command(flatten)]
    scan: GlobalScanArgs,
}

#[derive(clap::Args)]
pub(crate) struct GlobalWatchReportArgs {
    #[arg(long, required = true)]
    input: Vec<PathBuf>,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_scan(args: GlobalScanArgs) -> Result<i32> {
    let (options, reports_dir) = global_scan_options(args)?;
    let report = run_global_scan(&load_config(None)?, &options, reports_dir.as_deref())?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

pub(crate) fn global_watch(args: GlobalWatchArgs) -> Result<i32> {
    let (options, reports_dir) = global_scan_options(args.scan)?;
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
    let report = run_global_watch(
        &cfg,
        &options,
        args.duration_seconds,
        args.interval_seconds,
        reports_dir.as_deref().unwrap_or(&default),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

pub(crate) fn global_watch_report(args: GlobalWatchReportArgs) -> Result<i32> {
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
    let report = summarize_global_watch_logs(
        &cfg,
        &args.input,
        args.reports_dir.as_deref().unwrap_or(&default),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

fn global_scan_options(args: GlobalScanArgs) -> Result<(GlobalScanConfig, Option<PathBuf>)> {
    let GlobalScanArgs {
        venue,
        hip3_dex,
        asset_class,
        asset,
        notional_usd,
        verify_top,
        clean_only,
        max_index_diverge_bps,
        reports_dir,
    } = args;
    let venues = if venue.is_empty() {
        VENUES.to_vec()
    } else {
        venue
            .iter()
            .map(|name| parse_global_venue(name))
            .collect::<Result<Vec<_>>>()?
    };
    let asset_classes = asset_class
        .iter()
        .map(|class| parse_asset_class(class))
        .collect::<Result<Vec<_>>>()?;
    let options = GlobalScanConfig {
        venues,
        hip3_dexs: hip3_dex,
        asset_classes,
        assets: asset,
        notional_usd,
        verify_top,
        clean_only,
        max_index_diverge_bps,
        ..GlobalScanConfig::default()
    };
    Ok((options, reports_dir))
}

fn parse_global_venue(name: &str) -> Result<GlobalVenueId> {
    VENUES
        .into_iter()
        .find(|id| id.as_str() == name)
        .with_context(|| format!("unknown --venue {name:?}"))
}

fn parse_asset_class(class: &str) -> Result<AssetClass> {
    match class {
        "crypto" => Ok(AssetClass::Crypto),
        "equity" => Ok(AssetClass::Equity),
        "pre_ipo" => Ok(AssetClass::PreIpo),
        "etf" => Ok(AssetClass::Etf),
        "commodity" => Ok(AssetClass::Commodity),
        "fx" => Ok(AssetClass::Fx),
        _ => bail!("unknown --asset-class {class:?}"),
    }
}

#[derive(clap::Args)]
pub(crate) struct GlobalVenuesArgs {
    #[arg(long)]
    venue: Vec<String>,
    #[arg(long, default_value = "xyz")]
    hip3_dex: Vec<String>,
    #[arg(long)]
    probe_rtt: bool,
    #[arg(long, default_value_t = 3)]
    samples: usize,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_venues(args: GlobalVenuesArgs) -> Result<i32> {
    use hl_okx_core::global::catalog::{run_venue_catalog, VenueCatalogConfig};
    let options = VenueCatalogConfig {
        venues: args
            .venue
            .iter()
            .map(|name| parse_global_venue(name))
            .collect::<Result<_>>()?,
        hip3_dexs: args.hip3_dex,
        probe_rtt: args.probe_rtt,
        samples: args.samples,
    };
    let report = run_venue_catalog(&load_config(None)?, &options, args.reports_dir.as_deref())?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalShadowArgs {
    #[arg(long, required = true)]
    input: Vec<PathBuf>,
    #[arg(long, default_value_t = 100_000.0, allow_negative_numbers = true)]
    capital_usd: f64,
    #[arg(long, default_value_t = 4.0, allow_negative_numbers = true)]
    extra_slip_bps: f64,
    #[arg(long, default_value_t = 25.0, allow_negative_numbers = true)]
    max_per_asset_pct: f64,
    #[arg(long, default_value_t = 40.0, allow_negative_numbers = true)]
    max_per_venue_pct: f64,
    #[arg(long, allow_negative_numbers = true)]
    max_long_venue_pct: Option<f64>,
    #[arg(long, allow_negative_numbers = true)]
    max_short_venue_pct: Option<f64>,
    #[arg(long, default_value_t = 8)]
    max_positions: usize,
    #[arg(long, default_value_t = 5.0, allow_negative_numbers = true)]
    min_entry_apr_pct: f64,
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    exit_apr_pct: f64,
    #[arg(long, default_value_t = 168.0, allow_negative_numbers = true)]
    max_breakeven_hours: f64,
    #[arg(long, default_value_t = 2.0, allow_negative_numbers = true)]
    max_drawdown_pct: f64,
    #[arg(long)]
    allow_market_hours_warning: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
    #[arg(long, requires = "reports_dir")]
    export_csv: bool,
}

pub(crate) fn global_shadow(args: GlobalShadowArgs) -> Result<i32> {
    use hl_okx_core::global::shadow::{run_global_shadow, ShadowConfig};
    let options = ShadowConfig {
        capital_usd: args.capital_usd,
        extra_slip_bps: args.extra_slip_bps,
        max_per_asset_pct: args.max_per_asset_pct,
        max_per_venue_pct: args.max_per_venue_pct,
        max_long_venue_pct: args.max_long_venue_pct,
        max_short_venue_pct: args.max_short_venue_pct,
        max_positions: args.max_positions,
        min_entry_apr_pct: args.min_entry_apr_pct,
        exit_apr_pct: args.exit_apr_pct,
        max_breakeven_hours: args.max_breakeven_hours,
        max_drawdown_pct: args.max_drawdown_pct,
        allow_market_hours_warning: args.allow_market_hours_warning,
        export_csv: args.export_csv,
    };
    let report = run_global_shadow(
        &load_config(None)?,
        &args.input,
        &options,
        args.reports_dir.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalPreflightArgs {
    #[arg(long)]
    target_file: PathBuf,
    #[arg(long = "hip3-dex", default_value = "xyz")]
    hip3_dexs: Vec<String>,
    #[arg(long, default_value_t = hl_okx_core::global::risk::DEFAULT_MAX_INDEX_DIVERGE_BPS)]
    max_index_diverge_bps: f64,
    #[arg(long)]
    notional_override_usd: Option<f64>,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_preflight(args: GlobalPreflightArgs) -> Result<i32> {
    use hl_okx_core::global::preflight::{run_global_preflight, PreflightConfig};
    let cfg = PreflightConfig {
        hip3_dexs: args.hip3_dexs,
        max_index_diverge_bps: args.max_index_diverge_bps,
        notional_override_usd: args.notional_override_usd,
        ..PreflightConfig::default()
    };
    let report = run_global_preflight(
        &load_config(None)?,
        &args.target_file,
        &cfg,
        args.reports_dir.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}
