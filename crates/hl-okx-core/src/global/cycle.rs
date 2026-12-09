//! Unidirectional orchestration of the read-only desk workflow.
use super::{
    basis_portfolio::{
        allocate_basis_portfolio, load_basis_archives, BasisPortfolioConfig, RankBy,
    },
    correlation::{evaluate_correlation, CorrelationConfig},
    desk_brief::{run_desk_brief, DeskBriefInputs},
    doctor::run_global_doctor,
    preflight::{fetch_preflight, render_saved_preflight, validate_config, PreflightConfig},
    rebalance::{
        load_positions, parse_live_gates, plan_rebalance, positions, PositionSpec, RebalanceAction,
        RebalanceConfig,
    },
    scorecard::{score_basis_archives, ScorecardConfig},
    stress::{evaluate_stress, StressConfig},
    walk_forward::{run_walk_forward_eval, WalkForwardConfig},
};
use crate::{
    download::report_directory, universe::is_banned_from_cfg, venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub struct GlobalCycleConfig {
    pub archive_files: Vec<PathBuf>,
    pub portfolio: BasisPortfolioConfig,
    pub train_days: u32,
    pub test_days: u32,
    pub step_days: u32,
    pub carry_over: bool,
    pub min_entry_basis_bps: Option<f64>,
    pub skip_walk_forward: bool,
    pub stress: StressConfig,
    pub current_file: Option<PathBuf>,
    pub rebalance: RebalanceConfig,
    pub hip3_dex: String,
    pub max_index_diverge_bps: f64,
    pub offline_preflight: Option<PathBuf>,
}

impl Default for GlobalCycleConfig {
    fn default() -> Self {
        Self {
            archive_files: vec![],
            portfolio: BasisPortfolioConfig {
                rank_by: RankBy::FundingApr,
                ..Default::default()
            },
            train_days: 14,
            test_days: 14,
            step_days: 14,
            carry_over: true,
            min_entry_basis_bps: None,
            skip_walk_forward: false,
            stress: StressConfig::default(),
            current_file: None,
            rebalance: RebalanceConfig::default(),
            hip3_dex: "xyz".into(),
            max_index_diverge_bps: 50.,
            offline_preflight: None,
        }
    }
}

#[derive(Serialize)]
pub struct CycleManifest {
    pub alerts_status: super::alerts::Severity,
    pub alerts_counts: super::alerts::AlertCounts,
    pub orders_submitted: bool,
    pub doctor_ok: bool,
    pub tier_a_count: usize,
    pub oos_net_usd: Option<f64>,
    pub allocated_capital_usd: f64,
    pub stress_within_limit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_independent_bets: Option<f64>,
    pub preflight_ready: u64,
    pub rebalance_approved_turnover_usd: f64,
    pub rebalance_blocked_count: usize,
    /// Paths are relative to the directory containing this manifest.
    pub artifacts: BTreeMap<&'static str, Vec<String>>,
}

pub struct CycleOutput {
    pub run_dir: PathBuf,
    pub manifest: CycleManifest,
    pub brief_markdown: String,
}

fn write_stage(
    dir: &Path,
    files: &mut BTreeMap<&'static str, Vec<String>>,
    stage: &'static str,
    stem: &str,
    report: &impl Serialize,
    markdown: Option<String>,
) -> Result<PathBuf> {
    let json = format!("{stem}.json");
    let path = dir.join(&json);
    fs::write(&path, serde_json::to_vec_pretty(report)?)?;
    let mut paths = vec![json];
    if let Some(md) = markdown {
        let name = format!("{stem}.md");
        fs::write(dir.join(&name), md)?;
        paths.push(name);
    }
    files.insert(stage, paths);
    Ok(path)
}

pub fn run_global_cycle(
    config: &Config,
    cfg: &GlobalCycleConfig,
    reports_dir: &Path,
) -> Result<CycleOutput> {
    let destination = resolve_output_dir(&config.repo_root, reports_dir, false)?;
    ensure!(
        !cfg.archive_files.is_empty(),
        "at least one archive-file is required"
    );
    ensure!(
        !cfg.portfolio.export_csv && !cfg.rebalance.export_csv,
        "cycle exports JSON and Markdown"
    );
    let walk_cfg = WalkForwardConfig {
        portfolio: cfg.portfolio.clone(),
        train_days: cfg.train_days,
        test_days: cfg.test_days,
        step_days: cfg.step_days,
        carry_over: cfg.carry_over,
        min_entry_basis_bps: cfg.min_entry_basis_bps,
    };
    walk_cfg.validate()?;
    cfg.stress.validate()?;
    cfg.rebalance.validate()?;
    let preflight_cfg = PreflightConfig {
        hip3_dexs: vec![cfg.hip3_dex.clone()],
        max_index_diverge_bps: cfg.max_index_diverge_bps,
        ..Default::default()
    };
    validate_config(&preflight_cfg)?;

    let current = cfg
        .current_file
        .as_deref()
        .map(load_positions)
        .transpose()?
        .unwrap_or_default();
    positions(&current)?;
    ensure!(
        current
            .iter()
            .all(|p| !is_banned_from_cfg(&p.canonical_asset, config)),
        "blacklisted current position"
    );
    let offline = cfg
        .offline_preflight
        .as_deref()
        .map(|path| -> Result<_> {
            let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
            let report: Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("parse {}", path.display()))?;
            ensure!(
                report["orders_submitted"] == false,
                "offline preflight must report zero submitted orders"
            );
            run_desk_brief(
                &DeskBriefInputs {
                    preflight: Some(path.to_owned()),
                    ..Default::default()
                },
                &config.repo_root,
                None,
            )?;
            Ok((report, bytes))
        })
        .transpose()?;

    let archives = load_basis_archives(config, &cfg.archive_files)?;
    let scorecard = score_basis_archives(
        &archives,
        &ScorecardConfig {
            extra_slip_bps: cfg.portfolio.extra_slip_bps,
            ..Default::default()
        },
    )?;
    let walk = (!cfg.skip_walk_forward)
        .then(|| run_walk_forward_eval(&archives, &walk_cfg))
        .transpose()?;
    let portfolio = allocate_basis_portfolio(&archives, &cfg.portfolio)?;
    let stress = evaluate_stress(
        &serde_json::from_value(serde_json::to_value(&portfolio)?)?,
        cfg.stress,
    )?;
    let targets: Vec<_> = portfolio
        .allocations
        .iter()
        .map(|a| PositionSpec {
            canonical_asset: a.canonical_asset.clone(),
            long_venue: a.long_venue.clone(),
            short_venue: a.short_venue.clone(),
            notional_usd: a.notional_usd,
        })
        .collect();

    let correlation = (!targets.is_empty())
        .then(|| {
            evaluate_correlation(
                &archives,
                Some(&targets),
                &CorrelationConfig {
                    extra_slip_bps: cfg.portfolio.extra_slip_bps,
                    ..Default::default()
                },
            )
        })
        .transpose()?;

    let (preflight, preflight_md, offline_bytes) = if let Some((report, bytes)) = offline {
        (report.clone(), render_saved_preflight(report)?, Some(bytes))
    } else {
        let report = fetch_preflight(config, &targets, &preflight_cfg)?;
        (serde_json::to_value(&report)?, report.markdown()?, None)
    };
    let ready = preflight["targets_ready"]
        .as_u64()
        .context("invalid preflight ready count")?;
    let gates = parse_live_gates(preflight.clone())?;
    let rebalance = plan_rebalance(&current, &targets, Some(&gates), &cfg.rebalance)?;

    let dir = report_directory(&destination)?;
    let mut files = BTreeMap::new();
    let score = write_stage(
        &dir,
        &mut files,
        "scorecard",
        "global_scorecard",
        &scorecard,
        Some(scorecard.markdown()?),
    )?;
    let walk_file = walk
        .as_ref()
        .map(|r| {
            write_stage(
                &dir,
                &mut files,
                "walk_forward",
                "global_walk_forward",
                r,
                Some(r.markdown()?),
            )
        })
        .transpose()?;
    write_stage(
        &dir,
        &mut files,
        "portfolio",
        "global_basis_portfolio",
        &portfolio,
        Some(portfolio.markdown()?),
    )?;
    let stress_file = write_stage(
        &dir,
        &mut files,
        "stress",
        "global_stress",
        &stress,
        Some(stress.markdown()?),
    )?;
    let pre = if let Some(bytes) = offline_bytes {
        let name = "global_preflight.json";
        let path = dir.join(name);
        fs::write(&path, bytes)?;
        let md = "global_preflight.md";
        fs::write(dir.join(md), &preflight_md)?;
        files.insert("preflight", vec![name.into(), md.into()]);
        path
    } else {
        write_stage(
            &dir,
            &mut files,
            "preflight",
            "global_preflight",
            &preflight,
            Some(preflight_md),
        )?
    };
    let reb = write_stage(
        &dir,
        &mut files,
        "rebalance",
        "global_rebalance",
        &rebalance,
        Some(rebalance.markdown()?),
    )?;
    let correlation_file = correlation
        .as_ref()
        .map(|r| {
            write_stage(
                &dir,
                &mut files,
                "correlation",
                "global_correlation",
                r,
                Some(r.markdown()?),
            )
        })
        .transpose()?;
    let brief = run_desk_brief(
        &DeskBriefInputs {
            scorecard: Some(score),
            walk_forward: walk_file,
            preflight: Some(pre),
            rebalance: Some(reb),
            stress: Some(stress_file),
            correlation: correlation_file,
        },
        &config.repo_root,
        None,
    )?;
    let brief_markdown = brief.markdown()?;
    write_stage(
        &dir,
        &mut files,
        "desk_brief",
        "global_desk_brief",
        &brief,
        Some(brief_markdown.clone()),
    )?;
    let alerts = super::alerts::run_alerts(
        &super::alerts::AlertInputs {
            cycle_dir: Some(dir.clone()),
            ..Default::default()
        },
        super::alerts::AlertThresholds::default(),
        &config.repo_root,
        None,
    )?;
    write_stage(
        &dir,
        &mut files,
        "alerts",
        "global_alerts",
        &alerts,
        Some(alerts.markdown()?),
    )?;
    let manifest = CycleManifest {
        alerts_status: alerts.overall_status,
        alerts_counts: alerts.counts,
        orders_submitted: false,
        doctor_ok: run_global_doctor().ok,
        tier_a_count: scorecard.tier_a_count,
        oos_net_usd: walk.map(|r| r.total_oos_combined_net_usd),
        allocated_capital_usd: portfolio.allocated_capital_usd,
        stress_within_limit: stress.market_shocks_within_limit,
        effective_independent_bets: correlation.map(|r| r.effective_independent_bets),
        preflight_ready: ready,
        rebalance_approved_turnover_usd: rebalance.total_turnover_usd,
        rebalance_blocked_count: rebalance
            .instructions
            .iter()
            .filter(|r| r.action == RebalanceAction::Blocked)
            .count(),
        artifacts: files,
    };
    fs::write(
        dir.join("global_cycle.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(CycleOutput {
        run_dir: dir,
        manifest,
        brief_markdown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn institutional_defaults() {
        let cfg = GlobalCycleConfig::default();
        assert!(matches!(cfg.portfolio.rank_by, RankBy::FundingApr));
        assert_eq!((cfg.train_days, cfg.test_days, cfg.step_days), (14, 14, 14));
        assert!(cfg.carry_over && !cfg.skip_walk_forward);
    }
}
