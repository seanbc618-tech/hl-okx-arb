//! Offline executive summary of exported global reports.

use super::{
    doctor::{run_global_doctor, GlobalDoctorReport},
    stress::GlobalStressReport,
};
use crate::{download::report_directory, venues::paths::resolve_output_dir};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct DeskBriefInputs {
    pub scorecard: Option<PathBuf>,
    pub walk_forward: Option<PathBuf>,
    pub preflight: Option<PathBuf>,
    pub rebalance: Option<PathBuf>,
    pub stress: Option<PathBuf>,
    pub correlation: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
struct Pair {
    canonical_asset: String,
    long_venue: String,
    short_venue: String,
}

impl Pair {
    fn label(&self) -> String {
        format!(
            "{} | {} → {}",
            cell(&self.canonical_asset),
            cell(&self.long_venue),
            cell(&self.short_venue)
        )
    }
}

#[derive(Deserialize, Serialize)]
struct ScoreRow {
    #[serde(flatten)]
    pair: Pair,
    total_score: f64,
    combined_net_apr_pct: f64,
    combined_max_dd_bps: f64,
    funding_persistence_pct: f64,
}

#[derive(Deserialize, Serialize)]
struct Scorecard {
    total_pairs: usize,
    tier_a_count: usize,
    tier_b_count: usize,
    tier_c_count: usize,
    rows: Vec<ScoreRow>,
}

#[derive(Deserialize, Serialize)]
struct WalkConfig {
    min_entry_basis_bps: Option<f64>,
}

#[derive(Deserialize, Serialize)]
struct WalkForward {
    config: WalkConfig,
    folds_evaluated: usize,
    positive_oos_folds: usize,
    fold_hit_rate_pct: f64,
    total_oos_combined_net_usd: f64,
    oos_annualized_apr_pct: f64,
    worst_fold_oos_dd_bps: f64,
    total_turnover_notional_usd: f64,
    entry_basis_skipped_pairs: Option<usize>,
}

#[derive(Deserialize, Serialize)]
struct Target {
    #[serde(flatten)]
    pair: Pair,
    requested_notional_usd: f64,
    ready: bool,
    l2_long_depth_usd: Option<f64>,
    l2_short_depth_usd: Option<f64>,
    l2_exec_spread_bps: Option<f64>,
    indicative_funding_apr_pct: Option<f64>,
    l2_fee_breakeven_hours: Option<f64>,
    issues: Vec<String>,
}

#[derive(Deserialize)]
struct VenueStatus {
    ok: bool,
}

#[derive(Deserialize, Serialize)]
struct Preflight {
    targets_requested: usize,
    targets_ready: usize,
    targets_blocked: usize,
    #[serde(skip_serializing)]
    venue_health: Vec<VenueStatus>,
    target_checks: Vec<Target>,
}

#[derive(Deserialize, Serialize)]
struct Instruction {
    #[serde(flatten)]
    pair: Pair,
    action: Action,
    planned_delta_usd: f64,
    estimated_cost_usd: f64,
    reasons: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Open,
    Increase,
    #[serde(alias = "decrease", alias = "trim")]
    Reduce,
    Close,
    Hold,
    Blocked,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Increase => "increase",
            Self::Reduce => "reduce",
            Self::Close => "close",
            Self::Hold => "hold",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct LiveThresholds {
    min_live_apr_pct: Option<f64>,
    max_live_breakeven_hours: Option<f64>,
    min_live_exec_spread_bps: Option<f64>,
}

#[derive(Deserialize, Serialize)]
struct Rebalance {
    config: LiveThresholds,
    total_turnover_usd: f64,
    total_estimated_cost_usd: f64,
    instructions: Vec<Instruction>,
}

#[derive(Deserialize, Serialize)]
struct Correlation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pairs: Option<Vec<serde_json::Value>>,
    hourly_increments: usize,
    effective_independent_bets: f64,
    herfindahl_n: f64,
    avg_pairwise_corr: f64,
    avg_same_asset_corr: Option<f64>,
    avg_cross_asset_corr: Option<f64>,
    redundant_pairs: Vec<super::correlation::PairCorrelation>,
}

#[derive(Serialize)]
pub struct DeskBrief {
    #[serde(skip_serializing_if = "Option::is_none")]
    correlation: Option<Correlation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stress: Option<GlobalStressReport>,
    orders_submitted: bool,
    doctor: GlobalDoctorReport,
    scorecard: Option<Scorecard>,
    walk_forward: Option<WalkForward>,
    preflight: Option<Preflight>,
    healthy_preflight_venues: Option<usize>,
    rebalance: Option<Rebalance>,
    action_counts: Option<BTreeMap<&'static str, usize>>,
    blocked_reason_counts: BTreeMap<String, usize>,
}

fn load<T: DeserializeOwned>(path: Option<&Path>) -> Result<Option<T>> {
    path.map(|path| {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
    })
    .transpose()
}

pub fn run_desk_brief(
    inputs: &DeskBriefInputs,
    repo_root: &Path,
    reports_dir: Option<&Path>,
) -> Result<DeskBrief> {
    ensure!(
        [
            &inputs.scorecard,
            &inputs.walk_forward,
            &inputs.preflight,
            &inputs.rebalance,
            &inputs.stress,
            &inputs.correlation
        ]
        .iter()
        .any(|p| p.is_some()),
        "provide at least one input report"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(repo_root, p, false))
        .transpose()?;
    let mut scorecard: Option<Scorecard> = load(inputs.scorecard.as_deref())?;
    if let Some(score) = &mut scorecard {
        score.rows.truncate(10);
    }
    let walk_forward = load(inputs.walk_forward.as_deref())?;
    let preflight: Option<Preflight> = load(inputs.preflight.as_deref())?;
    let rebalance: Option<Rebalance> = load(inputs.rebalance.as_deref())?;
    let healthy_preflight_venues = preflight
        .as_ref()
        .map(|r| r.venue_health.iter().filter(|v| v.ok).count());
    let mut blocked_reason_counts = BTreeMap::new();
    let action_counts = rebalance.as_ref().map(|r| {
        let mut counts = BTreeMap::from([
            ("open", 0),
            ("increase", 0),
            ("reduce", 0),
            ("close", 0),
            ("hold", 0),
            ("blocked", 0),
        ]);
        for row in &r.instructions {
            *counts.entry(row.action.label()).or_default() += 1;
            if row.action == Action::Blocked {
                for reason in &row.reasons {
                    *blocked_reason_counts.entry(reason.clone()).or_default() += 1;
                }
            }
        }
        counts
    });
    let report = DeskBrief {
        stress: load(inputs.stress.as_deref())?,
        correlation: load(inputs.correlation.as_deref())?,
        orders_submitted: false,
        doctor: run_global_doctor(),
        scorecard,
        walk_forward,
        preflight,
        healthy_preflight_venues,
        rebalance,
        action_counts,
        blocked_reason_counts,
    };
    if let Some(destination) = destination {
        let json = report.json()?;
        let md = report.markdown()?;
        let dir = report_directory(&destination)?;
        fs::write(dir.join("global_desk_brief.json"), json)?;
        fs::write(dir.join("global_desk_brief.md"), md)?;
    }
    Ok(report)
}

fn cell(value: &str) -> String {
    value.replace('|', "\\|").replace(['\r', '\n'], " ")
}

fn metric(value: Option<f64>) -> String {
    value.map_or_else(|| "—".into(), |v| format!("{v:.2}"))
}

impl DeskBrief {
    pub fn json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn markdown(&self) -> Result<String> {
        let d = &self.doctor.summary;
        let passed = self.doctor.checks.iter().filter(|c| c.ok).count();
        let mut out = format!("# Global desk brief\n\n## System health\n\nDoctor {passed}/{} checks passed. {} registered · {} carry · {} basis · {} spot · {} perp · {} oracle. Zero orders submitted.\n",
            self.doctor.checks.len(),d.registered_venues,d.carry_venues,d.basis_carry_venues,d.spot_venues,d.perp_venues,d.oracle_venues);
        if let Some(s) = &self.scorecard {
            writeln!(out, "\n## Scorecard\n\n{} pairs. Tier A {} · Tier B {} · Tier C {}.\n\n| Asset | Route | Score | Net APR % | Max DD bps | Weekly persistence % |\n|---|---|---:|---:|---:|---:|",
                     s.total_pairs,s.tier_a_count,s.tier_b_count,s.tier_c_count)?;
            for r in &s.rows {
                writeln!(
                    out,
                    "| {} | {:.2} | {:.2} | {:.2} | {:.2} |",
                    r.pair.label(),
                    r.total_score,
                    r.combined_net_apr_pct,
                    r.combined_max_dd_bps,
                    r.funding_persistence_pct
                )?;
            }
        }
        if let Some(w) = &self.walk_forward {
            writeln!(out,"\n## Walk-forward OOS\n\n{}/{} positive folds ({:.2}%). Net USD {:.2} · annualized APR {:.2}% · worst fold DD {:.2} bps · turnover USD {:.2}.",
                     w.positive_oos_folds,w.folds_evaluated,w.fold_hit_rate_pct,w.total_oos_combined_net_usd,w.oos_annualized_apr_pct,w.worst_fold_oos_dd_bps,w.total_turnover_notional_usd)?;
            if let Some(min) = w.config.min_entry_basis_bps {
                writeln!(out, "Entry threshold {min:.2} bps.")?;
            }
            if let Some(skipped) = w.entry_basis_skipped_pairs {
                writeln!(out, "Skipped entries {skipped}.")?;
            }
        }
        if let Some(p) = &self.preflight {
            writeln!(out,"\n## Live preflight\n\n{} requested · {} ready · {} blocked · {} healthy venues.\n\n| Asset | Route | Requested USD | Ready | Long depth USD | Short depth USD | Exec spread bps | Funding APR % | Breakeven h | Issues |\n|---|---|---:|---|---:|---:|---:|---:|---:|---|",
                     p.targets_requested,p.targets_ready,p.targets_blocked,self.healthy_preflight_venues.unwrap_or_default())?;
            for r in &p.target_checks {
                writeln!(
                    out,
                    "| {} | {:.2} | {} | {} | {} | {} | {} | {} | {} |",
                    r.pair.label(),
                    r.requested_notional_usd,
                    r.ready,
                    metric(r.l2_long_depth_usd),
                    metric(r.l2_short_depth_usd),
                    metric(r.l2_exec_spread_bps),
                    metric(r.indicative_funding_apr_pct),
                    metric(r.l2_fee_breakeven_hours),
                    cell(&r.issues.join(", "))
                )?;
            }
        }
        if let Some(r) = &self.rebalance {
            writeln!(out,"\n## Rebalance plan\n\nApproved turnover USD {:.2} · estimated cost USD {:.2}.\n\nLive gates — min APR {}% · max breakeven {} h · min exec spread {} bps.",
                     r.total_turnover_usd,r.total_estimated_cost_usd,metric(r.config.min_live_apr_pct),metric(r.config.max_live_breakeven_hours),metric(r.config.min_live_exec_spread_bps))?;
            if let Some(counts) = &self.action_counts {
                writeln!(
                    out,
                    "\nActions — {}.",
                    counts
                        .iter()
                        .map(|(action, n)| format!("{action} {n}"))
                        .collect::<Vec<_>>()
                        .join(" · ")
                )?;
            }
            if !self.blocked_reason_counts.is_empty() {
                writeln!(
                    out,
                    "\nBlocked reasons — {}.",
                    self.blocked_reason_counts
                        .iter()
                        .map(|(reason, n)| format!("{} {n}", cell(reason)))
                        .collect::<Vec<_>>()
                        .join(" · ")
                )?;
            }
            out.push_str("\n| Asset | Route | Action | Delta USD | Cost USD | Reasons |\n|---|---|---|---:|---:|---|\n");
            for i in &r.instructions {
                writeln!(
                    out,
                    "| {} | {} | {:.2} | {:.2} | {} |",
                    i.pair.label(),
                    i.action.label(),
                    i.planned_delta_usd,
                    i.estimated_cost_usd,
                    cell(&i.reasons.join(", "))
                )?;
            }
        }
        if let Some(c) = &self.correlation {
            let mean = |v: Option<f64>| v.map_or_else(|| "—".into(), |v| format!("{v:.4}"));
            writeln!(out,"\n## Correlation & Effective Bets\n\n- Hourly increments {}\n- N_eff {:.4} · Herfindahl N {:.4}\n- Mean pairwise {:.4} · same asset {} · cross asset {}\n- High-correlation pairs {}\n",c.hourly_increments,c.effective_independent_bets,c.herfindahl_n,c.avg_pairwise_corr,mean(c.avg_same_asset_corr),mean(c.avg_cross_asset_corr),c.redundant_pairs.len())?;
        }
        if let Some(stress) = &self.stress {
            stress.write_risk_section(&mut out)?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_projection_rejects_missing_required_fields() {
        assert!(serde_json::from_str::<Scorecard>(r#"{"total_pairs":0}"#).is_err());
        assert!(serde_json::from_str::<Preflight>(r#"{"targets_ready":0}"#).is_err());
        assert!(serde_json::from_str::<WalkForward>(r#"{"folds_evaluated":1}"#).is_err());
        assert!(serde_json::from_str::<Rebalance>(r#"{"instructions":[]}"#).is_err());
        assert_eq!(cell("x|y\nz"), r"x\|y z");
    }

    #[test]
    fn legacy_decrease_is_counted_as_reduce() -> Result<()> {
        let action: Action = serde_json::from_str(r#""decrease""#)?;
        assert_eq!(action.label(), "reduce");
        Ok(())
    }
}
