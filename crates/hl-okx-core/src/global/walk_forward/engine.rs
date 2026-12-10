//! Causal fold construction, execution, and turnover accounting.
use super::{WalkForwardConfig, WalkForwardFold, WalkForwardPairOos, WalkForwardReport};
use crate::global::{
    basis_carry::{candles, evaluate_basis_carry_with_entry, BasisCarryArchive},
    basis_portfolio::{
        allocate_basis_portfolio, ensure_not_banned, evaluate_fixed_basis_portfolio,
        summarize_timed_basis, BasisPortfolioReport, PairTurnoverFees, PortfolioFeeTiming,
        ScheduledBasisFees,
    },
};
use crate::timeutil::{DAY_MS, HOUR_MS};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn key(a: &BasisCarryArchive) -> (String, &str, &str) {
    (
        a.carry.canonical_asset.to_ascii_uppercase(),
        &a.carry.long_venue,
        &a.carry.short_venue,
    )
}

pub(super) fn slice(a: &BasisCarryArchive, start: i64, end: i64, days: u32) -> BasisCarryArchive {
    let window = start.max(a.carry.start_ms)..end.min(a.carry.end_ms);
    let mut carry = a.carry.clone();
    carry.start_ms = start;
    carry.end_ms = end;
    carry.days = days;
    carry.long_funding.retain(|p| window.contains(&p.ts_ms));
    carry.short_funding.retain(|p| window.contains(&p.ts_ms));
    BasisCarryArchive {
        carry,
        long_candles: a
            .long_candles
            .iter()
            .copied()
            .filter(|p| window.contains(&p.ts_ms))
            .collect(),
        short_candles: a
            .short_candles
            .iter()
            .copied()
            .filter(|p| window.contains(&p.ts_ms))
            .collect(),
    }
}

type PairKey = (String, String, String);

#[derive(Default)]
pub(super) struct Turnover {
    pub(super) previous: BTreeMap<PairKey, (f64, f64)>,
    pub(super) final_fold: bool,
}

impl Turnover {
    fn rebalance(
        &mut self,
        target: BTreeMap<PairKey, (f64, f64)>,
    ) -> (BTreeMap<PairKey, PairTurnoverFees>, f64, f64) {
        let mut fees = BTreeMap::new();
        let mut removed = 0.;
        let mut volume = 0.;
        for (key, &(amount, rate)) in &target {
            let (old, old_rate) = self.previous.get(key).copied().unwrap_or_default();
            let added = (amount - old).max(0.);
            let reduced = (old - amount).max(0.);
            let terminal = if self.final_fold { amount } else { 0. };
            volume += added + reduced + terminal;
            fees.insert(
                key.clone(),
                PairTurnoverFees {
                    upfront_usd: added * rate + reduced * old_rate,
                    terminal_usd: terminal * rate,
                },
            );
        }
        for (key, &(amount, rate)) in &self.previous {
            if !target.contains_key(key) {
                removed += amount * rate;
                volume += amount;
            }
        }
        self.previous = target;
        (fees, removed, volume)
    }
}

/// Simulate retained and incremental notional separately. Only increments have an entry gate.
fn gated_oos(
    unseen: &[(BasisCarryArchive, f64, Option<PairTurnoverFees>)],
    selected: &BasisPortfolioReport,
    start: i64,
    cfg: &WalkForwardConfig,
    turnover: &mut Turnover,
) -> Result<(BasisPortfolioReport, Vec<WalkForwardPairOos>, f64, usize)> {
    let mut curves = Vec::new();
    let mut schedule = BTreeMap::<i64, ScheduledBasisFees>::new();
    let mut active = BTreeMap::new();
    let mut results = Vec::new();
    let mut skipped = 0;
    let mut volume = 0.;
    let mut weighted_dd = 0.;
    let capital = cfg.portfolio.capital_usd;
    let days = f64::from(cfg.test_days);
    for ((archive, amount, _), train) in unseen.iter().zip(&selected.allocations) {
        let (asset, long, short) = key(archive);
        let pair = (asset, long.into(), short.into());
        let (old, old_rate) = turnover.previous.remove(&pair).unwrap_or_default();
        let rate = archive
            .carry
            .round_trip_cost_bps(cfg.portfolio.extra_slip_bps)
            / 2.
            / 10_000.;
        let kept = old.min(*amount);
        let added = amount - kept;
        let reduced = old - kept;
        let mut pair_curves = Vec::new();
        let mut fees = BTreeMap::<i64, ScheduledBasisFees>::new();
        let mut added_entry_ts_ms = None;
        let mut executed = kept;
        if reduced > 0. {
            fees.entry(start).or_default().before_mark_usd += reduced * old_rate;
            volume += reduced;
        }
        for (notional, minimum) in [(kept, None), (added, cfg.min_entry_basis_bps)] {
            if notional <= 0. {
                continue;
            }
            let report =
                evaluate_basis_carry_with_entry(archive, &cfg.portfolio.eval(notional), minimum)?;
            if let Some(timing) = &report.entry_timing {
                let Some(entry) = timing.entry_ts_ms else {
                    skipped += 1;
                    continue;
                };
                added_entry_ts_ms = Some(entry);
                executed += notional;
                volume += notional;
                fees.entry(entry).or_default().before_mark_usd += notional * rate;
            }
            if !cfg.carry_over || turnover.final_fold {
                fees.entry(report.held_end_ms).or_default().after_mark_usd += notional * rate;
                volume += notional;
            }
            pair_curves.push(report);
        }
        if cfg.carry_over && !turnover.final_fold && executed > 0. {
            active.insert(pair, (executed, rate));
        }
        let pair_report = summarize_timed_basis(&cfg.portfolio, &pair_curves, start, fees.clone())?;
        for (ts, pair_fee) in fees {
            let fee = schedule.entry(ts).or_default();
            fee.before_mark_usd += pair_fee.before_mark_usd;
            fee.after_mark_usd += pair_fee.after_mark_usd;
        }
        let scale = capital / amount;
        weighted_dd += pair_report.portfolio_combined_max_dd_bps;
        results.push(WalkForwardPairOos {
            canonical_asset: train.canonical_asset.clone(),
            long_venue: train.long_venue.clone(),
            short_venue: train.short_venue.clone(),
            notional_usd: *amount,
            train_net_apr_pct: train.combined_net_apr_pct,
            train_hourly_vol_bps: train.hourly_vol_bps,
            oos_net_apr_pct: pair_report.portfolio_combined_net_return_pct * scale * (365. / days),
            oos_net_usd: pair_report.total_combined_net_usd,
            oos_max_dd_bps: pair_report.portfolio_combined_max_dd_bps * scale,
            positive: pair_report.total_combined_net_usd > 0.,
            active_notional_usd: Some(executed),
            added_entry_ts_ms,
        });
        curves.extend(pair_curves);
    }
    let removed_fees = turnover
        .previous
        .values()
        .map(|&(amount, rate)| {
            volume += amount;
            amount * rate
        })
        .sum::<f64>();
    weighted_dd += removed_fees / capital * 10_000.;
    schedule.entry(start).or_default().before_mark_usd += removed_fees;
    turnover.previous = active;
    let mut report = summarize_timed_basis(&cfg.portfolio, &curves, start, schedule)?;
    report.diversification_ratio = (report.portfolio_combined_max_dd_bps > 1e-9)
        .then(|| weighted_dd / report.portfolio_combined_max_dd_bps);
    Ok((report, results, volume, skipped))
}

pub(super) fn fold(
    archives: &BTreeMap<(String, &str, &str), &BasisCarryArchive>,
    start: i64,
    train_end: i64,
    test_end: i64,
    index: usize,
    cfg: &WalkForwardConfig,
    turnover: &mut Turnover,
) -> Result<WalkForwardFold> {
    let train_slices: Vec<_> = archives
        .values()
        .map(|a| slice(a, start, train_end, cfg.train_days))
        .collect();
    let selected =
        allocate_basis_portfolio(&train_slices, &cfg.portfolio).context("training selection")?;
    let mut unseen = Vec::with_capacity(selected.allocations.len());
    let mut target = BTreeMap::new();
    for a in &selected.allocations {
        let pair = (
            a.canonical_asset.clone(),
            a.long_venue.as_str(),
            a.short_venue.as_str(),
        );
        let original = archives
            .get(&pair)
            .context("missing selected source archive")?;
        if cfg.carry_over {
            target.insert(
                (pair.0, pair.1.into(), pair.2.into()),
                (
                    a.notional_usd,
                    original
                        .carry
                        .round_trip_cost_bps(cfg.portfolio.extra_slip_bps)
                        / 2.
                        / 10_000.,
                ),
            );
        }
        unseen.push((
            slice(original, train_end, test_end, cfg.test_days),
            a.notional_usd,
            None,
        ));
    }
    let (oos, pair_results, volume, skipped) = if cfg.min_entry_basis_bps.is_some() {
        let (report, results, volume, skipped) =
            gated_oos(&unseen, &selected, train_end, cfg, turnover)?;
        (report, results, volume, Some(skipped))
    } else {
        let mut timing = PortfolioFeeTiming::default();
        let mut volume = 2. * selected.allocated_capital_usd;
        if cfg.carry_over {
            let (mut fees, removed, actual_volume) = turnover.rebalance(target);
            volume = actual_volume;
            timing.removed_usd = removed;
            timing.boundary_ms = Some(train_end);
            for (archive, _, cost) in &mut unseen {
                let (a, l, s) = key(archive);
                *cost = Some(
                    fees.remove(&(a, l.into(), s.into()))
                        .context("missing selected turnover costs")?,
                );
            }
        }
        let oos = evaluate_fixed_basis_portfolio(&unseen, &cfg.portfolio, timing)?;
        let pair_results = selected
            .allocations
            .iter()
            .zip(&oos.allocations)
            .map(|(train, test)| WalkForwardPairOos {
                canonical_asset: train.canonical_asset.clone(),
                long_venue: train.long_venue.clone(),
                short_venue: train.short_venue.clone(),
                notional_usd: train.notional_usd,
                train_net_apr_pct: train.combined_net_apr_pct,
                train_hourly_vol_bps: train.hourly_vol_bps,
                oos_net_apr_pct: test.combined_net_apr_pct,
                oos_net_usd: test.combined_net_usd,
                oos_max_dd_bps: test.combined_max_dd_bps,
                positive: test.combined_net_usd > 0.,
                active_notional_usd: None,
                added_entry_ts_ms: None,
            })
            .collect();
        (oos, pair_results, volume, None)
    };
    let oos_apr = if skipped.is_none() && oos.actual_span_days > 0. {
        oos.portfolio_combined_net_apr_pct
    } else {
        oos.portfolio_combined_net_return_pct * (365. / f64::from(cfg.test_days))
    };
    Ok(WalkForwardFold {
        fold_index: index,
        train_start_ms: start,
        train_end_ms: train_end,
        test_start_ms: train_end,
        test_end_ms: test_end,
        selected_pairs: selected.allocations.len(),
        allocated_capital_usd: skipped.map_or(selected.allocated_capital_usd, |_| {
            oos.allocated_capital_usd
        }),
        train_net_apr_pct: selected.portfolio_combined_net_apr_pct,
        train_max_dd_bps: selected.portfolio_combined_max_dd_bps,
        oos_funding_gross_usd: oos.total_funding_gross_usd,
        oos_basis_pnl_usd: oos.total_basis_pnl_usd,
        oos_round_trip_cost_usd: oos.total_round_trip_cost_usd,
        oos_combined_net_usd: oos.total_combined_net_usd,
        oos_net_return_pct: oos.portfolio_combined_net_return_pct,
        oos_net_apr_pct: oos_apr,
        turnover_notional_usd: volume,
        oos_max_dd_bps: oos.portfolio_combined_max_dd_bps,
        oos_diversification_ratio: oos.diversification_ratio,
        pair_results,
        entry_basis_skipped_pairs: skipped,
    })
}

pub fn run_walk_forward_eval(
    archives: &[BasisCarryArchive],
    cfg: &WalkForwardConfig,
) -> Result<WalkForwardReport> {
    cfg.validate()?;
    let mut indexed = BTreeMap::new();
    let mut common: Option<BTreeSet<i64>> = None;
    for a in archives {
        ensure_not_banned(a, None)?;
        a.carry.validate()?;
        let k = key(a);
        ensure!(
            indexed.insert(k, a).is_none(),
            "duplicate basis walk-forward pair"
        );
        // Only timestamps define scheduling. Price and funding values never enter training outside its slice.
        let long = candles(&a.long_candles, a.carry.start_ms, a.carry.end_ms)?;
        let short = candles(&a.short_candles, a.carry.start_ms, a.carry.end_ms)?;
        if let Some(times) = &mut common {
            times.retain(|ts| long.contains_key(ts) && short.contains_key(ts));
        } else {
            common = Some(
                long.keys()
                    .copied()
                    .filter(|ts| short.contains_key(ts))
                    .collect(),
            );
        }
    }
    let common = common.context("no basis archives")?;
    let start = *common.first().context("no common UTC hourly closes")?;
    let last = *common.last().context("no common UTC hourly closes")?;
    // A close at the final sampled hour is usable in a half-open window.
    let end = last + HOUR_MS;
    let train = i64::from(cfg.train_days) * DAY_MS;
    let test = i64::from(cfg.test_days) * DAY_MS;
    let step = i64::from(cfg.step_days) * DAY_MS;
    ensure!(
        train + test <= end - start,
        "common UTC span is shorter than train-days + test-days"
    );
    let mut folds = Vec::new();
    let mut cursor = start;
    let mut turnover = Turnover::default();
    while cursor + train + test <= end {
        let index = folds.len() + 1;
        turnover.final_fold = cursor + train + test + step > end;
        folds.push(
            fold(
                &indexed,
                cursor,
                cursor + train,
                cursor + train + test,
                index,
                cfg,
                &mut turnover,
            )
            .with_context(|| format!("walk-forward fold {index}"))?,
        );
        cursor += step;
    }
    let n = folds.len();
    let positive = folds.iter().filter(|f| f.oos_combined_net_usd > 0.).count();
    let pair_count = folds.iter().map(|f| f.pair_results.len()).sum::<usize>();
    let pair_hits = folds
        .iter()
        .flat_map(|f| &f.pair_results)
        .filter(|p| p.positive)
        .count();
    let sum = |metric: fn(&WalkForwardFold) -> f64| folds.iter().map(metric).sum::<f64>();
    let volume = sum(|f| f.turnover_notional_usd);
    let avg_turnover = volume / n as f64 / cfg.portfolio.capital_usd * 100.;
    let gross = sum(|f| f.oos_funding_gross_usd);
    let basis = sum(|f| f.oos_basis_pnl_usd);
    let cost = sum(|f| f.oos_round_trip_cost_usd);
    let net = sum(|f| f.oos_combined_net_usd);
    let capital = cfg.portfolio.capital_usd;
    let total_ret = net / capital * 100.;
    let span = n as f64 * f64::from(cfg.test_days);
    let annual = total_ret * (365. / span);
    let decay = (sum(|f| f.train_net_apr_pct) - sum(|f| f.oos_net_apr_pct)) / n as f64;
    let utilization = folds
        .iter()
        .map(|f| f.allocated_capital_usd / capital * 100.)
        .sum::<f64>()
        / n as f64;
    let tolerance = 1e-6_f64.max(1e-12 * (gross.abs() + basis.abs() + cost.abs()));
    ensure!(
        (net - (gross + basis - cost)).abs() <= tolerance,
        "walk-forward OOS accounting did not reconcile"
    );
    ensure!(
        [
            gross,
            basis,
            cost,
            net,
            annual,
            decay,
            utilization,
            volume,
            avg_turnover
        ]
        .into_iter()
        .all(f64::is_finite),
        "walk-forward accounting overflow"
    );
    Ok(WalkForwardReport {
        report_dir: None,
        csv_path: None,
        orders_submitted: false,
        config: cfg.clone(),
        common_start_ms: start,
        common_end_ms: end,
        folds_evaluated: n,
        positive_oos_folds: positive,
        fold_hit_rate_pct: positive as f64 / n as f64 * 100.,
        total_oos_funding_gross_usd: gross,
        total_oos_basis_pnl_usd: basis,
        total_oos_round_trip_cost_usd: cost,
        total_oos_combined_net_usd: net,
        oos_total_return_pct: total_ret,
        oos_span_days: span,
        oos_annualized_apr_pct: annual,
        worst_fold_oos_dd_bps: folds.iter().map(|f| f.oos_max_dd_bps).fold(0., f64::max),
        avg_fold_utilization_pct: utilization,
        pair_oos_hit_rate_pct: (pair_count > 0)
            .then(|| pair_hits as f64 / pair_count as f64 * 100.),
        train_vs_oos_apr_decay_pct: decay,
        entry_basis_skipped_pairs: cfg.min_entry_basis_bps.map(|_| {
            folds
                .iter()
                .filter_map(|f| f.entry_basis_skipped_pairs)
                .sum()
        }),
        folds,
        total_turnover_notional_usd: volume,
        avg_fold_turnover_pct: avg_turnover,
        return_scope: if cfg.min_entry_basis_bps.is_some() {
            "Strict zero-lookahead OOS replay. New notional enters only at an eligible completed close; turnover costs are charged when incurred. Basis marks and funding remain fold-local. Excludes intrabar liquidation and borrow costs."
        } else if cfg.carry_over {
            "Strict zero-lookahead OOS replay. Fees and slippage apply to one-way notional changes, including opening and final liquidation. Basis marks and funding remain fold-local. Excludes intrabar liquidation and borrow costs."
        } else {
            "Strict zero-lookahead rolling out-of-sample walk-forward evaluation on unseen hourly closes and settled funding. Each test fold deducts full round-trip fees and extra slippage (conservative turnover assumption). Excludes intrabar liquidation and borrow costs."
        },
    })
}
