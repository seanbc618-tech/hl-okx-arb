//! Offline deployability scoring for historical basis and funding archives.

use super::{
    basis_carry::{evaluate_basis_carry, BasisCarryArchive, BasisCarryReport},
    basis_portfolio::{ensure_not_banned, load_basis_archives},
    carry::{points, CarryEvalConfig},
};
use crate::{
    config::Config, download::report_directory, paper::runtime::csv_row, timeutil::HOUR_MS,
    venues::paths::resolve_output_dir,
};
use anyhow::{ensure, Result};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize)]
pub struct ScorecardConfig {
    pub extra_slip_bps: f64,
    pub window_days: u32,
    pub min_apr_pct: f64,
    pub max_dd_bps: f64,
    pub min_persistence_pct: f64,
    pub export_csv: bool,
}

impl Default for ScorecardConfig {
    fn default() -> Self {
        Self {
            extra_slip_bps: 4.0,
            window_days: 7,
            min_apr_pct: 2.0,
            max_dd_bps: 50.0,
            min_persistence_pct: 60.0,
            export_csv: false,
        }
    }
}

impl ScorecardConfig {
    fn validate(&self) -> Result<()> {
        ensure!(self.window_days > 0, "window-days must be positive");
        ensure!(
            self.extra_slip_bps.is_finite() && self.extra_slip_bps >= 0.,
            "extra-slip-bps must be finite and nonnegative"
        );
        ensure!(self.min_apr_pct.is_finite(), "min-apr-pct must be finite");
        ensure!(
            self.max_dd_bps.is_finite() && self.max_dd_bps > 0.,
            "max-dd-bps must be finite and positive"
        );
        ensure!(
            (0.0..=100.0).contains(&self.min_persistence_pct),
            "min-persistence-pct must be in [0, 100]"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployTier {
    TierA,
    TierB,
    TierC,
}

impl DeployTier {
    fn label(self) -> &'static str {
        match self {
            Self::TierA => "tier_a",
            Self::TierB => "tier_b",
            Self::TierC => "tier_c",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ScorecardRow {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub tier: DeployTier,
    pub blocking_gates: Vec<&'static str>,
    pub sub_windows_evaluated: usize,
    pub positive_funding_windows: usize,
    pub funding_persistence_pct: f64,
    pub fee_breakeven_days: Option<f64>,
    pub combined_net_apr_pct: f64,
    pub funding_net_apr_pct: f64,
    pub combined_max_dd_bps: f64,
    pub combined_calmar_ratio: Option<f64>,
    pub basis_std_bps: f64,
    pub coverage_pct: f64,
    pub persistence_score: f64,
    pub basis_risk_score: f64,
    pub cost_efficiency_score: f64,
    pub return_quality_score: f64,
    pub total_score: f64,
}

impl ScorecardRow {
    fn key(&self) -> (&str, &str, &str) {
        (&self.canonical_asset, &self.long_venue, &self.short_venue)
    }
}

#[derive(Debug, Serialize)]
pub struct ScorecardReport {
    pub report_dir: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub config: ScorecardConfig,
    pub total_pairs: usize,
    pub tier_a_count: usize,
    pub tier_b_count: usize,
    pub tier_c_count: usize,
    pub rows: Vec<ScorecardRow>,
    pub return_scope: &'static str,
}

fn funding_windows(
    a: &BasisCarryArchive,
    r: &BasisCarryReport,
    days: u32,
) -> Result<(usize, usize)> {
    let width = i64::from(days) * 24 * HOUR_MS;
    let span = r.held_end_ms - r.held_start_ms + HOUR_MS;
    let mut windows = vec![0.; (span / width).max(1) as usize];
    for (events, sign) in [(&a.carry.long_funding, -1.), (&a.carry.short_funding, 1.)] {
        for (ts, rate) in points(events, r.held_start_ms, r.held_end_ms + 1)? {
            let index = ((ts - r.held_start_ms) / width) as usize;
            if let Some(net) = windows.get_mut(index) {
                *net += sign * rate;
            }
        }
    }
    Ok((
        windows.len(),
        windows.iter().filter(|&&net| net > 0.).count(),
    ))
}

fn score_pair(a: &BasisCarryArchive, cfg: &ScorecardConfig) -> Result<ScorecardRow> {
    let r = evaluate_basis_carry(
        a,
        &CarryEvalConfig {
            notional_usd: 10_000.,
            extra_slip_bps: cfg.extra_slip_bps,
        },
    )?;
    let (windows, positive) = funding_windows(a, &r, cfg.window_days)?;
    let persistence = positive as f64 / windows as f64 * 100.;
    let daily = r.funding_gross_usd / r.actual_span_days;
    let breakeven = (daily > 1e-9)
        .then(|| r.round_trip_cost_usd / daily)
        .filter(|v| v.is_finite());
    let apr = r.combined_net_apr_pct;
    let dd = r.combined_max_dd_bps;
    let calmar = (dd > 1e-9)
        .then(|| apr / (dd / 100.))
        .filter(|v| v.is_finite());
    let persistence_score = (persistence
        * if r.funding_net_apr_pct > 0. {
            0.25
        } else {
            0.10
        })
    .clamp(0., 25.);
    let basis_risk_score = (15. * (1. - (dd / cfg.max_dd_bps / 2.).clamp(0., 1.))
        + 10. * (1. - (r.basis_std_bps / 15.).clamp(0., 1.)))
    .clamp(0., 25.);
    let cost_efficiency_score = breakeven
        .map_or(0., |d| 25. * (1. - (d / 30.).clamp(0., 1.)))
        .clamp(0., 25.);
    let return_quality_score = (15. * (apr / 10.).clamp(0., 1.)
        + 10. * (calmar.unwrap_or(0.) / 40.).clamp(0., 1.))
    .clamp(0., 25.);
    let total_score =
        persistence_score + basis_risk_score + cost_efficiency_score + return_quality_score;
    let blocking_gates = [
        (total_score < 70., "score_below_70"),
        (apr < cfg.min_apr_pct, "combined_apr_below_min"),
        (r.funding_net_apr_pct <= 0., "funding_net_non_positive"),
        (dd > cfg.max_dd_bps, "combined_dd_above_max"),
        (
            persistence < cfg.min_persistence_pct,
            "persistence_below_min",
        ),
        (r.coverage_pct < 95., "coverage_below_95"),
    ]
    .into_iter()
    .filter_map(|(blocked, gate)| blocked.then_some(gate))
    .collect::<Vec<_>>();
    let tier = if blocking_gates.is_empty() {
        DeployTier::TierA
    } else if total_score >= 45. && apr > 0. && r.coverage_pct >= 90. {
        DeployTier::TierB
    } else {
        DeployTier::TierC
    };
    Ok(ScorecardRow {
        canonical_asset: r.canonical_asset,
        long_venue: r.long_venue,
        short_venue: r.short_venue,
        tier,
        blocking_gates,
        sub_windows_evaluated: windows,
        positive_funding_windows: positive,
        funding_persistence_pct: persistence,
        fee_breakeven_days: breakeven,
        combined_net_apr_pct: apr,
        funding_net_apr_pct: r.funding_net_apr_pct,
        combined_max_dd_bps: dd,
        combined_calmar_ratio: calmar,
        basis_std_bps: r.basis_std_bps,
        coverage_pct: r.coverage_pct,
        persistence_score,
        basis_risk_score,
        cost_efficiency_score,
        return_quality_score,
        total_score,
    })
}

pub fn score_basis_archives(
    archives: &[BasisCarryArchive],
    cfg: &ScorecardConfig,
) -> Result<ScorecardReport> {
    cfg.validate()?;
    let mut keys = BTreeSet::new();
    for a in archives {
        ensure_not_banned(a, None)?;
        let key = (
            &a.carry.canonical_asset,
            &a.carry.long_venue,
            &a.carry.short_venue,
        );
        ensure!(keys.insert(key), "duplicate scorecard pair {key:?}");
    }
    let mut rows = archives
        .iter()
        .map(|a| score_pair(a, cfg))
        .collect::<Result<Vec<_>>>()?;
    rows.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| b.total_score.total_cmp(&a.total_score))
            .then_with(|| b.combined_net_apr_pct.total_cmp(&a.combined_net_apr_pct))
            .then_with(|| a.key().cmp(&b.key()))
    });
    let count = |tier| rows.iter().filter(|r| r.tier == tier).count();
    Ok(ScorecardReport {
        report_dir: None, csv_path: None, orders_submitted: false, config: cfg.clone(),
        total_pairs: rows.len(), tier_a_count: count(DeployTier::TierA),
        tier_b_count: count(DeployTier::TierB), tier_c_count: count(DeployTier::TierC),
        rows, return_scope: "Offline historical screening at $10,000 per pair using settled funding and hourly close basis MTM, net of round-trip costs. Tiers describe the archived window only.",
    })
}

pub fn run_scorecard(
    config: &Config,
    inputs: &[PathBuf],
    cfg: &ScorecardConfig,
    reports_dir: Option<&Path>,
) -> Result<ScorecardReport> {
    cfg.validate()?;
    ensure!(!inputs.is_empty(), "at least one archive-file is required");
    ensure!(
        !cfg.export_csv || reports_dir.is_some(),
        "--export-csv requires --reports-dir"
    );
    let destination = reports_dir
        .map(|dir| resolve_output_dir(&config.repo_root, dir, false))
        .transpose()?;
    let mut report = score_basis_archives(&load_basis_archives(config, inputs)?, cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        let md = report.markdown()?;
        if cfg.export_csv {
            let path = dir.join("global_scorecard.csv");
            let mut csv = csv_row(
                [
                    "canonical_asset",
                    "long_venue",
                    "short_venue",
                    "tier",
                    "total_score",
                    "persistence_score",
                    "basis_risk_score",
                    "cost_efficiency_score",
                    "return_quality_score",
                    "combined_net_apr_pct",
                    "funding_net_apr_pct",
                    "combined_max_dd_bps",
                    "funding_persistence_pct",
                    "coverage_pct",
                    "fee_breakeven_days",
                    "blocking_gates",
                ]
                .map(str::to_owned),
            );
            csv.push_str("\r\n");
            for row in &report.rows {
                csv.push_str(&csv_row([
                    row.canonical_asset.clone(),
                    row.long_venue.clone(),
                    row.short_venue.clone(),
                    row.tier.label().into(),
                    row.total_score.to_string(),
                    row.persistence_score.to_string(),
                    row.basis_risk_score.to_string(),
                    row.cost_efficiency_score.to_string(),
                    row.return_quality_score.to_string(),
                    row.combined_net_apr_pct.to_string(),
                    row.funding_net_apr_pct.to_string(),
                    row.combined_max_dd_bps.to_string(),
                    row.funding_persistence_pct.to_string(),
                    row.coverage_pct.to_string(),
                    row.fee_breakeven_days
                        .map(|d| d.to_string())
                        .unwrap_or_default(),
                    row.blocking_gates.join(", "),
                ]));
                csv.push_str("\r\n");
            }
            fs::write(&path, csv)?;
            report.csv_path = Some(path);
        }
        fs::write(dir.join("global_scorecard.md"), md)?;
        fs::write(
            dir.join("global_scorecard.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
    }
    Ok(report)
}

impl ScorecardReport {
    pub(super) fn markdown(&self) -> Result<String> {
        let mut md = format!("# Global deployability scorecard\n\n{}\n\nPairs {} · Tier A {} · Tier B {} · Tier C {}\n\n| Asset | Long | Short | Tier | Score | Persistence | Basis risk | Cost efficiency | Return quality | Blocking gates |\n|---|---|---|---|---:|---:|---:|---:|---:|---|\n",
            self.return_scope, self.total_pairs, self.tier_a_count, self.tier_b_count, self.tier_c_count);
        for row in &self.rows {
            writeln!(
                md,
                "| {} | {} | {} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {} |",
                row.canonical_asset,
                row.long_venue,
                row.short_venue,
                row.tier.label(),
                row.total_score,
                row.persistence_score,
                row.basis_risk_score,
                row.cost_efficiency_score,
                row.return_quality_score,
                row.blocking_gates.join(", ")
            )?;
        }
        Ok(md)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::{basis_carry::CandlePoint, carry::FundingPoint};
    use crate::timeutil::DAY_MS;

    fn pair(asset: &str, rates: [f64; 2]) -> BasisCarryArchive {
        let candles: Vec<_> = (0..336)
            .map(|hour| CandlePoint {
                ts_ms: hour * HOUR_MS,
                close: 100.,
            })
            .collect();
        BasisCarryArchive {
            carry: super::super::carry::CarryArchive {
                canonical_asset: asset.into(),
                long_venue: "hl_perp".into(),
                short_venue: "lighter".into(),
                long_symbol: asset.into(),
                short_symbol: asset.into(),
                start_ms: 0,
                end_ms: 14 * DAY_MS,
                days: 14,
                long_taker_bps: 0.,
                short_taker_bps: 0.,
                long_funding: vec![],
                short_funding: rates
                    .into_iter()
                    .enumerate()
                    .map(|(i, rate)| FundingPoint {
                        ts_ms: i as i64 * 7 * DAY_MS,
                        rate,
                    })
                    .collect(),
            },
            long_candles: candles.clone(),
            short_candles: candles,
        }
    }

    #[test]
    fn tiers_explain_gates_and_window_boundaries() -> Result<()> {
        let cfg = ScorecardConfig::default();
        let mut pairs = [
            pair("BTC", [0.01, 0.01]),
            pair("ETH", [0.01, 0.]),
            pair("SOL", [-0.01, -0.01]),
        ];
        let report = score_basis_archives(&pairs, &cfg)?;
        assert_eq!(
            (
                report.tier_a_count,
                report.tier_b_count,
                report.tier_c_count
            ),
            (1, 1, 1)
        );
        assert!(report.rows[0].blocking_gates.is_empty());
        let watch = &report.rows[1];
        assert_eq!(
            (watch.sub_windows_evaluated, watch.positive_funding_windows),
            (2, 1)
        );
        assert_eq!(watch.funding_persistence_pct, 50.);
        assert_eq!(watch.blocking_gates, ["persistence_below_min"]);
        assert!(report.rows[2]
            .blocking_gates
            .contains(&"funding_net_non_positive"));
        pairs.reverse();
        assert_eq!(
            serde_json::to_vec(&report)?,
            serde_json::to_vec(&score_basis_archives(&pairs, &cfg)?)?
        );
        assert!(
            score_basis_archives(&[pair("BTC", [0.01; 2]), pair("BTC", [0.01; 2])], &cfg).is_err()
        );
        assert!(score_basis_archives(&[pair("SKHYNIX", [0.01, 0.01])], &cfg).is_err());
        let short = score_basis_archives(
            &pairs,
            &ScorecardConfig {
                window_days: 30,
                ..cfg
            },
        )?;
        assert!(short.rows.iter().all(|row| row.sub_windows_evaluated == 1));
        Ok(())
    }
}
