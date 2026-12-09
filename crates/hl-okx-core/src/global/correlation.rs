//! Offline correlation of synchronized hourly MTM returns.
use super::{
    basis_carry::{evaluate_basis_carry, BasisCarryArchive, BasisCarryReport},
    basis_portfolio::{ensure_not_banned, load_basis_archives},
    carry::CarryEvalConfig,
    rebalance::{load_positions, PositionSpec},
};
use crate::{timeutil::HOUR_MS, venues::paths::resolve_output_dir, Config};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

pub struct CorrelationConfig {
    pub archive_files: Vec<PathBuf>,
    pub portfolio_file: Option<PathBuf>,
    pub top_pairs: usize,
    pub extra_slip_bps: f64,
    pub redundancy_threshold: f64,
}

impl Default for CorrelationConfig {
    fn default() -> Self {
        Self {
            archive_files: Vec::new(),
            portfolio_file: None,
            top_pairs: 12,
            extra_slip_bps: 4.,
            redundancy_threshold: 0.75,
        }
    }
}

impl CorrelationConfig {
    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=50).contains(&self.top_pairs),
            "top-pairs must be in 1..=50"
        );
        ensure!(
            self.extra_slip_bps.is_finite() && self.extra_slip_bps >= 0.,
            "invalid extra-slip-bps"
        );
        ensure!(
            self.redundancy_threshold > 0. && self.redundancy_threshold <= 1.,
            "redundancy-threshold must be in (0, 1]"
        );
        Ok(())
    }
}

type Key = (String, String, String);

fn key(asset: &str, long: &str, short: &str) -> Key {
    (
        asset.trim().to_ascii_uppercase(),
        long.trim().to_ascii_lowercase(),
        short.trim().to_ascii_lowercase(),
    )
}

#[derive(Serialize)]
pub struct CorrelationPairInfo {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub notional_usd: f64,
    pub weight: f64,
    pub combined_net_apr_pct: f64,
    pub zero_variance: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct PairCorrelation {
    /// Zero-based indices into the pairs array.
    pub left: usize,
    pub right: usize,
    pub corr: f64,
}

#[derive(Serialize)]
pub struct GlobalCorrelationReport {
    pub orders_submitted: bool,
    pub start_ms: i64,
    pub end_ms: i64,
    pub hourly_increments: usize,
    pub portfolio_weighted: bool,
    pub redundancy_threshold: f64,
    pub pairs: Vec<CorrelationPairInfo>,
    pub matrix: Vec<Vec<f64>>,
    pub effective_independent_bets: f64,
    pub herfindahl_n: f64,
    pub avg_pairwise_corr: f64,
    pub avg_same_asset_corr: Option<f64>,
    pub avg_cross_asset_corr: Option<f64>,
    pub max_pairwise_corr: Option<PairCorrelation>,
    pub min_pairwise_corr: Option<PairCorrelation>,
    pub redundant_pairs: Vec<PairCorrelation>,
}

pub fn evaluate_correlation(
    archives: &[BasisCarryArchive],
    portfolio: Option<&[PositionSpec]>,
    cfg: &CorrelationConfig,
) -> Result<GlobalCorrelationReport> {
    cfg.validate()?;
    let mut indexed = BTreeMap::new();
    for archive in archives {
        ensure_not_banned(archive, None)?;
        let c = &archive.carry;
        let k = key(&c.canonical_asset, &c.long_venue, &c.short_venue);
        ensure!(
            indexed.insert(k.clone(), archive).is_none(),
            "duplicate archive pair {k:?}"
        );
    }
    let mut notionals = BTreeMap::new();
    if let Some(positions) = portfolio {
        for p in positions {
            let k = key(&p.canonical_asset, &p.long_venue, &p.short_venue);
            ensure!(
                p.notional_usd.is_finite() && p.notional_usd >= 0.,
                "invalid allocation for {k:?}"
            );
            ensure!(
                indexed.contains_key(&k),
                "portfolio pair has no archive {k:?}"
            );
            ensure!(
                notionals.insert(k.clone(), p.notional_usd).is_none(),
                "duplicate allocation {k:?}"
            );
        }
    }
    let mut selected = Vec::new();
    for (k, archive) in indexed {
        let amount = if portfolio.is_some() {
            notionals.get(&k).copied().unwrap_or(0.)
        } else {
            10_000.
        };
        if amount == 0. {
            continue;
        }
        let evaluated = evaluate_basis_carry(
            archive,
            &CarryEvalConfig {
                notional_usd: amount,
                extra_slip_bps: cfg.extra_slip_bps,
            },
        )
        .with_context(|| format!("evaluate {k:?}"))?;
        selected.push((
            k,
            amount,
            evaluated.combined_net_apr_pct,
            evaluated.hourly_curve,
        ));
    }
    if portfolio.is_none() {
        selected.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        selected.truncate(cfg.top_pairs);
    }
    let first = selected.first().context("no selected pairs")?;
    let mut times: Vec<_> = first.3.iter().map(|row| row.ts_ms).collect();
    for (_, _, _, curve) in selected.iter().skip(1) {
        times.retain(|ts| curve.binary_search_by_key(ts, |row| row.ts_ms).is_ok());
    }
    let hours: Vec<_> = consecutive_hours(&times).collect();
    ensure!(
        hours.len() >= 2,
        "at least two common one-hour increments required"
    );
    let total: f64 = selected.iter().map(|row| row.1).sum();
    ensure!(
        total.is_finite() && total > 0.,
        "invalid total allocated notional"
    );
    let mut pairs = Vec::new();
    let mut series = Vec::new();
    for ((canonical_asset, long_venue, short_venue), amount, apr, curve) in selected {
        let marks: BTreeMap<_, _> = curve
            .into_iter()
            .map(|r| (r.ts_ms, r.combined_net_usd))
            .collect();
        let returns: Vec<_> = hours
            .iter()
            .map(|(a, b)| (marks[b] - marks[a]) / amount)
            .collect();
        let normalized = unit_series(&returns)?;
        pairs.push(CorrelationPairInfo {
            canonical_asset,
            long_venue,
            short_venue,
            notional_usd: amount,
            weight: amount / total,
            combined_net_apr_pct: apr,
            zero_variance: normalized.is_none(),
        });
        series.push(normalized);
    }
    let (start_ms, _) = *hours.first().context("missing first increment")?;
    let (_, end_ms) = *hours.last().context("missing last increment")?;
    Ok(summarize(
        pairs,
        &series,
        start_ms,
        end_ms,
        hours.len(),
        portfolio.is_some(),
        cfg.redundancy_threshold,
    ))
}

fn consecutive_hours(times: &[i64]) -> impl Iterator<Item = (i64, i64)> + '_ {
    times
        .windows(2)
        .filter(|w| w[1].checked_sub(w[0]) == Some(HOUR_MS))
        .map(|w| (w[0], w[1]))
}

pub(super) fn pair_correlation(a: &BasisCarryReport, b: &BasisCarryReport) -> Result<Option<f64>> {
    let marks = |r: &BasisCarryReport| {
        r.hourly_curve
            .iter()
            .map(|row| (row.ts_ms, row.combined_net_usd))
            .collect::<BTreeMap<_, _>>()
    };
    let left = marks(a);
    let right = marks(b);
    let times: Vec<_> = left
        .keys()
        .copied()
        .filter(|t| right.contains_key(t))
        .collect();
    let (x, y): (Vec<_>, Vec<_>) = consecutive_hours(&times)
        .map(|(s, t)| {
            (
                (left[&t] - left[&s]) / a.notional_usd,
                (right[&t] - right[&s]) / b.notional_usd,
            )
        })
        .unzip();
    if x.len() < 2 {
        return Ok(None);
    }
    Ok(Some(pearson(&unit_series(&x)?, &unit_series(&y)?)))
}

fn pearson(a: &Option<Vec<f64>>, b: &Option<Vec<f64>>) -> f64 {
    a.as_ref().zip(b.as_ref()).map_or(0., |(a, b)| {
        if a == b {
            1.
        } else {
            a.iter()
                .zip(b)
                .map(|(x, y)| x * y)
                .sum::<f64>()
                .clamp(-1., 1.)
        }
    })
}

fn unit_series(values: &[f64]) -> Result<Option<Vec<f64>>> {
    ensure!(
        values.iter().all(|x| x.is_finite()),
        "non-finite hourly return"
    );
    if values.windows(2).all(|w| w[0] == w[1]) {
        return Ok(None);
    }
    let scale = values.iter().map(|x| x.abs()).fold(0., f64::max);
    let mean = values.iter().map(|x| x / scale).sum::<f64>() / values.len() as f64;
    let centered: Vec<_> = values.iter().map(|x| x / scale - mean).collect();
    let norm = centered.iter().map(|x| x * x).sum::<f64>().sqrt();
    Ok((norm > 0.).then(|| centered.into_iter().map(|x| x / norm).collect()))
}

fn summarize(
    pairs: Vec<CorrelationPairInfo>,
    series: &[Option<Vec<f64>>],
    start_ms: i64,
    end_ms: i64,
    hourly_increments: usize,
    portfolio_weighted: bool,
    redundancy_threshold: f64,
) -> GlobalCorrelationReport {
    let n = pairs.len();
    let mut matrix = vec![vec![0.; n]; n];
    let mut comparisons = Vec::new();
    let h: f64 = pairs.iter().map(|p| p.weight.powi(2)).sum();
    let mut denom = h;
    for i in 0..n {
        matrix[i][i] = 1.;
        for j in i + 1..n {
            let corr = pearson(&series[i], &series[j]);
            matrix[i][j] = corr;
            matrix[j][i] = corr;
            denom += 2. * pairs[i].weight * pairs[j].weight * corr;
            comparisons.push(PairCorrelation {
                left: i,
                right: j,
                corr,
            });
        }
    }
    let average = |group: Option<bool>| {
        let (sum, n) = comparisons
            .iter()
            .filter(|r| {
                group.is_none_or(|same| {
                    (pairs[r.left].canonical_asset == pairs[r.right].canonical_asset) == same
                })
            })
            .fold((0., 0), |(s, n), r| (s + r.corr, n + 1));
        (n > 0).then(|| sum / n as f64)
    };
    let avg_pairwise_corr = average(None).unwrap_or(0.);
    let avg_same_asset_corr = average(Some(true));
    let avg_cross_asset_corr = average(Some(false));
    comparisons.sort_by(|a, b| {
        b.corr
            .total_cmp(&a.corr)
            .then_with(|| (a.left, a.right).cmp(&(b.left, b.right)))
    });
    let max_pairwise_corr = comparisons.first().cloned();
    let min_pairwise_corr = comparisons
        .last()
        .and_then(|last| comparisons.iter().find(|r| r.corr == last.corr))
        .cloned();
    comparisons.retain(|r| r.corr.abs() >= redundancy_threshold);
    GlobalCorrelationReport {
        orders_submitted: false,
        start_ms,
        end_ms,
        hourly_increments,
        portfolio_weighted,
        redundancy_threshold,
        pairs,
        matrix,
        effective_independent_bets: 1. / denom.max(1e-12),
        herfindahl_n: 1. / h,
        avg_pairwise_corr,
        avg_same_asset_corr,
        avg_cross_asset_corr,
        max_pairwise_corr,
        min_pairwise_corr,
        redundant_pairs: comparisons,
    }
}

impl GlobalCorrelationReport {
    pub fn json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn markdown(&self) -> Result<String> {
        let show = |x: Option<f64>| x.map_or_else(|| "—".into(), |v| format!("{v:.4}"));
        let mut s = format!("# Hourly MTM correlation\n\n{} aligned hourly increments · N_eff {:.4} · Herfindahl N {:.4}\n\nMean pairwise {:.4} · same asset {} · cross asset {}\n\n",self.hourly_increments,self.effective_independent_bets,self.herfindahl_n,self.avg_pairwise_corr,show(self.avg_same_asset_corr),show(self.avg_cross_asset_corr));
        s.push_str("| Pair | Route | Weight | Flat returns |\n|---:|---|---:|---|\n");
        for (i, p) in self.pairs.iter().enumerate() {
            writeln!(
                s,
                "| {} | {} {} → {} | {:.2}% | {} |",
                i + 1,
                p.canonical_asset,
                p.long_venue,
                p.short_venue,
                100. * p.weight,
                p.zero_variance
            )?;
        }
        s.push_str("\n## Correlation matrix\n\n| Pair |");
        for i in 1..=self.pairs.len() {
            write!(s, " {i} |")?;
        }
        write!(s, "\n|---:|{}\n", "---:|".repeat(self.pairs.len()))?;
        for (i, row) in self.matrix.iter().enumerate() {
            write!(s, "| {} |", i + 1)?;
            for v in row {
                write!(s, " {v:.4} |")?;
            }
            writeln!(s)?;
        }
        writeln!(s,"\n## High absolute correlation\n\nThreshold {:.2}. Negative values indicate offsetting returns.\n",self.redundancy_threshold)?;
        for r in &self.redundant_pairs {
            writeln!(
                s,
                "- Pairs {} and {} ({:.4})",
                r.left + 1,
                r.right + 1,
                r.corr
            )?;
        }
        if self.redundant_pairs.is_empty() {
            s.push_str("No flagged pairs.\n");
        }
        Ok(s)
    }
}

pub fn run_correlation(
    config: &Config,
    cfg: &CorrelationConfig,
    reports_dir: Option<&Path>,
) -> Result<GlobalCorrelationReport> {
    cfg.validate()?;
    ensure!(
        !cfg.archive_files.is_empty(),
        "at least one archive-file required"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let archives = load_basis_archives(config, &cfg.archive_files)?;
    let portfolio = cfg
        .portfolio_file
        .as_deref()
        .map(load_positions)
        .transpose()?;
    let report = evaluate_correlation(&archives, portfolio.as_deref(), cfg)?;
    if let Some(dir) = destination {
        let json = report.json()?;
        let md = report.markdown()?;
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("global_correlation.json"), json)?;
        fs::write(dir.join("global_correlation.md"), md)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_orthogonal_anticorrelated_and_flat() -> Result<()> {
        let make = |a: &[f64], b: &[f64]| -> Result<GlobalCorrelationReport> {
            let series = [unit_series(a)?, unit_series(b)?];
            let pairs = series
                .iter()
                .enumerate()
                .map(|(i, s)| CorrelationPairInfo {
                    canonical_asset: i.to_string(),
                    long_venue: "long".into(),
                    short_venue: "short".into(),
                    weight: 0.5,
                    notional_usd: 1.,
                    combined_net_apr_pct: 0.,
                    zero_variance: s.is_none(),
                })
                .collect();
            Ok(summarize(pairs, &series, 0, 4, 4, false, 0.75))
        };
        let a = [1., -1., 1., -1.];
        let same = make(&a, &a)?;
        assert_eq!(same.matrix[0][1], 1.);
        assert_eq!(same.effective_independent_bets, 1.);
        assert_eq!(same.redundant_pairs.len(), 1);
        let orthogonal = make(&a, &[1., 1., -1., -1.])?;
        assert_eq!(orthogonal.matrix[0][1], 0.);
        assert_eq!(orthogonal.effective_independent_bets, 2.);
        assert!(orthogonal.redundant_pairs.is_empty());
        let opposite = make(&a, &a.map(|v| -v))?;
        assert_eq!(opposite.matrix[0][1], -1.);
        assert_eq!(opposite.redundant_pairs.len(), 1);
        let flat = make(&a, &[1.; 4])?;
        assert_eq!(flat.matrix, vec![vec![1., 0.], vec![0., 1.]]);
        assert!(flat.pairs[1].zero_variance);
        Ok(())
    }
}
