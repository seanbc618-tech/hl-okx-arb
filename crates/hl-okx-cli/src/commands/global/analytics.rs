use super::MinRegime;
use anyhow::Result;
use hl_okx_core::config::load_config;
use std::path::PathBuf;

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
