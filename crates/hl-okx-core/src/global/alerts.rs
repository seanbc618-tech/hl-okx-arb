//! Deterministic institutional checks over report metrics.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub struct AlertThresholds {
    pub min_oos_apr_pct: f64,
    pub max_oos_dd_bps: f64,
    pub min_neff: f64,
    pub max_custody_venue_pct: f64,
    pub max_quote_mismatch_pct: f64,
    pub min_preflight_ready_pct: f64,
    pub require_stress_within_limit: bool,
}

impl Default for AlertThresholds {
    fn default() -> Self {
        Self {
            min_oos_apr_pct: 0.,
            max_oos_dd_bps: 100.,
            min_neff: 2.,
            max_custody_venue_pct: 40.,
            max_quote_mismatch_pct: 80.,
            min_preflight_ready_pct: 80.,
            require_stress_within_limit: true,
        }
    }
}

impl AlertThresholds {
    fn validate(self) -> Result<()> {
        ensure!(
            self.min_oos_apr_pct.is_finite(),
            "min-oos-apr-pct must be finite"
        );
        ensure!(
            self.max_oos_dd_bps > 0. && (2. * self.max_oos_dd_bps).is_finite(),
            "invalid max-oos-dd-bps"
        );
        ensure!(
            self.min_neff.is_finite() && self.min_neff > 0.,
            "invalid min-neff"
        );
        for (name, value) in [
            ("max-custody-venue-pct", self.max_custody_venue_pct),
            ("max-quote-mismatch-pct", self.max_quote_mismatch_pct),
            ("min-preflight-ready-pct", self.min_preflight_ready_pct),
        ] {
            ensure!((0. ..=100.).contains(&value), "{name} must be in [0, 100]");
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct AlertMetrics {
    pub oos_apr_pct: Option<f64>,
    pub oos_dd_bps: Option<f64>,
    pub neff: Option<f64>,
    pub active_pairs: Option<usize>,
    pub custody_venue_pct: Option<f64>,
    pub quote_mismatch_pct: Option<f64>,
    pub preflight: Option<(usize, usize)>,
    pub stress_within_limit: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Ok,
    Warn,
    Critical,
}

#[derive(Default, Serialize)]
pub struct AlertCounts {
    pub ok: usize,
    pub warn: usize,
    pub critical: usize,
    pub checks_evaluated: usize,
}

#[derive(Serialize)]
pub struct Alert {
    pub code: &'static str,
    pub severity: Severity,
    pub pillar: &'static str,
    pub observed: f64,
    pub threshold: f64,
    pub message: &'static str,
}

#[derive(Serialize)]
pub struct AlertReport {
    pub overall_status: Severity,
    pub counts: AlertCounts,
    pub alerts: Vec<Alert>,
    pub orders_submitted: bool,
}

pub fn evaluate_alerts(m: &AlertMetrics, t: AlertThresholds) -> Result<AlertReport> {
    t.validate()?;
    ensure!(
        [
            m.oos_apr_pct,
            m.oos_dd_bps,
            m.neff,
            m.custody_venue_pct,
            m.quote_mismatch_pct
        ]
        .into_iter()
        .flatten()
        .all(f64::is_finite)
            && m.oos_dd_bps.is_none_or(|x| x >= 0.)
            && m.neff.is_none_or(|x| x > 0.)
            && m.custody_venue_pct
                .is_none_or(|x| (0. ..=100. + 1e-9).contains(&x))
            && m.quote_mismatch_pct
                .is_none_or(|x| (0. ..=100. + 1e-9).contains(&x)),
        "invalid alert metrics"
    );
    let mut alerts = Vec::new();
    let mut counts = AlertCounts::default();
    let mut check = |code, pillar, observed, threshold, severity, message| {
        counts.checks_evaluated += 1;
        match severity {
            Severity::Ok => counts.ok += 1,
            Severity::Warn => counts.warn += 1,
            Severity::Critical => counts.critical += 1,
        }
        if severity != Severity::Ok {
            alerts.push(Alert {
                code,
                pillar,
                observed,
                threshold,
                severity,
                message,
            });
        }
    };
    let warn = |condition| {
        if condition {
            Severity::Warn
        } else {
            Severity::Ok
        }
    };
    if let Some(v) = m.oos_apr_pct {
        check(
            "oos_apr_below_min",
            "walk_forward",
            v,
            t.min_oos_apr_pct,
            warn(v < t.min_oos_apr_pct),
            "OOS APR is below the minimum",
        );
    }
    if let Some(v) = m.oos_dd_bps {
        let critical = v > 2. * t.max_oos_dd_bps;
        check(
            "oos_dd_above_max",
            "walk_forward",
            v,
            if critical {
                2. * t.max_oos_dd_bps
            } else {
                t.max_oos_dd_bps
            },
            if critical {
                Severity::Critical
            } else {
                warn(v > t.max_oos_dd_bps)
            },
            "OOS drawdown exceeds the limit",
        );
    }
    if let Some(v) = m.neff.filter(|_| m.active_pairs.is_some_and(|n| n >= 2)) {
        check(
            "neff_below_min",
            "correlation",
            v,
            t.min_neff,
            warn(v < t.min_neff),
            "Effective independent bets are below the minimum",
        );
    }
    if let Some(v) = m.custody_venue_pct {
        check(
            "custody_venue_above_max",
            "stress",
            v,
            if v > 50. {
                50.
            } else {
                t.max_custody_venue_pct
            },
            if v > 50. {
                Severity::Critical
            } else {
                warn(v > t.max_custody_venue_pct)
            },
            "Largest venue exposure exceeds the limit",
        );
    }
    if let Some(v) = m.quote_mismatch_pct {
        check(
            "quote_mismatch_above_max",
            "stress",
            v,
            t.max_quote_mismatch_pct,
            warn(v > t.max_quote_mismatch_pct),
            "Cross-quote exposure exceeds the limit",
        );
    }
    if let Some((ready, requested)) = m.preflight {
        ensure!(ready <= requested, "preflight ready exceeds requested");
        if requested > 0 {
            let v = 100. * ready as f64 / requested as f64;
            check(
                "preflight_ready_below_min",
                "preflight",
                v,
                t.min_preflight_ready_pct,
                if ready == 0 {
                    Severity::Critical
                } else {
                    warn(v < t.min_preflight_ready_pct)
                },
                "Preflight readiness is below the minimum",
            );
        }
    }
    if let Some(ok) = m
        .stress_within_limit
        .filter(|_| t.require_stress_within_limit)
    {
        check(
            "market_stress_outside_limit",
            "stress",
            f64::from(u8::from(ok)),
            1.,
            if ok { Severity::Ok } else { Severity::Critical },
            "One or more market stress scenarios exceed the loss limit",
        );
    }
    alerts.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.code.cmp(b.code)));
    Ok(AlertReport {
        overall_status: alerts.first().map_or(Severity::Ok, |a| a.severity),
        counts,
        alerts,
        orders_submitted: false,
    })
}

impl AlertReport {
    pub fn markdown(&self) -> Result<String> {
        let mut out=format!("# Global alerts\n\nStatus **{}** · {} checks · {} warnings · {} critical\n\n| Severity | Pillar | Code | Observed | Threshold | Message |\n|---|---|---|---:|---:|---|\n",
            self.overall_status.label(),self.counts.checks_evaluated,self.counts.warn,self.counts.critical);
        for a in &self.alerts {
            writeln!(
                out,
                "| {} | {} | {} | {:.4} | {:.4} | {} |",
                a.severity.label(),
                a.pillar,
                a.code,
                a.observed,
                a.threshold,
                a.message
            )?;
        }
        Ok(out)
    }
}

impl Severity {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}

#[derive(Default)]
pub struct AlertInputs {
    pub cycle_dir: Option<PathBuf>,
    pub desk_brief: Option<PathBuf>,
    pub walk_forward: Option<PathBuf>,
    pub stress: Option<PathBuf>,
    pub correlation: Option<PathBuf>,
    pub preflight: Option<PathBuf>,
    pub rebalance: Option<PathBuf>,
    pub portfolio: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
struct Reports {
    walk_forward: Option<WalkForward>,
    stress: Option<Stress>,
    correlation: Option<Correlation>,
    preflight: Option<Preflight>,
    rebalance: Option<Rebalance>,
    portfolio: Option<Portfolio>,
}
#[derive(Deserialize)]
struct WalkForward {
    oos_annualized_apr_pct: f64,
    worst_fold_oos_dd_bps: f64,
}
#[derive(Deserialize)]
struct Stress {
    largest_venue: Option<Custody>,
    quote_mismatch_pct_of_allocated: Option<f64>,
    market_shocks_within_limit: bool,
    #[serde(default)]
    scenarios: Vec<Scenario>,
}
#[derive(Deserialize)]
struct Scenario {
    within_loss_limit: Option<bool>,
}
#[derive(Deserialize)]
struct Custody {
    pct_of_capital: f64,
}
#[derive(Deserialize)]
struct Correlation {
    effective_independent_bets: f64,
    pairs: Option<Vec<Value>>,
    active_pairs: Option<usize>,
}
#[derive(Deserialize)]
struct Preflight {
    targets_ready: usize,
    targets_requested: usize,
}
#[derive(Deserialize)]
struct Portfolio {
    allocations: Vec<Allocation>,
}
#[derive(Deserialize)]
struct Allocation {
    notional_usd: f64,
}
#[derive(Deserialize)]
struct Rebalance {
    total_turnover_usd: f64,
}

fn read(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let doc: Value =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    ensure!(
        doc.is_object() && doc.get("orders_submitted").is_none_or(|v| v == false),
        "invalid read-only report {}",
        path.display()
    );
    Ok(doc)
}

/// Filesystem boundary for the pure evaluator.
pub fn run_alerts(
    input: &AlertInputs,
    t: AlertThresholds,
    root: &Path,
    dest: Option<&Path>,
) -> Result<AlertReport> {
    t.validate()?;
    let dest = dest
        .map(|p| crate::venues::paths::resolve_output_dir(root, p, false))
        .transpose()?;
    let files = [
        (
            "walk_forward",
            "global_walk_forward.json",
            &input.walk_forward,
        ),
        ("stress", "global_stress.json", &input.stress),
        ("correlation", "global_correlation.json", &input.correlation),
        ("preflight", "global_preflight.json", &input.preflight),
        ("rebalance", "global_rebalance.json", &input.rebalance),
        ("portfolio", "global_basis_portfolio.json", &input.portfolio),
    ];
    ensure!(
        input.cycle_dir.is_none()
            || (input.desk_brief.is_none() && files.iter().all(|(_, _, p)| p.is_none())),
        "cycle-dir conflicts with individual reports"
    );
    let mut docs = if let Some(p) = &input.desk_brief {
        read(p)?
    } else {
        Value::Object(Default::default())
    };
    if let Some(dir) = &input.cycle_dir {
        ensure!(dir.is_dir(), "invalid cycle-dir {}", dir.display());
    }
    for (key, name, explicit) in files {
        let auto = input.cycle_dir.as_ref().map(|dir| dir.join(name));
        if let Some(path) = explicit
            .as_ref()
            .or_else(|| auto.as_ref().filter(|p| p.exists()))
        {
            docs[key] = read(path)?;
        }
    }
    let docs: Reports = serde_json::from_value(docs).context("invalid alert input fields")?;
    ensure!(
        docs.walk_forward.is_some()
            || docs.stress.is_some()
            || docs.correlation.is_some()
            || docs.preflight.is_some()
            || docs.rebalance.is_some()
            || docs.portfolio.is_some(),
        "provide at least one report"
    );
    if let Some(r) = &docs.rebalance {
        ensure!(
            r.total_turnover_usd.is_finite() && r.total_turnover_usd >= 0.,
            "invalid rebalance turnover"
        );
    }
    if let Some(p) = &docs.portfolio {
        ensure!(
            p.allocations
                .iter()
                .all(|a| a.notional_usd.is_finite() && a.notional_usd >= 0.),
            "invalid allocation notional"
        );
    }
    let metrics = AlertMetrics {
        oos_apr_pct: docs.walk_forward.as_ref().map(|r| r.oos_annualized_apr_pct),
        oos_dd_bps: docs.walk_forward.map(|r| r.worst_fold_oos_dd_bps),
        neff: docs
            .correlation
            .as_ref()
            .map(|r| r.effective_independent_bets),
        active_pairs: docs
            .portfolio
            .map(|p| p.allocations.iter().filter(|a| a.notional_usd > 0.).count())
            .or_else(|| {
                docs.correlation
                    .and_then(|c| c.pairs.map(|p| p.len()).or(c.active_pairs))
            }),
        custody_venue_pct: docs
            .stress
            .as_ref()
            .and_then(|r| r.largest_venue.as_ref())
            .map(|r| r.pct_of_capital),
        quote_mismatch_pct: docs
            .stress
            .as_ref()
            .and_then(|r| r.quote_mismatch_pct_of_allocated),
        stress_within_limit: docs.stress.map(|r| {
            r.market_shocks_within_limit
                && r.scenarios
                    .iter()
                    .all(|s| s.within_loss_limit != Some(false))
        }),
        preflight: docs
            .preflight
            .map(|r| (r.targets_ready, r.targets_requested)),
    };
    let report = evaluate_alerts(&metrics, t)?;
    if let Some(dir) = dest {
        let dir = crate::download::report_directory(&dir)?;
        fs::write(
            dir.join("global_alerts.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_alerts.md"), report.markdown()?)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thresholds_and_sorting_are_exact() -> Result<()> {
        let m = AlertMetrics {
            oos_apr_pct: Some(-0.1),
            oos_dd_bps: Some(200.),
            neff: Some(1.),
            active_pairs: Some(1),
            custody_venue_pct: Some(51.),
            quote_mismatch_pct: Some(80.),
            preflight: Some((0, 2)),
            stress_within_limit: Some(false),
        };
        let r = evaluate_alerts(&m, AlertThresholds::default())?;
        assert_eq!(r.overall_status, Severity::Critical);
        assert_eq!(
            (
                r.counts.ok,
                r.counts.warn,
                r.counts.critical,
                r.counts.checks_evaluated
            ),
            (1, 2, 3, 6)
        );
        assert_eq!(
            r.alerts.iter().map(|a| a.code).collect::<Vec<_>>(),
            [
                "custody_venue_above_max",
                "market_stress_outside_limit",
                "preflight_ready_below_min",
                "oos_apr_below_min",
                "oos_dd_above_max"
            ]
        );
        assert!(evaluate_alerts(
            &m,
            AlertThresholds {
                min_neff: f64::NAN,
                ..Default::default()
            }
        )
        .is_err());
        Ok(())
    }
}
