use anyhow::{Context, Result};
use hl_okx_core::config::load_config;
use std::path::PathBuf;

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
