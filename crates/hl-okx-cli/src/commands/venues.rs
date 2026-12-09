use crate::paths::{
    default_reports_dir, validate_report_dir, validate_report_dir_under_with_rust_output,
    validated_output,
};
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
    venues::{edge_report::run_edge_search, scan::run_scan},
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
pub(crate) struct DownloadVenueArgs {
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
}

#[derive(clap::Args)]
pub(crate) struct ScanArgs {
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

pub(crate) fn archive_inspect(
    path: PathBuf,
    reports_dir: Option<PathBuf>,
    strict: bool,
) -> Result<i32> {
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
    Ok(0)
}

pub(crate) fn watch_report(input: Vec<PathBuf>, reports_dir: Option<PathBuf>) -> Result<i32> {
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
    let destination = reports_dir.as_deref().unwrap_or(&default);
    validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
    let doc = hl_okx_core::venues::watch::summarize_watch_logs(&cfg, &input, destination)?;
    println!("{}", serde_json::to_string_pretty(&doc)?);
    Ok(0)
}

pub(crate) fn download(coin: String, days: i64, output_dir: PathBuf) -> Result<i32> {
    validate_report_dir(&output_dir)?;
    let file = hl_okx_core::download::linear(&load_config(None)?, &coin, days, &output_dir)?;
    println!("{}", file.display());
    Ok(0)
}

pub(crate) fn download_venue(args: DownloadVenueArgs) -> Result<i32> {
    let DownloadVenueArgs {
        venue,
        coin,
        start_ms,
        end_ms,
        output_dir,
    } = args;
    validate_report_dir(&output_dir)?;
    let cfg = load_config(None)?;
    let path =
        hl_okx_core::download::venue_history(&cfg, &venue, &coin, start_ms, end_ms, &output_dir)?;
    println!("{}", path.display());
    Ok(0)
}

pub(crate) fn download_fx(start_ms: i64, end_ms: i64, output_dir: PathBuf) -> Result<i32> {
    validate_report_dir(&output_dir)?;
    println!(
        "{}",
        hl_okx_core::download::fx_history(start_ms, end_ms, &output_dir)?.display()
    );
    Ok(0)
}

pub(crate) fn research_snapshot(detailed: bool, reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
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
    Ok(0)
}

fn scan_watch(
    duration_seconds: u64,
    interval_seconds: f64,
    reports_dir: Option<PathBuf>,
) -> Result<i32> {
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
    let destination = reports_dir.as_deref().unwrap_or(&default);
    validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
    let doc = hl_okx_core::venues::watch::run_scan_watch(
        &cfg,
        duration_seconds,
        interval_seconds,
        destination,
    )?;
    println!("{}", serde_json::to_string_pretty(&doc)?);
    Ok(0)
}

pub(crate) fn scan(args: ScanArgs) -> Result<i32> {
    let ScanArgs {
        watch,
        duration_seconds,
        interval_seconds,
        reports_dir,
    } = args;
    if watch {
        return scan_watch(duration_seconds, interval_seconds, reports_dir);
    }
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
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
    Ok(0)
}

pub(crate) fn edge_search(reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
    let cfg = load_config(None)?;
    let doc = run_edge_search(&cfg, true, report_dir.as_deref())?;
    println!("{}", doc["verdict"].as_str().unwrap_or(""));
    if let Some(wrote) = doc.get("wrote") {
        println!("wrote {}", wrote["markdown"].as_str().unwrap_or(""));
        println!("wrote {}", wrote["json"].as_str().unwrap_or(""));
    }
    Ok(0)
}

pub(crate) fn rtt(reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
    if hl_okx_core::paper::runtime::rtt(&load_config(None)?, report_dir.as_deref())? {
        Ok(0)
    } else {
        Ok(2)
    }
}

#[derive(clap::Args)]
pub(crate) struct GlobalCarryArgs {
    /// Replay a saved funding archive without network access.
    #[arg(long, conflicts_with_all = ["asset", "long_venue", "short_venue", "hip3_dex", "long_symbol", "short_symbol", "days"])]
    archive: Option<PathBuf>,
    #[arg(long, required_unless_present = "archive")]
    asset: Option<String>,
    #[arg(long, required_unless_present = "archive")]
    long_venue: Option<String>,
    #[arg(long, required_unless_present = "archive")]
    short_venue: Option<String>,
    #[arg(long, default_value = "xyz")]
    hip3_dex: String,
    #[arg(long)]
    long_symbol: Option<String>,
    #[arg(long)]
    short_symbol: Option<String>,
    #[arg(long, default_value_t = 14)]
    days: u32,
    #[arg(long, default_value_t = 10_000.0, allow_negative_numbers = true)]
    notional_usd: f64,
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    extra_slip_bps: f64,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
    /// Save the replayable archive in the report directory (included with every report).
    #[arg(long, requires = "reports_dir")]
    save_archive: bool,
}

pub(crate) fn global_carry(args: GlobalCarryArgs) -> Result<i32> {
    use hl_okx_core::global::carry::{run_carry, CarryEvalConfig, CarryRequest, CarrySource};
    let cfg = load_config(None)?;
    let live;
    let source = if let Some(path) = args.archive.as_deref() {
        CarrySource::Archive(path)
    } else {
        live = CarryRequest {
            asset: args.asset.context("missing --asset")?,
            long_venue: args.long_venue.context("missing --long-venue")?,
            short_venue: args.short_venue.context("missing --short-venue")?,
            hip3_dex: args.hip3_dex,
            long_symbol: args.long_symbol,
            short_symbol: args.short_symbol,
            days: args.days,
        };
        CarrySource::Live(&live)
    };
    let report = run_carry(
        &cfg,
        source,
        &CarryEvalConfig {
            notional_usd: args.notional_usd,
            extra_slip_bps: args.extra_slip_bps,
        },
        args.reports_dir.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalCarryMatrixArgs {
    /// Replay an archived matrix offline.
    #[arg(long, conflicts_with_all = ["asset", "long_venue", "short_venue", "hip3_dex", "days"])]
    archive_file: Option<PathBuf>,
    #[arg(long, required_unless_present = "archive_file")]
    asset: Vec<String>,
    #[arg(long, required_unless_present = "archive_file")]
    long_venue: Vec<String>,
    #[arg(long, required_unless_present = "archive_file")]
    short_venue: Vec<String>,
    #[arg(long, default_value = "xyz")]
    hip3_dex: String,
    #[arg(long, default_value_t = 30)]
    days: u32,
    #[arg(long, default_value_t = 10_000.0, allow_negative_numbers = true)]
    notional_usd: f64,
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    extra_slip_bps: f64,
    #[arg(long, requires = "reports_dir")]
    export_csv: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_carry_matrix(args: GlobalCarryMatrixArgs) -> Result<i32> {
    use hl_okx_core::global::{
        carry::CarryEvalConfig,
        carry_matrix::{run_carry_matrix, CarryMatrixConfig},
    };
    let cfg = load_config(None)?;
    let options = CarryMatrixConfig {
        assets: args.asset,
        long_venues: args.long_venue,
        short_venues: args.short_venue,
        hip3_dex: args.hip3_dex,
        days: args.days,
        export_csv: args.export_csv,
        eval: CarryEvalConfig {
            notional_usd: args.notional_usd,
            extra_slip_bps: args.extra_slip_bps,
        },
    };
    let report = run_carry_matrix(
        &cfg,
        &options,
        args.archive_file.as_deref(),
        args.reports_dir.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalPortfolioArgs {
    #[arg(long)]
    archive_file: PathBuf,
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
    max_pairs: usize,
    #[arg(long, default_value_t = 3.0, allow_negative_numbers = true)]
    min_net_apr_pct: f64,
    #[arg(long, default_value_t = 25.0, allow_negative_numbers = true)]
    max_carry_dd_bps: f64,
    #[arg(long, requires = "reports_dir")]
    export_csv: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_portfolio(args: GlobalPortfolioArgs) -> Result<i32> {
    use hl_okx_core::global::portfolio::{run_portfolio, PortfolioConfig};
    let options = PortfolioConfig {
        capital_usd: args.capital_usd,
        extra_slip_bps: args.extra_slip_bps,
        max_per_asset_pct: args.max_per_asset_pct,
        max_per_venue_pct: args.max_per_venue_pct,
        max_long_venue_pct: args.max_long_venue_pct,
        max_short_venue_pct: args.max_short_venue_pct,
        max_pairs: args.max_pairs,
        min_net_apr_pct: args.min_net_apr_pct,
        max_carry_dd_bps: args.max_carry_dd_bps,
        export_csv: args.export_csv,
    };
    let report = run_portfolio(
        &load_config(None)?,
        &options,
        &args.archive_file,
        args.reports_dir.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalBasisCarryArgs {
    #[arg(long, conflicts_with_all = ["asset","long_venue","short_venue","days","hip3_dex"])]
    archive_file: Option<PathBuf>,
    #[arg(long, required_unless_present = "archive_file")]
    asset: Option<String>,
    #[arg(long, required_unless_present = "archive_file")]
    long_venue: Option<String>,
    #[arg(long, required_unless_present = "archive_file")]
    short_venue: Option<String>,
    #[arg(long, default_value_t = 30)]
    days: u32,
    #[arg(long, default_value_t = 10000.0, allow_negative_numbers = true)]
    notional_usd: f64,
    #[arg(long, default_value_t = 4.0, allow_negative_numbers = true)]
    extra_slip_bps: f64,
    #[arg(long, default_value = "xyz")]
    hip3_dex: String,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
    #[arg(long, requires = "reports_dir")]
    export_csv: bool,
}

pub(crate) fn global_basis_carry(args: GlobalBasisCarryArgs) -> Result<i32> {
    use hl_okx_core::global::{
        basis_carry::{run_basis_carry, BasisCarrySource},
        carry::{CarryEvalConfig, CarryRequest},
    };
    let live;
    let source = if let Some(path) = args.archive_file.as_deref() {
        BasisCarrySource::Archive(path)
    } else {
        live = CarryRequest {
            asset: args.asset.context("missing --asset")?,
            long_venue: args.long_venue.context("missing --long-venue")?,
            short_venue: args.short_venue.context("missing --short-venue")?,
            days: args.days,
            hip3_dex: args.hip3_dex,
            long_symbol: None,
            short_symbol: None,
        };
        BasisCarrySource::Live(&live)
    };
    let report = run_basis_carry(
        &load_config(None)?,
        source,
        &CarryEvalConfig {
            notional_usd: args.notional_usd,
            extra_slip_bps: args.extra_slip_bps,
        },
        args.reports_dir.as_deref(),
        args.export_csv,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}
