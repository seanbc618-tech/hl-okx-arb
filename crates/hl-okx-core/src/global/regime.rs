//! Offline diagnostics of net settled funding and modeled cost recovery.
use super::{
    basis_carry::BasisCarryArchive,
    basis_portfolio::{ensure_not_banned, load_basis_archives},
    carry::daily_net_funding,
};
use crate::{download::report_directory, venues::paths::resolve_output_dir, Config};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub struct RegimeConfig {
    pub min_days: usize,
    pub extra_slip_bps: f64,
}
impl Default for RegimeConfig {
    fn default() -> Self {
        Self {
            min_days: 7,
            extra_slip_bps: 4.,
        }
    }
}
impl RegimeConfig {
    fn validate(self) -> Result<()> {
        ensure!(
            (3..=90).contains(&self.min_days),
            "min-days must be in [3, 90]"
        );
        ensure!(
            self.extra_slip_bps.is_finite() && self.extra_slip_bps >= 0.,
            "extra-slip-bps must be finite and nonnegative"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegimeClass {
    Structural,
    Persistent,
    MeanReverting,
    Spiky,
    Negative,
}
impl RegimeClass {
    fn name(self) -> &'static str {
        match self {
            Self::Structural => "structural",
            Self::Persistent => "persistent",
            Self::MeanReverting => "mean_reverting",
            Self::Spiky => "spiky",
            Self::Negative => "negative",
        }
    }
}

#[derive(Serialize)]
pub struct FundingDiagnostics {
    pub complete_days: usize,
    pub mean_daily_funding_apr_pct: Option<f64>,
    pub std_daily_funding_apr_pct: Option<f64>,
    pub positive_day_pct: Option<f64>,
    pub sign_flip_count: usize,
    pub sign_flip_rate_pct: Option<f64>,
    pub ar1_phi: Option<f64>,
    pub half_life_days: Option<f64>,
    pub breakeven_days: Option<f64>,
    pub safety_ratio: Option<f64>,
    pub rolling_7d_positive_pct: Option<f64>,
    pub regime: RegimeClass,
}

#[derive(Serialize)]
pub struct RegimeRow {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub round_trip_cost_bps: f64,
    #[serde(flatten)]
    pub metrics: FundingDiagnostics,
}

#[derive(Serialize)]
pub struct RegimeReport {
    pub orders_submitted: bool,
    pub total_pairs: usize,
    pub structural_count: usize,
    pub persistent_count: usize,
    pub mean_reverting_count: usize,
    pub spiky_count: usize,
    pub negative_count: usize,
    pub min_days: usize,
    pub extra_slip_bps: f64,
    pub rows: Vec<RegimeRow>,
}

fn finite(x: f64) -> Option<f64> {
    x.is_finite().then_some(x)
}
fn pct(n: usize, total: usize) -> Option<f64> {
    (total > 0).then(|| 100. * n as f64 / total as f64)
}

fn diagnose(x: &[f64], cost: f64, min_days: usize) -> Result<FundingDiagnostics> {
    let n = x.len();
    ensure!(
        x.iter().all(|v| v.is_finite()) && cost.is_finite(),
        "non-finite regime inputs"
    );
    let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
    let avg = (!x.is_empty()).then(|| mean(x));
    let std = avg
        .filter(|_| n > 1)
        .map(|m| (x.iter().map(|v| (v - m).powi(2)).sum::<f64>() / (n - 1) as f64).sqrt());
    let pos = pct(x.iter().filter(|&&v| v > 0.).count(), n);
    let flips = x
        .windows(2)
        .filter(|w| (w[0] > 0. && w[1] < 0.) || (w[0] < 0. && w[1] > 0.))
        .count();
    let flip_pct = pct(flips, n.saturating_sub(1));
    let rolling = pct(
        x.windows(7).filter(|w| w.iter().sum::<f64>() > 0.).count(),
        n.saturating_sub(6),
    );
    let phi = if n >= min_days {
        let (lag, current) = (&x[..n - 1], &x[1..]);
        let (ml, mc) = (mean(lag), mean(current));
        let variance = lag.iter().map(|v| (v - ml).powi(2)).sum::<f64>();
        let covariance = lag
            .iter()
            .zip(current)
            .map(|(a, b)| (a - ml) * (b - mc))
            .sum::<f64>();
        ensure!(
            variance.is_finite() && covariance.is_finite(),
            "AR(1) moments overflow"
        );
        (variance > 1e-18).then(|| covariance / variance)
    } else {
        None
    };
    let half = phi
        .filter(|p| *p > 0. && *p < 1.)
        .and_then(|p| finite(-std::f64::consts::LN_2 / p.ln()));
    let breakeven = avg
        .filter(|v| *v > 0. && cost > 0.)
        .and_then(|v| finite((cost / 100.) * 365. / v))
        .filter(|x| *x > 0.);
    let safety = half
        .zip(breakeven)
        .and_then(|(h, b)| finite(h / b))
        .filter(|v| *v > 0.);
    ensure!(
        [avg, std, phi].into_iter().flatten().all(f64::is_finite),
        "regime moments overflow"
    );
    let regime = match (avg, pos, rolling) {
        (Some(m), _, _) if m <= 0. => RegimeClass::Negative,
        (_, Some(p), Some(r))
            if p >= 85.
                && r >= 90.
                && ((n >= min_days && phi.is_none())
                    || phi.is_some_and(|p| p >= 0.70)
                    || flip_pct.is_some_and(|v| v <= 15.)) =>
        {
            RegimeClass::Structural
        }
        (_, Some(p), Some(r)) if p >= 70. && r >= 75. => RegimeClass::Persistent,
        (_, Some(p), _) if p >= 50. && half.is_some_and(|h| h >= 1.) => RegimeClass::MeanReverting,
        _ => RegimeClass::Spiky,
    };
    Ok(FundingDiagnostics {
        complete_days: n,
        mean_daily_funding_apr_pct: avg,
        std_daily_funding_apr_pct: std,
        positive_day_pct: pos,
        sign_flip_count: flips,
        sign_flip_rate_pct: flip_pct,
        ar1_phi: phi,
        half_life_days: half,
        breakeven_days: breakeven,
        safety_ratio: safety,
        rolling_7d_positive_pct: rolling,
        regime,
    })
}

fn archive_diagnostics(
    a: &BasisCarryArchive,
    cost: f64,
    min_days: usize,
) -> Result<FundingDiagnostics> {
    let values: Vec<_> = daily_net_funding(&a.carry)?
        .into_iter()
        .map(|v| v * 36_500.)
        .collect();
    diagnose(&values, cost, min_days)
}

pub(super) fn classify_archive_regime(
    a: &BasisCarryArchive,
    extra_slip_bps: f64,
    min_days: usize,
) -> Result<RegimeClass> {
    Ok(archive_diagnostics(a, a.carry.round_trip_cost_bps(extra_slip_bps), min_days)?.regime)
}

/// Evaluate settled events without accessing files or the network.
pub fn evaluate_regime(archives: &[BasisCarryArchive], cfg: RegimeConfig) -> Result<RegimeReport> {
    cfg.validate()?;
    ensure!(!archives.is_empty(), "at least one archived pair required");
    let mut keys = BTreeSet::new();
    let mut rows = Vec::with_capacity(archives.len());
    for a in archives {
        ensure_not_banned(a, None)?;
        let c = &a.carry;
        c.validate()?;
        let key = (
            c.canonical_asset.to_ascii_uppercase(),
            c.long_venue.to_ascii_lowercase(),
            c.short_venue.to_ascii_lowercase(),
        );
        ensure!(keys.insert(key.clone()), "duplicate regime pair {key:?}");
        let cost = c.round_trip_cost_bps(cfg.extra_slip_bps);
        rows.push(RegimeRow {
            canonical_asset: key.0,
            long_venue: key.1,
            short_venue: key.2,
            round_trip_cost_bps: cost,
            metrics: archive_diagnostics(a, cost, cfg.min_days)?,
        });
    }
    let descending = |a: Option<f64>, b: Option<f64>| {
        b.unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a.unwrap_or(f64::NEG_INFINITY))
    };
    rows.sort_by(|a, b| {
        a.metrics
            .regime
            .cmp(&b.metrics.regime)
            .then_with(|| descending(a.metrics.positive_day_pct, b.metrics.positive_day_pct))
            .then_with(|| {
                descending(
                    a.metrics.mean_daily_funding_apr_pct,
                    b.metrics.mean_daily_funding_apr_pct,
                )
            })
            .then_with(|| {
                (&a.canonical_asset, &a.long_venue, &a.short_venue).cmp(&(
                    &b.canonical_asset,
                    &b.long_venue,
                    &b.short_venue,
                ))
            })
    });
    let count = |class| rows.iter().filter(|r| r.metrics.regime == class).count();
    Ok(RegimeReport {
        orders_submitted: false,
        total_pairs: rows.len(),
        structural_count: count(RegimeClass::Structural),
        persistent_count: count(RegimeClass::Persistent),
        mean_reverting_count: count(RegimeClass::MeanReverting),
        spiky_count: count(RegimeClass::Spiky),
        negative_count: count(RegimeClass::Negative),
        min_days: cfg.min_days,
        extra_slip_bps: cfg.extra_slip_bps,
        rows,
    })
}

impl RegimeReport {
    pub fn markdown(&self, top: usize) -> Result<String> {
        let mut out=format!("# Funding regime\n\n{} routes · {} structural · {} persistent · {} mean reverting · {} spiky · {} negative\n\nComplete 24-hour windows start at the archive start. Empty windows count as zero settled carry. Sign changes use adjacent days with strictly opposite signs; transitions touching zero stay in the denominator.\n\n| Asset | Long | Short | Regime | Days | Mean APR % | Std APR % | Positive days % | Sign flips % | 7-day positive % | AR(1) phi | Half-life days | Breakeven days | Safety ratio |\n|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n",self.total_pairs,self.structural_count,self.persistent_count,self.mean_reverting_count,self.spiky_count,self.negative_count);
        let show = |v: Option<f64>| v.map_or_else(|| "—".into(), |v| format!("{v:.6}"));
        for r in self.rows.iter().take(top) {
            let m = &r.metrics;
            writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                r.canonical_asset,
                r.long_venue,
                r.short_venue,
                m.regime.name(),
                m.complete_days,
                show(m.mean_daily_funding_apr_pct),
                show(m.std_daily_funding_apr_pct),
                show(m.positive_day_pct),
                show(m.sign_flip_rate_pct),
                show(m.rolling_7d_positive_pct),
                show(m.ar1_phi),
                show(m.half_life_days),
                show(m.breakeven_days),
                show(m.safety_ratio)
            )?;
        }
        Ok(out)
    }
}

pub fn run_regime(
    config: &Config,
    paths: &[PathBuf],
    cfg: RegimeConfig,
    top: usize,
    output: Option<&Path>,
) -> Result<RegimeReport> {
    cfg.validate()?;
    ensure!(top > 0, "top must be positive");
    ensure!(!paths.is_empty(), "provide at least one archive-file");
    let output = output
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let report = evaluate_regime(&load_basis_archives(config, paths)?, cfg)?;
    if let Some(out) = output {
        let json = serde_json::to_vec_pretty(&report)?;
        let md = report.markdown(top)?;
        let out = report_directory(&out)?;
        fs::write(out.join("global_regime.json"), json)?;
        fs::write(out.join("global_regime.md"), md)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        global::carry::{CarryArchive, FundingPoint},
        timeutil::DAY_MS,
    };

    #[test]
    fn geometric_decay_and_structural_and_spiky_series() -> Result<()> {
        let decay: Vec<_> = (0..14).map(|i| 100. * 0.5_f64.powi(i)).collect();
        let r = diagnose(&decay, 20., 7)?;
        assert!((r.ar1_phi.unwrap() - 0.5).abs() < 1e-9);
        assert!((r.half_life_days.unwrap() - 1.).abs() < 1e-9);
        let constant = diagnose(&[15.; 14], 20., 7)?;
        assert_eq!(constant.ar1_phi, None);
        assert_eq!(constant.positive_day_pct, Some(100.));
        assert_eq!(constant.regime, RegimeClass::Structural);
        assert_eq!(constant.breakeven_days, Some(73. / 15.));
        let alternating = diagnose(
            &(0..14)
                .map(|i| if i % 2 == 0 { 30. } else { -20. })
                .collect::<Vec<_>>(),
            20.,
            7,
        )?;
        assert_eq!(alternating.sign_flip_count, 13);
        assert_eq!(alternating.sign_flip_rate_pct, Some(100.));
        assert_eq!(alternating.regime, RegimeClass::Spiky);
        let short = diagnose(&[1., 0., -1.], 20., 7)?;
        assert_eq!(short.ar1_phi, None);
        assert_eq!(short.sign_flip_rate_pct, Some(0.));
        assert_eq!(short.rolling_7d_positive_pct, None);
        Ok(())
    }

    #[test]
    fn settled_buckets_and_prevalidation() -> Result<()> {
        let mut a = BasisCarryArchive {
            carry: CarryArchive {
                canonical_asset: "BTC".into(),
                long_venue: "hl_perp".into(),
                short_venue: "lighter".into(),
                long_symbol: "BTC".into(),
                short_symbol: "BTC".into(),
                start_ms: 123,
                end_ms: 123 + 7 * DAY_MS + 100,
                days: 7,
                long_taker_bps: 5.,
                short_taker_bps: 0.,
                long_funding: vec![],
                short_funding: vec![
                    FundingPoint {
                        ts_ms: 123,
                        rate: 0.001,
                    },
                    FundingPoint {
                        ts_ms: 123,
                        rate: 0.001,
                    },
                    FundingPoint {
                        ts_ms: 123 + DAY_MS,
                        rate: -0.0002,
                    },
                    FundingPoint {
                        ts_ms: 123 + 7 * DAY_MS,
                        rate: 1.,
                    },
                ],
            },
            long_candles: vec![],
            short_candles: vec![],
        };
        let report = evaluate_regime(std::slice::from_ref(&a), RegimeConfig::default())?;
        assert_eq!(report.rows[0].metrics.sign_flip_count, 1);
        assert!(
            (report.rows[0].metrics.mean_daily_funding_apr_pct.unwrap() - (0.0008 * 36_500. / 7.))
                .abs()
                < 1e-12
        );
        assert!(evaluate_regime(&[], RegimeConfig::default()).is_err());
        for slip in [-1., f64::NAN] {
            assert!(evaluate_regime(
                std::slice::from_ref(&a),
                RegimeConfig {
                    extra_slip_bps: slip,
                    ..Default::default()
                }
            )
            .is_err());
        }
        a.carry.canonical_asset = "SKHYNIX".into();
        assert!(evaluate_regime(&[a], RegimeConfig::default()).is_err());
        Ok(())
    }
}
