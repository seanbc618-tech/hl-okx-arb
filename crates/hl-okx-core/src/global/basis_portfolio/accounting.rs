//! Fixed-position evaluation and portfolio MTM aggregation.
use super::{
    BasisPortfolioAllocation, BasisPortfolioConfig, BasisPortfolioDailyRow, BasisPortfolioExcluded,
    BasisPortfolioHourlyRow, BasisPortfolioReport, PairKey,
};
use crate::{
    global::{
        basis_carry::{evaluate_basis_carry, BasisCarryArchive, BasisCarryReport},
        portfolio::ExposureRow,
    },
    timeutil::DAY_MS,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet};

fn ratio(numerator: f64, denominator: f64) -> Option<f64> {
    (denominator > 1e-9)
        .then(|| numerator / denominator)
        .filter(|v| v.is_finite())
}
pub(super) fn calmar(apr: f64, dd_bps: f64) -> Option<f64> {
    ratio(apr * 100., dd_bps)
}

#[derive(Default)]
pub(super) struct Exposure {
    allocated: f64,
    pub(super) mismatch_used_usd: f64,
    assets: BTreeMap<String, f64>,
    venues: BTreeMap<String, f64>,
    longs: BTreeMap<String, f64>,
    shorts: BTreeMap<String, f64>,
}
impl Exposure {
    pub(super) fn remaining(
        &self,
        key: &PairKey,
        cfg: &BasisPortfolioConfig,
        count: usize,
    ) -> (f64, Vec<&'static str>) {
        let budget = |pct, used: &BTreeMap<String, f64>, key: &str| {
            cfg.capital_usd * (pct / 100.) - used.get(key).copied().unwrap_or_default()
        };
        let capital = cfg.capital_usd - self.allocated;
        let asset = budget(cfg.max_per_asset_pct, &self.assets, &key.canonical_asset);
        let split = cfg.split();
        let long = budget(
            cfg.max_long_venue_pct.unwrap_or(cfg.max_per_venue_pct),
            if split { &self.longs } else { &self.venues },
            &key.long_venue,
        );
        let short = budget(
            cfg.max_short_venue_pct.unwrap_or(cfg.max_per_venue_pct),
            if split { &self.shorts } else { &self.venues },
            &key.short_venue,
        );
        let pair = cfg.capital_usd * (cfg.max_per_pair_pct.unwrap_or(100.) / 100.);
        let reasons = [
            (pair <= 0., "pair_cap_reached"),
            (count >= cfg.max_pairs, "max_pairs_reached"),
            (capital <= 1e-6, "capital_exhausted"),
            (asset <= 1e-6, "asset_cap_reached"),
            (!split && long.min(short) <= 1e-6, "venue_cap_reached"),
            (split && long <= 1e-6, "long_venue_cap_reached"),
            (split && short <= 1e-6, "short_venue_cap_reached"),
        ]
        .into_iter()
        .filter_map(|(yes, reason)| yes.then_some(reason))
        .collect();
        (capital.min(asset).min(long).min(short).min(pair), reasons)
    }

    pub(super) fn add(&mut self, key: &PairKey, amount: f64) {
        self.allocated += amount;
        *self.assets.entry(key.canonical_asset.clone()).or_default() += amount;
        *self.longs.entry(key.long_venue.clone()).or_default() += amount;
        *self.shorts.entry(key.short_venue.clone()).or_default() += amount;
        for venue in [&key.long_venue, &key.short_venue] {
            *self.venues.entry(venue.clone()).or_default() += amount;
        }
    }
}

pub(super) fn allocation(key: PairKey, r: &BasisCarryReport) -> BasisPortfolioAllocation {
    BasisPortfolioAllocation {
        hourly_vol_bps: None,
        long_symbol: r.long_symbol.clone(),
        short_symbol: r.short_symbol.clone(),
        canonical_asset: key.canonical_asset,
        long_venue: key.long_venue,
        short_venue: key.short_venue,
        notional_usd: r.notional_usd,
        combined_net_apr_pct: r.combined_net_apr_pct,
        funding_net_apr_pct: r.funding_net_apr_pct,
        combined_max_dd_bps: r.combined_max_dd_bps,
        combined_calmar_ratio: calmar(r.combined_net_apr_pct, r.combined_max_dd_bps),
        funding_gross_usd: r.funding_gross_usd,
        basis_pnl_usd: r.basis_pnl_usd,
        round_trip_cost_usd: r.round_trip_cost_usd,
        combined_net_usd: r.combined_net_usd,
    }
}

#[derive(Default)]
pub(crate) struct PortfolioFeeTiming {
    pub removed_usd: f64,
    pub terminal_usd: f64,
    pub boundary_ms: Option<i64>,
    scheduled: Option<BTreeMap<i64, ScheduledBasisFees>>,
}

#[derive(Default)]
pub(crate) struct PairTurnoverFees {
    pub upfront_usd: f64,
    pub terminal_usd: f64,
}

pub(crate) fn evaluate_fixed_basis_portfolio(
    pairs: &[(BasisCarryArchive, f64, Option<PairTurnoverFees>)],
    cfg: &BasisPortfolioConfig,
    mut timing: PortfolioFeeTiming,
) -> Result<BasisPortfolioReport> {
    let mut exposure = Exposure::default();
    let mut allocations = Vec::new();
    let mut curves = Vec::new();
    for (archive, amount, fees) in pairs {
        let key = PairKey::new(archive);
        let r = evaluate_basis_carry(archive, &cfg.eval(*amount)).with_context(|| {
            format!(
                "evaluate OOS {} {} → {}",
                key.canonical_asset, key.long_venue, key.short_venue
            )
        })?;
        exposure.add(&key, *amount);
        let mut row = allocation(key, &r);
        if let Some(fees) = fees {
            timing.terminal_usd += fees.terminal_usd;
            row.round_trip_cost_usd = fees.upfront_usd + fees.terminal_usd;
            row.combined_net_usd =
                row.funding_gross_usd + row.basis_pnl_usd - row.round_trip_cost_usd;
            row.combined_net_apr_pct =
                row.combined_net_usd / amount * 100. * (365. / r.actual_span_days);
            row.funding_net_apr_pct = (row.funding_gross_usd - row.round_trip_cost_usd) / amount
                * 100.
                * (365. / r.actual_span_days);
            let peak = r
                .hourly_curve
                .iter()
                .map(|p| p.combined_net_usd)
                .fold(-r.round_trip_cost_usd, f64::max);
            let terminal_dd = (peak - r.combined_net_usd + fees.terminal_usd) / amount * 10_000.;
            row.combined_max_dd_bps = row.combined_max_dd_bps.max(terminal_dd);
            row.combined_calmar_ratio = calmar(row.combined_net_apr_pct, row.combined_max_dd_bps);
        }
        allocations.push(row);
        curves.push(r);
    }
    summarize(cfg, exposure, allocations, &curves, Vec::new(), timing)
}

#[derive(Clone, Copy, Default)]
pub(in crate::global) struct ScheduledBasisFees {
    pub before_mark_usd: f64,
    pub after_mark_usd: f64,
}

/// Aggregate already evaluated slices with actual turnover charged on its event hour.
pub(in crate::global) fn summarize_timed_basis(
    cfg: &BasisPortfolioConfig,
    curves: &[BasisCarryReport],
    boundary_ms: i64,
    scheduled: BTreeMap<i64, ScheduledBasisFees>,
) -> Result<BasisPortfolioReport> {
    let mut exposure = Exposure::default();
    let allocations = curves
        .iter()
        .map(|r| {
            let key = PairKey {
                canonical_asset: r.canonical_asset.clone(),
                long_venue: r.long_venue.clone(),
                short_venue: r.short_venue.clone(),
            };
            exposure.add(&key, r.notional_usd);
            let mut row = allocation(key, r);
            row.round_trip_cost_usd = 0.;
            row.combined_net_usd = row.funding_gross_usd + row.basis_pnl_usd;
            row
        })
        .collect();
    summarize(
        cfg,
        exposure,
        allocations,
        curves,
        Vec::new(),
        PortfolioFeeTiming {
            removed_usd: scheduled
                .values()
                .map(|fee| fee.before_mark_usd + fee.after_mark_usd)
                .sum(),
            terminal_usd: 0.,
            boundary_ms: Some(boundary_ms),
            scheduled: Some(scheduled),
        },
    )
}

pub(super) fn summarize(
    cfg: &BasisPortfolioConfig,
    exposure: Exposure,
    allocations: Vec<BasisPortfolioAllocation>,
    curves: &[BasisCarryReport],
    excluded: Vec<BasisPortfolioExcluded>,
    timing: PortfolioFeeTiming,
) -> Result<BasisPortfolioReport> {
    let capital = cfg.capital_usd;
    let cost = allocations
        .iter()
        .map(|a| a.round_trip_cost_usd)
        .sum::<f64>()
        + timing.removed_usd;
    let upfront = cost - timing.terminal_usd;
    let mut timestamps: BTreeSet<_> = curves
        .iter()
        .flat_map(|r| r.hourly_curve.iter().map(|p| p.ts_ms))
        .collect();
    if let Some(schedule) = &timing.scheduled {
        timestamps.extend(schedule.keys().copied());
        timestamps.extend(timing.boundary_ms);
    } else if timestamps.is_empty() && cost > 0. {
        timestamps.extend(timing.boundary_ms);
    }
    let terminal_ts = timestamps.last().copied();
    let mut cursors: Vec<_> = curves
        .iter()
        .map(|r| r.hourly_curve.iter().peekable())
        .collect();
    let mut marks = vec![(0., 0.); curves.len()];
    let mut hourly = Vec::with_capacity(timestamps.len());
    let mut daily_marks = BTreeMap::new();
    let mut paid = 0.;
    let mut peak = if timing.scheduled.is_some() {
        0.
    } else {
        -upfront
    };
    let mut dd: f64 = 0.;
    for ts in timestamps {
        for (cursor, mark) in cursors.iter_mut().zip(&mut marks) {
            if let Some(p) = cursor.next_if(|p| p.ts_ms == ts) {
                *mark = (p.cum_funding_usd, p.unrealized_basis_usd);
            }
        }
        let funding: f64 = marks.iter().map(|m| m.0).sum();
        let basis: f64 = marks.iter().map(|m| m.1).sum();
        let fees = if let Some(schedule) = &timing.scheduled {
            let fee = schedule.get(&ts).copied().unwrap_or_default();
            paid += fee.before_mark_usd;
            let marked = funding + basis - paid;
            peak = peak.max(marked);
            dd = dd.max(peak - marked);
            paid += fee.after_mark_usd;
            if Some(ts) == terminal_ts {
                cost
            } else {
                paid
            }
        } else if Some(ts) == terminal_ts {
            cost
        } else {
            upfront
        };
        let net = funding + basis - fees;
        ensure!(
            [funding, basis, net].into_iter().all(f64::is_finite),
            "portfolio MTM overflow"
        );
        if Some(ts) == terminal_ts && timing.terminal_usd > 0. {
            peak = peak.max(funding + basis - upfront);
        }
        peak = peak.max(net);
        dd = dd.max(peak - net);
        let row = BasisPortfolioHourlyRow {
            ts_ms: ts,
            cumulative_funding_usd: funding,
            cumulative_basis_usd: basis,
            cumulative_net_usd: net,
        };
        daily_marks.insert(ts.div_euclid(DAY_MS), row);
        hourly.push(row);
    }
    let pct = |usd: f64| usd / capital * 100.;
    let mut daily = Vec::new();
    let mut prior = 0.;
    if let (Some((&first, &initial)), Some(&last)) = (
        daily_marks.first_key_value(),
        daily_marks.keys().next_back(),
    ) {
        let mut mark = initial;
        for day in first..=last {
            if let Some(row) = daily_marks.get(&day) {
                mark = *row;
            }
            let date =
                DateTime::<Utc>::from_timestamp_millis(day * DAY_MS).context("invalid UTC day")?;
            daily.push(BasisPortfolioDailyRow {
                utc_date: date.format("%Y-%m-%d").to_string(),
                daily_net_change_usd: mark.cumulative_net_usd - prior,
                cumulative_funding_usd: mark.cumulative_funding_usd,
                cumulative_basis_usd: mark.cumulative_basis_usd,
                cumulative_net_usd: mark.cumulative_net_usd,
                cumulative_net_pct: pct(mark.cumulative_net_usd),
            });
            prior = mark.cumulative_net_usd;
        }
    }
    let start = hourly.first().map(|r| r.ts_ms);
    let end = hourly.last().map(|r| r.ts_ms);
    let span = start
        .zip(end)
        .map_or(0., |(a, b)| (b - a) as f64 / DAY_MS as f64);
    let (funding, basis, net) = hourly.last().map_or((0., 0., 0.), |r| {
        (
            r.cumulative_funding_usd,
            r.cumulative_basis_usd,
            r.cumulative_net_usd,
        )
    });
    let apr = if span > 0. {
        pct(net) * (365. / span)
    } else {
        0.
    };
    let dd_bps = dd / capital * 10_000.;
    let weighted = allocations
        .iter()
        .map(|a| a.notional_usd / capital * a.combined_max_dd_bps)
        .sum::<f64>();
    let idle = capital - exposure.allocated;
    let pair_total =
        allocations.iter().map(|a| a.combined_net_usd).sum::<f64>() - timing.removed_usd;
    let tolerance = 1e-6_f64.max(1e-12 * (funding.abs() + basis.abs() + cost.abs()));
    ensure!(
        (net - pair_total).abs() <= tolerance
            && daily.last().is_none_or(|r| r.cumulative_net_usd == net)
            && (exposure.allocated + idle - capital).abs() <= capital * f64::EPSILON,
        "basis portfolio conservation failed"
    );
    ensure!(
        [apr, dd_bps, weighted].into_iter().all(f64::is_finite)
            && daily
                .iter()
                .all(|r| r.daily_net_change_usd.is_finite() && r.cumulative_net_pct.is_finite()),
        "basis portfolio metrics overflow"
    );
    let to_rows = |map: BTreeMap<String, f64>| {
        map.into_iter()
            .map(|(key, usd)| {
                (
                    key,
                    ExposureRow {
                        usd,
                        pct_of_capital: pct(usd),
                    },
                )
            })
            .collect()
    };
    Ok(BasisPortfolioReport{report_dir:None,csv_path:None,orders_submitted:false,config:cfg.clone(),capital_usd:capital,
        quote_mismatch_notional_usd:None,quote_mismatch_pct_of_capital:None,
        allocated_capital_usd:exposure.allocated,idle_capital_usd:idle,utilization_pct:pct(exposure.allocated),
        held_start_ms:start,held_end_ms:end,actual_span_days:span,total_funding_gross_usd:funding,total_basis_pnl_usd:basis,
        total_round_trip_cost_usd:cost,total_combined_net_usd:net,portfolio_combined_net_return_pct:pct(net),portfolio_combined_net_apr_pct:apr,
        portfolio_combined_max_dd_usd:dd,portfolio_combined_max_dd_bps:dd_bps,weighted_pair_dd_bps:weighted,
        diversification_ratio:ratio(weighted,dd_bps),daily_mtm_sharpe_ann:sharpe(&daily,capital),portfolio_combined_calmar:calmar(apr,dd_bps),
        asset_exposure:to_rows(exposure.assets),venue_exposure:to_rows(exposure.venues),long_venue_exposure:to_rows(exposure.longs),
        short_venue_exposure:to_rows(exposure.shorts),allocations,hourly_curve:hourly,daily_curve:daily,excluded,
        return_scope:"Offline portfolio of unit-matched hourly basis MTM and settled funding, net of upfront round-trip fees and slippage. Missing marks carry forward; final pair marks are retained. Excludes intrabar liquidation and borrow costs."})
}

fn sharpe(daily: &[BasisPortfolioDailyRow], capital: f64) -> Option<f64> {
    if daily.len() < 2 {
        return None;
    }
    let returns = || daily.iter().map(|r| r.daily_net_change_usd / capital);
    let n = daily.len() as f64;
    let mean = returns().sum::<f64>() / n;
    let sd = (returns().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.)).sqrt();
    let ratio = mean / sd * 365_f64.sqrt();
    (sd > 0. && ratio.is_finite()).then_some(ratio)
}
