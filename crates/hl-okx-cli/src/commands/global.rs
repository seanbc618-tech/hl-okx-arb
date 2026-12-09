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
    #[arg(long, allow_negative_numbers = true)]
    min_entry_basis_bps: Option<f64>,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
    #[arg(long, requires = "reports_dir")]
    export_csv: bool,
}

pub(crate) fn global_basis_carry(args: GlobalBasisCarryArgs) -> Result<i32> {
    use hl_okx_core::global::{
        basis_carry::{run_basis_carry, BasisCarryConfig, BasisCarrySource},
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
        &BasisCarryConfig {
            eval: CarryEvalConfig {
                notional_usd: args.notional_usd,
                extra_slip_bps: args.extra_slip_bps,
            },
            min_entry_basis_bps: args.min_entry_basis_bps,
        },
        args.reports_dir.as_deref(),
        args.export_csv,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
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
pub(crate) struct GlobalBasisMatrixArgs {
    #[arg(long,conflicts_with_all=["asset","long_venue","short_venue","days","hip3_dex"])]
    archive_file: Option<PathBuf>,
    #[arg(long, required_unless_present = "archive_file")]
    asset: Vec<String>,
    #[arg(long, required_unless_present = "archive_file")]
    long_venue: Vec<String>,
    #[arg(long, required_unless_present = "archive_file")]
    short_venue: Vec<String>,
    #[arg(long, default_value_t = 30, allow_negative_numbers = true)]
    days: i64,
    #[arg(long, default_value_t = 10_000.0, allow_negative_numbers = true)]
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

pub(crate) fn global_basis_matrix(args: GlobalBasisMatrixArgs) -> Result<i32> {
    use hl_okx_core::global::{
        basis_matrix::{run_basis_matrix, BasisMatrixRequest, BasisMatrixSource},
        carry::CarryEvalConfig,
    };
    let request = BasisMatrixRequest {
        assets: args.asset,
        long_venues: args.long_venue,
        short_venues: args.short_venue,
        days: args.days,
        hip3_dex: args.hip3_dex,
    };
    let source = args.archive_file.as_deref().map_or(
        BasisMatrixSource::Live(&request),
        BasisMatrixSource::Archive,
    );
    let report = run_basis_matrix(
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

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum MinRegime {
    Structural,
    Persistent,
    MeanReverting,
    Spiky,
}

impl From<MinRegime> for hl_okx_core::global::regime::RegimeClass {
    fn from(value: MinRegime) -> Self {
        match value {
            MinRegime::Structural => Self::Structural,
            MinRegime::Persistent => Self::Persistent,
            MinRegime::MeanReverting => Self::MeanReverting,
            MinRegime::Spiky => Self::Spiky,
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct GlobalBasisPortfolioArgs {
    #[arg(long, required = true)]
    archive_file: Vec<PathBuf>,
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
    #[arg(long, default_value_t = 2.0, allow_negative_numbers = true)]
    min_combined_apr_pct: f64,
    #[arg(long, default_value_t = 100.0, allow_negative_numbers = true)]
    max_combined_dd_bps: f64,
    #[arg(long, allow_negative_numbers = true)]
    min_persistence_pct: Option<f64>,
    #[arg(long, allow_negative_numbers = true)]
    max_pair_corr: Option<f64>,
    #[arg(long, allow_negative_numbers = true)]
    max_quote_mismatch_pct: Option<f64>,
    #[arg(long, value_enum)]
    min_regime: Option<MinRegime>,
    #[arg(long, value_parser=["greedy","inv-vol"], default_value="greedy")]
    weight_mode: String,
    #[arg(long, allow_negative_numbers = true)]
    max_per_pair_pct: Option<f64>,
    #[arg(long,default_value="apr",value_parser=["apr","calmar","funding-apr"])]
    rank_by: String,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
    #[arg(long, requires = "reports_dir")]
    export_csv: bool,
}

impl GlobalBasisPortfolioArgs {
    fn options(&self) -> hl_okx_core::global::basis_portfolio::BasisPortfolioConfig {
        use hl_okx_core::global::basis_portfolio::{BasisPortfolioConfig, RankBy, WeightMode};
        BasisPortfolioConfig {
            capital_usd: self.capital_usd,
            extra_slip_bps: self.extra_slip_bps,
            max_per_asset_pct: self.max_per_asset_pct,
            max_per_venue_pct: self.max_per_venue_pct,
            max_long_venue_pct: self.max_long_venue_pct,
            max_short_venue_pct: self.max_short_venue_pct,
            max_pairs: self.max_pairs,
            min_combined_apr_pct: self.min_combined_apr_pct,
            max_combined_dd_bps: self.max_combined_dd_bps,
            min_persistence_pct: self.min_persistence_pct,
            max_pair_corr: self.max_pair_corr,
            max_quote_mismatch_pct: self.max_quote_mismatch_pct,
            min_regime: self.min_regime.map(Into::into),
            weight_mode: if self.weight_mode == "inv-vol" {
                WeightMode::InvVol
            } else {
                WeightMode::Greedy
            },
            max_per_pair_pct: self.max_per_pair_pct,
            rank_by: match self.rank_by.as_str() {
                "calmar" => RankBy::Calmar,
                "funding-apr" => RankBy::FundingApr,
                _ => RankBy::Apr,
            },
            export_csv: self.export_csv,
        }
    }
}

pub(crate) fn global_basis_portfolio(args: GlobalBasisPortfolioArgs) -> Result<i32> {
    use hl_okx_core::global::basis_portfolio::run_basis_portfolio;
    let options = args.options();
    let report = run_basis_portfolio(
        &load_config(None)?,
        &args.archive_file,
        &options,
        args.reports_dir.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalWalkForwardArgs {
    #[arg(long, default_value_t = 7)]
    train_days: u32,
    #[arg(long, default_value_t = 7)]
    test_days: u32,
    #[arg(long, default_value_t = 7)]
    step_days: u32,
    #[arg(long)]
    carry_over: bool,
    #[arg(long, allow_negative_numbers = true)]
    min_entry_basis_bps: Option<f64>,
    #[command(flatten)]
    portfolio: GlobalBasisPortfolioArgs,
}

pub(crate) fn global_walk_forward(args: GlobalWalkForwardArgs) -> Result<i32> {
    use hl_okx_core::global::walk_forward::{run_walk_forward, WalkForwardConfig};
    let options = WalkForwardConfig {
        train_days: args.train_days,
        test_days: args.test_days,
        step_days: args.step_days,
        carry_over: args.carry_over,
        min_entry_basis_bps: args.min_entry_basis_bps,
        portfolio: args.portfolio.options(),
    };
    let report = run_walk_forward(
        &load_config(None)?,
        &args.portfolio.archive_file,
        &options,
        args.portfolio.reports_dir.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalScorecardArgs {
    #[arg(long, required = true)]
    archive_file: Vec<PathBuf>,
    #[arg(long, default_value_t = 7)]
    window_days: u32,
    #[arg(long, default_value_t = 4.0)]
    extra_slip_bps: f64,
    #[arg(long, default_value_t = 2.0, allow_negative_numbers = true)]
    min_apr_pct: f64,
    #[arg(long, default_value_t = 50.0)]
    max_dd_bps: f64,
    #[arg(long, default_value_t = 60.0)]
    min_persistence_pct: f64,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
    #[arg(long)]
    export_csv: bool,
}

pub(crate) fn global_scorecard(args: GlobalScorecardArgs) -> Result<i32> {
    use hl_okx_core::global::scorecard::{run_scorecard, ScorecardConfig};
    let config = ScorecardConfig {
        window_days: args.window_days,
        extra_slip_bps: args.extra_slip_bps,
        min_apr_pct: args.min_apr_pct,
        max_dd_bps: args.max_dd_bps,
        min_persistence_pct: args.min_persistence_pct,
        export_csv: args.export_csv,
    };
    let report = run_scorecard(
        &load_config(None)?,
        &args.archive_file,
        &config,
        args.reports_dir.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalRebalanceArgs {
    #[arg(long)]
    target_file: PathBuf,
    #[arg(long)]
    current_file: Option<PathBuf>,
    #[arg(long)]
    scan_file: Option<PathBuf>,
    #[arg(long, default_value_t = 500.)]
    min_trade_usd: f64,
    #[arg(long)]
    max_turnover_usd: Option<f64>,
    #[arg(long, default_value_t = 4.)]
    extra_slip_bps: f64,
    #[arg(long)]
    allow_market_hours_warning: bool,
    #[arg(long)]
    no_require_live_l2: bool,
    #[arg(long, allow_negative_numbers = true)]
    min_live_apr_pct: Option<f64>,
    #[arg(long)]
    max_live_breakeven_hours: Option<f64>,
    #[arg(long, allow_negative_numbers = true)]
    min_live_exec_spread_bps: Option<f64>,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
    #[arg(long)]
    export_csv: bool,
}

pub(crate) fn global_rebalance(args: GlobalRebalanceArgs) -> Result<i32> {
    use hl_okx_core::global::rebalance::{run_rebalance, RebalanceConfig};
    let cfg = RebalanceConfig {
        min_trade_usd: args.min_trade_usd,
        max_turnover_usd: args.max_turnover_usd,
        extra_slip_bps: args.extra_slip_bps,
        allow_market_hours_warning: args.allow_market_hours_warning,
        require_live_l2: !args.no_require_live_l2,
        min_live_apr_pct: args.min_live_apr_pct,
        max_live_breakeven_hours: args.max_live_breakeven_hours,
        min_live_exec_spread_bps: args.min_live_exec_spread_bps,
        export_csv: args.export_csv,
    };
    let report = run_rebalance(
        &load_config(None)?,
        &args.target_file,
        args.current_file.as_deref(),
        args.scan_file.as_deref(),
        &cfg,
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

#[derive(clap::Args)]
pub(crate) struct GlobalDoctorArgs {
    #[arg(long)]
    json: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_doctor(args: GlobalDoctorArgs) -> Result<i32> {
    let report = hl_okx_core::global::doctor::run_global_doctor();
    if let Some(destination) = args.reports_dir {
        report.write_reports(&load_config(None)?.repo_root, &destination)?;
    }
    println!(
        "{}",
        if args.json {
            report.json()?
        } else {
            report.markdown()?
        }
    );
    Ok(i32::from(!report.ok))
}

#[derive(clap::Args)]
pub(crate) struct GlobalDeskBriefArgs {
    #[arg(long)]
    scorecard: Option<PathBuf>,
    #[arg(long)]
    walk_forward: Option<PathBuf>,
    #[arg(long)]
    preflight: Option<PathBuf>,
    #[arg(long)]
    rebalance: Option<PathBuf>,
    #[arg(long)]
    stress: Option<PathBuf>,
    #[arg(long)]
    correlation: Option<PathBuf>,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_desk_brief(args: GlobalDeskBriefArgs) -> Result<i32> {
    use hl_okx_core::global::desk_brief::{run_desk_brief, DeskBriefInputs};
    let report = run_desk_brief(
        &DeskBriefInputs {
            scorecard: args.scorecard,
            walk_forward: args.walk_forward,
            preflight: args.preflight,
            rebalance: args.rebalance,
            stress: args.stress,
            correlation: args.correlation,
        },
        &load_config(None)?.repo_root,
        args.reports_dir.as_deref(),
    )?;
    println!(
        "{}",
        if args.json {
            report.json()?
        } else {
            report.markdown()?
        }
    );
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalStressArgs {
    #[arg(long)]
    portfolio: PathBuf,
    #[arg(long, default_value_t = 2., allow_negative_numbers = true)]
    leverage: f64,
    #[arg(long, default_value_t = 5., allow_negative_numbers = true)]
    max_loss_pct: f64,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_stress(args: GlobalStressArgs) -> Result<i32> {
    use hl_okx_core::global::stress::{run_stress, StressConfig};
    let report = run_stress(
        &args.portfolio,
        StressConfig {
            assumed_leverage: args.leverage,
            max_tolerable_loss_pct: args.max_loss_pct,
        },
        &load_config(None)?.repo_root,
        args.reports_dir.as_deref(),
    )?;
    println!(
        "{}",
        if args.json {
            report.json()?
        } else {
            report.markdown()?
        }
    );
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalCycleArgs {
    #[arg(long, required = true)]
    archive_file: Vec<PathBuf>,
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
    #[arg(long, default_value_t = 2.0, allow_negative_numbers = true)]
    min_combined_apr_pct: f64,
    #[arg(long, default_value_t = 100.0, allow_negative_numbers = true)]
    max_combined_dd_bps: f64,
    #[arg(long, allow_negative_numbers = true)]
    min_persistence_pct: Option<f64>,
    #[arg(long, allow_negative_numbers = true)]
    max_pair_corr: Option<f64>,
    #[arg(long, allow_negative_numbers = true)]
    max_quote_mismatch_pct: Option<f64>,
    #[arg(long, value_enum)]
    min_regime: Option<MinRegime>,
    #[arg(long, value_parser=["greedy","inv-vol"], default_value="greedy")]
    weight_mode: String,
    #[arg(long, allow_negative_numbers = true)]
    max_per_pair_pct: Option<f64>,
    #[arg(long,default_value="funding-apr",value_parser=["apr","calmar","funding-apr"])]
    rank_by: String,
    #[arg(long)]
    reports_dir: PathBuf,
    #[arg(long, default_value_t = 14)]
    train_days: u32,
    #[arg(long, default_value_t = 14)]
    test_days: u32,
    #[arg(long, default_value_t = 14)]
    step_days: u32,
    #[arg(long, conflicts_with = "no_carry_over")]
    carry_over: bool,
    #[arg(long)]
    no_carry_over: bool,
    #[arg(long, allow_negative_numbers = true)]
    min_entry_basis_bps: Option<f64>,
    #[arg(long)]
    skip_walk_forward: bool,
    #[arg(long, default_value_t = 2., allow_negative_numbers = true)]
    leverage: f64,
    #[arg(long, default_value_t = 5., allow_negative_numbers = true)]
    max_loss_pct: f64,
    #[arg(long)]
    current_file: Option<PathBuf>,
    #[arg(long, default_value_t = 500., allow_negative_numbers = true)]
    min_trade_usd: f64,
    #[arg(long, allow_negative_numbers = true)]
    min_live_apr_pct: Option<f64>,
    #[arg(long, allow_negative_numbers = true)]
    max_live_breakeven_hours: Option<f64>,
    #[arg(long, allow_negative_numbers = true)]
    min_live_exec_spread_bps: Option<f64>,
    #[arg(long, default_value = "xyz")]
    hip3_dex: String,
    #[arg(long, default_value_t = 50., allow_negative_numbers = true)]
    max_index_diverge_bps: f64,
    #[arg(long)]
    offline_preflight: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

impl GlobalCycleArgs {
    fn options(&self) -> hl_okx_core::global::basis_portfolio::BasisPortfolioConfig {
        use hl_okx_core::global::basis_portfolio::{BasisPortfolioConfig, RankBy, WeightMode};
        BasisPortfolioConfig {
            capital_usd: self.capital_usd,
            extra_slip_bps: self.extra_slip_bps,
            max_per_asset_pct: self.max_per_asset_pct,
            max_per_venue_pct: self.max_per_venue_pct,
            max_long_venue_pct: self.max_long_venue_pct,
            max_short_venue_pct: self.max_short_venue_pct,
            max_pairs: self.max_pairs,
            min_combined_apr_pct: self.min_combined_apr_pct,
            max_combined_dd_bps: self.max_combined_dd_bps,
            min_persistence_pct: self.min_persistence_pct,
            max_pair_corr: self.max_pair_corr,
            max_quote_mismatch_pct: self.max_quote_mismatch_pct,
            min_regime: self.min_regime.map(Into::into),
            weight_mode: if self.weight_mode == "inv-vol" {
                WeightMode::InvVol
            } else {
                WeightMode::Greedy
            },
            max_per_pair_pct: self.max_per_pair_pct,
            rank_by: match self.rank_by.as_str() {
                "calmar" => RankBy::Calmar,
                "funding-apr" => RankBy::FundingApr,
                _ => RankBy::Apr,
            },
            export_csv: false,
        }
    }
}

pub(crate) fn global_cycle(args: GlobalCycleArgs) -> Result<i32> {
    use hl_okx_core::global::{
        cycle::{run_global_cycle, GlobalCycleConfig},
        rebalance::RebalanceConfig,
        stress::StressConfig,
    };
    let portfolio = args.options();
    let cfg = GlobalCycleConfig {
        archive_files: args.archive_file,
        portfolio,
        train_days: args.train_days,
        test_days: args.test_days,
        step_days: args.step_days,
        carry_over: args.carry_over || !args.no_carry_over,
        min_entry_basis_bps: args.min_entry_basis_bps,
        skip_walk_forward: args.skip_walk_forward,
        stress: StressConfig {
            assumed_leverage: args.leverage,
            max_tolerable_loss_pct: args.max_loss_pct,
        },
        current_file: args.current_file,
        rebalance: RebalanceConfig {
            min_trade_usd: args.min_trade_usd,
            extra_slip_bps: args.extra_slip_bps,
            min_live_apr_pct: args.min_live_apr_pct,
            max_live_breakeven_hours: args.max_live_breakeven_hours,
            min_live_exec_spread_bps: args.min_live_exec_spread_bps,
            ..Default::default()
        },
        hip3_dex: args.hip3_dex,
        max_index_diverge_bps: args.max_index_diverge_bps,
        offline_preflight: args.offline_preflight,
    };
    let result = run_global_cycle(&load_config(None)?, &cfg, &args.reports_dir)?;
    eprintln!("{}", result.run_dir.join("global_cycle.json").display());
    println!(
        "{}",
        if args.json {
            serde_json::to_string_pretty(&result.manifest)?
        } else {
            result.brief_markdown
        }
    );
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalCorrelationArgs {
    #[arg(long, required = true)]
    archive_file: Vec<PathBuf>,
    #[arg(long)]
    portfolio: Option<PathBuf>,
    #[arg(long, default_value_t = 12)]
    top_pairs: usize,
    #[arg(long, default_value_t = 4., allow_negative_numbers = true)]
    extra_slip_bps: f64,
    #[arg(long, default_value_t = 0.75, allow_negative_numbers = true)]
    redundancy_threshold: f64,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_correlation(args: GlobalCorrelationArgs) -> Result<i32> {
    use hl_okx_core::global::correlation::{run_correlation, CorrelationConfig};
    let report = run_correlation(
        &load_config(None)?,
        &CorrelationConfig {
            archive_files: args.archive_file,
            portfolio_file: args.portfolio,
            top_pairs: args.top_pairs,
            extra_slip_bps: args.extra_slip_bps,
            redundancy_threshold: args.redundancy_threshold,
        },
        args.reports_dir.as_deref(),
    )?;
    println!(
        "{}",
        if args.json {
            report.json()?
        } else {
            report.markdown()?
        }
    );
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalAlertsArgs {
    #[arg(long)]
    cycle_dir: Option<PathBuf>,
    #[arg(long)]
    desk_brief: Option<PathBuf>,
    #[arg(long)]
    walk_forward: Option<PathBuf>,
    #[arg(long)]
    stress: Option<PathBuf>,
    #[arg(long)]
    correlation: Option<PathBuf>,
    #[arg(long)]
    preflight: Option<PathBuf>,
    #[arg(long)]
    rebalance: Option<PathBuf>,
    #[arg(long)]
    portfolio: Option<PathBuf>,
    #[arg(long, default_value_t = 0., allow_negative_numbers = true)]
    min_oos_apr_pct: f64,
    #[arg(long, default_value_t = 100., allow_negative_numbers = true)]
    max_oos_dd_bps: f64,
    #[arg(long, default_value_t = 2., allow_negative_numbers = true)]
    min_neff: f64,
    #[arg(long, default_value_t = 40., allow_negative_numbers = true)]
    max_custody_venue_pct: f64,
    #[arg(long, default_value_t = 80., allow_negative_numbers = true)]
    max_quote_mismatch_pct: f64,
    #[arg(long, default_value_t = 80., allow_negative_numbers = true)]
    min_preflight_ready_pct: f64,
    #[arg(long, default_value_t=true, action=clap::ArgAction::Set)]
    require_stress_within_limit: bool,
    #[arg(long)]
    fail_on_critical: bool,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_alerts(a: GlobalAlertsArgs) -> Result<i32> {
    use hl_okx_core::global::alerts::{run_alerts, AlertInputs, AlertThresholds, Severity};
    let r = run_alerts(
        &AlertInputs {
            cycle_dir: a.cycle_dir,
            desk_brief: a.desk_brief,
            walk_forward: a.walk_forward,
            stress: a.stress,
            correlation: a.correlation,
            preflight: a.preflight,
            rebalance: a.rebalance,
            portfolio: a.portfolio,
        },
        AlertThresholds {
            min_oos_apr_pct: a.min_oos_apr_pct,
            max_oos_dd_bps: a.max_oos_dd_bps,
            min_neff: a.min_neff,
            max_custody_venue_pct: a.max_custody_venue_pct,
            max_quote_mismatch_pct: a.max_quote_mismatch_pct,
            min_preflight_ready_pct: a.min_preflight_ready_pct,
            require_stress_within_limit: a.require_stress_within_limit,
        },
        &load_config(None)?.repo_root,
        a.reports_dir.as_deref(),
    )?;
    println!(
        "{}",
        if a.json {
            serde_json::to_string_pretty(&r)?
        } else {
            r.markdown()?
        }
    );
    Ok(i32::from(
        a.fail_on_critical && r.overall_status == Severity::Critical,
    ))
}

#[derive(clap::Args)]
pub(crate) struct GlobalRegimeArgs {
    #[arg(long, required = true)]
    archive_file: Vec<PathBuf>,
    #[arg(long, default_value_t = 4., allow_negative_numbers = true)]
    extra_slip_bps: f64,
    #[arg(long, default_value_t = 7)]
    min_days: usize,
    #[arg(long, default_value_t = 25)]
    top: usize,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn global_regime(args: GlobalRegimeArgs) -> Result<i32> {
    use hl_okx_core::global::regime::{run_regime, RegimeConfig};
    let r = run_regime(
        &load_config(None)?,
        &args.archive_file,
        RegimeConfig {
            min_days: args.min_days,
            extra_slip_bps: args.extra_slip_bps,
        },
        args.top,
        args.reports_dir.as_deref(),
    )?;
    println!(
        "{}",
        if args.json {
            serde_json::to_string_pretty(&r)?
        } else {
            r.markdown(args.top)?
        }
    );
    Ok(0)
}
