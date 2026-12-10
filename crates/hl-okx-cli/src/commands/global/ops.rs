use super::MinRegime;
use anyhow::Result;
use hl_okx_core::config::load_config;
use std::path::PathBuf;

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
