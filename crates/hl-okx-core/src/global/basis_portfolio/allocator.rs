//! Candidate selection and capped capital allocation.
use super::{
    accounting::{allocation, calmar, summarize, Exposure},
    ensure_not_banned, BasisPortfolioConfig, BasisPortfolioExcluded, BasisPortfolioReport, PairKey,
    PortfolioFeeTiming, RankBy, WeightMode,
};
use crate::{
    global::{
        basis_carry::{evaluate_basis_carry, BasisCarryArchive, BasisCarryReport},
        carry::daily_net_funding,
        correlation, model,
        regime::{classify_archive_regime, RegimeConfig},
    },
    timeutil::HOUR_MS,
};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

/// Minimum hourly return volatility, equivalent to 0.01 bps.
const VOL_FLOOR: f64 = 1e-6;

fn daily_funding_persistence(a: &BasisCarryArchive) -> Result<Option<f64>> {
    let buckets = daily_net_funding(&a.carry)?;
    Ok((!buckets.is_empty())
        .then(|| 100. * buckets.iter().filter(|v| **v > 0.).count() as f64 / buckets.len() as f64))
}

fn hourly_volatility(report: &BasisCarryReport) -> Result<f64> {
    let (mut n, mut mean, mut m2) = (0_u64, 0., 0.);
    for w in report.hourly_curve.windows(2) {
        if w[1].ts_ms.checked_sub(w[0].ts_ms) != Some(HOUR_MS) {
            continue;
        }
        let x = (w[1].combined_net_usd - w[0].combined_net_usd) / report.notional_usd;
        n += 1;
        let delta = x - mean;
        mean += delta / n as f64;
        m2 += delta * (x - mean);
    }
    ensure!(
        mean.is_finite() && m2.is_finite(),
        "hourly volatility overflow"
    );
    Ok(if n < 2 {
        0.
    } else {
        (m2.max(0.) / (n - 1) as f64).sqrt()
    })
}

/// Grow all active positions at their fixed inverse-vol rates until the first
/// shared constraint binds, then freeze its members and redistribute the rest.
fn water_fill(pairs: &[(&PairKey, f64, bool)], cfg: &BasisPortfolioConfig) -> Vec<f64> {
    type Group<'a> = (u8, &'a str);
    let mut groups = BTreeMap::<Group<'_>, (f64, Vec<usize>)>::new();
    let mut limits = Vec::new();
    for (i, (k, _, mismatched)) in pairs.iter().enumerate() {
        let split = cfg.split();
        for (kind, name, pct) in [
            (0, "", 100.),
            (1, k.canonical_asset.as_str(), cfg.max_per_asset_pct),
            (
                2,
                k.long_venue.as_str(),
                cfg.max_long_venue_pct.unwrap_or(cfg.max_per_venue_pct),
            ),
            (
                if split { 3 } else { 2 },
                k.short_venue.as_str(),
                cfg.max_short_venue_pct.unwrap_or(cfg.max_per_venue_pct),
            ),
        ] {
            groups
                .entry((kind, name))
                .or_insert_with(|| (pct, Vec::new()))
                .1
                .push(i);
        }
        if let Some(pct) = cfg.max_quote_mismatch_pct.filter(|_| *mismatched) {
            groups
                .entry((4, ""))
                .or_insert_with(|| (pct, Vec::new()))
                .1
                .push(i);
        }
        limits.push((cfg.max_per_pair_pct.unwrap_or(100.), vec![i]));
    }
    limits.extend(groups.into_values());
    let weights: Vec<_> = pairs
        .iter()
        .map(|(_, vol, _)| 1. / vol.max(VOL_FLOOR))
        .collect();
    let mut amounts = vec![0.; pairs.len()];
    let mut active = vec![true; pairs.len()];
    for _ in 0..pairs.len() {
        let times: Vec<_> = limits
            .iter()
            .map(|(pct, members)| {
                let used = members.iter().map(|i| amounts[*i]).sum::<f64>();
                let growth = members
                    .iter()
                    .filter(|i| active[**i])
                    .map(|i| weights[*i])
                    .sum::<f64>();
                if growth > 0. {
                    ((cfg.capital_usd * (*pct / 100.) - used).max(0.)) / growth
                } else {
                    f64::INFINITY
                }
            })
            .collect();
        let step = times.iter().copied().fold(f64::INFINITY, f64::min);
        if !step.is_finite() {
            break;
        }
        for (i, amount) in amounts.iter_mut().enumerate() {
            if active[i] {
                *amount += step * weights[i];
            }
        }
        for ((_, members), time) in limits.iter().zip(times) {
            if time == step {
                for &i in members {
                    active[i] = false;
                }
            }
        }
    }
    amounts
}

pub fn allocate_basis_portfolio(
    archives: &[BasisCarryArchive],
    cfg: &BasisPortfolioConfig,
) -> Result<BasisPortfolioReport> {
    cfg.validate()?;
    let mut seen = BTreeSet::new();
    let mut common: Option<BTreeSet<i64>> = None;
    let mut eligible = Vec::new();
    let mut excluded = Vec::new();
    for a in archives {
        ensure_not_banned(a, None)?;
        let key = PairKey::new(a);
        ensure!(
            seen.insert(key.clone()),
            "duplicate basis portfolio pair {} {} → {}",
            key.canonical_asset,
            key.long_venue,
            key.short_venue
        );
        let r = evaluate_basis_carry(a, &cfg.eval(10_000.))?;
        if let Some(common) = &mut common {
            common.retain(|ts| r.hourly_curve.binary_search_by_key(ts, |p| p.ts_ms).is_ok());
        } else {
            common = Some(r.hourly_curve.iter().map(|p| p.ts_ms).collect());
        }
        let mut reasons = [
            (
                r.combined_net_apr_pct < cfg.min_combined_apr_pct,
                "combined_apr_below_min",
            ),
            (
                r.combined_max_dd_bps > cfg.max_combined_dd_bps,
                "combined_dd_above_max",
            ),
        ]
        .into_iter()
        .filter_map(|(yes, reason)| yes.then_some(reason))
        .collect::<Vec<_>>();
        if let Some(min) = cfg.min_persistence_pct {
            if daily_funding_persistence(a)?.is_none_or(|pct| pct < min) {
                reasons.push("funding_persistence_below_min");
            }
        }
        if let Some(min) = cfg.min_regime {
            if classify_archive_regime(a, cfg.extra_slip_bps, RegimeConfig::default().min_days)?
                > min
            {
                reasons.push("funding_regime_below_min");
            }
        }
        if reasons.is_empty() {
            eligible.push((
                key,
                a,
                r.combined_net_apr_pct,
                r.combined_max_dd_bps,
                calmar(r.combined_net_apr_pct, r.combined_max_dd_bps),
                r.funding_net_apr_pct,
            ));
        } else {
            excluded.push(BasisPortfolioExcluded { key, reasons });
        }
    }
    ensure!(
        common.is_none_or(|times| times.len() >= 2),
        "basis portfolio archives must have at least two common hourly closes"
    );
    eligible.sort_by(|a, b| {
        let rank = match cfg.rank_by {
            RankBy::Calmar => {
                b.4.unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&a.4.unwrap_or(f64::NEG_INFINITY))
                    .then_with(|| b.2.total_cmp(&a.2))
            }
            RankBy::Apr => b.2.total_cmp(&a.2),
            RankBy::FundingApr => b.5.total_cmp(&a.5),
        };
        rank.then_with(|| a.3.total_cmp(&b.3))
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut exposure = Exposure::default();
    let mut curves = Vec::new();
    let mut allocations = Vec::new();
    let mut admitted = Vec::new();
    let mismatch_budget = cfg
        .max_quote_mismatch_pct
        .map(|pct| cfg.capital_usd * (pct / 100.));
    'candidates: for (key, a, _, _, _, _) in eligible {
        let (mut amount, mut reasons) =
            exposure.remaining(&key, cfg, allocations.len() + admitted.len());
        let mut mismatched = false;
        if let Some(budget) = mismatch_budget {
            let quote = |venue: &str, symbol: &str| {
                model::instrument_settlement_quote(venue, symbol)
                    .with_context(|| format!("unknown settlement quote for {venue}"))
            };
            mismatched = quote(&key.long_venue, &a.carry.long_symbol)?
                != quote(&key.short_venue, &a.carry.short_symbol)?;
            if mismatched {
                let headroom = budget - exposure.mismatch_used_usd;
                if headroom <= 1e-9 {
                    reasons.push("quote_mismatch_cap_reached");
                }
                amount = amount.min(headroom);
            }
        }
        if !reasons.is_empty() {
            excluded.push(BasisPortfolioExcluded { key, reasons });
            continue;
        }
        let r = evaluate_basis_carry(a, &cfg.eval(amount))?;
        if let Some(max) = cfg.max_pair_corr {
            for selected in &curves {
                let reason = match correlation::pair_correlation(&r, selected)? {
                    Some(corr) if corr > max => "pair_corr_above_max",
                    None => "pair_corr_insufficient_overlap",
                    _ => continue,
                };
                excluded.push(BasisPortfolioExcluded {
                    key,
                    reasons: vec![reason],
                });
                continue 'candidates;
            }
        }
        if cfg.weight_mode == WeightMode::InvVol {
            let vol = hourly_volatility(&r)?;
            admitted.push((key, a, vol, mismatched));
        } else {
            exposure.add(&key, amount);
            if mismatched {
                exposure.mismatch_used_usd += amount;
            }
            allocations.push(allocation(key, &r));
        }
        curves.push(r);
    }
    if cfg.weight_mode == WeightMode::InvVol {
        let weights: Vec<_> = admitted
            .iter()
            .map(|(key, _, vol, mismatched)| (key, *vol, *mismatched))
            .collect();
        let amounts = water_fill(&weights, cfg);
        curves.clear();
        for ((key, a, vol, mismatched), amount) in admitted.into_iter().zip(amounts) {
            if amount == 0. {
                continue;
            }
            let r = evaluate_basis_carry(a, &cfg.eval(amount))?;
            exposure.add(&key, amount);
            if mismatched {
                exposure.mismatch_used_usd += amount;
            }
            let mut row = allocation(key, &r);
            row.hourly_vol_bps = Some(vol * 10_000.);
            allocations.push(row);
            curves.push(r);
        }
    }
    excluded.sort_by(|a, b| a.key.cmp(&b.key));
    let mismatch = mismatch_budget.map(|_| exposure.mismatch_used_usd);
    let mut report = summarize(
        cfg,
        exposure,
        allocations,
        &curves,
        excluded,
        PortfolioFeeTiming::default(),
    )?;
    report.quote_mismatch_notional_usd = mismatch;
    report.quote_mismatch_pct_of_capital = mismatch.map(|usd| usd / cfg.capital_usd * 100.);
    Ok(report)
}
