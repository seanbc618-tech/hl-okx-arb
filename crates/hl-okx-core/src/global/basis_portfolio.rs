//! Offline multi-pair portfolio allocation and hourly combined basis/funding MTM.
use super::{
    basis_carry::{evaluate_basis_carry, BasisCarryArchive, BasisCarryReport},
    basis_matrix::BasisMatrixArchiveBundle,
    carry::CarryEvalConfig,
    portfolio::ExposureRow,
    regime::{classify_archive_regime, RegimeClass, RegimeConfig},
};
use crate::{
    download::report_directory,
    paper::runtime::csv_row,
    timeutil::DAY_MS,
    universe::{is_banned, is_banned_from_cfg},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RankBy {
    #[default]
    Apr,
    Calmar,
    #[serde(rename = "funding-apr")]
    FundingApr,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WeightMode {
    #[default]
    Greedy,
    InvVol,
}

impl WeightMode {
    fn is_greedy(&self) -> bool {
        *self == Self::Greedy
    }
}

/// Minimum hourly return volatility, equivalent to 0.01 bps.
const VOL_FLOOR: f64 = 1e-6;

#[derive(Clone, Serialize, Deserialize)]
pub struct BasisPortfolioConfig {
    #[serde(default, skip_serializing_if = "WeightMode::is_greedy")]
    pub weight_mode: WeightMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_per_pair_pct: Option<f64>,
    pub capital_usd: f64,
    pub extra_slip_bps: f64,
    pub max_per_asset_pct: f64,
    pub max_per_venue_pct: f64,
    pub max_long_venue_pct: Option<f64>,
    pub max_short_venue_pct: Option<f64>,
    pub max_pairs: usize,
    pub min_combined_apr_pct: f64,
    pub max_combined_dd_bps: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_persistence_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_pair_corr: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_quote_mismatch_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_regime: Option<RegimeClass>,
    pub rank_by: RankBy,
    pub export_csv: bool,
}
impl Default for BasisPortfolioConfig {
    fn default() -> Self {
        Self {
            weight_mode: WeightMode::Greedy,
            max_per_pair_pct: None,
            capital_usd: 100_000.,
            extra_slip_bps: 4.,
            max_per_asset_pct: 25.,
            max_per_venue_pct: 40.,
            max_long_venue_pct: None,
            max_short_venue_pct: None,
            max_pairs: 8,
            min_combined_apr_pct: 2.,
            max_combined_dd_bps: 100.,
            min_persistence_pct: None,
            max_pair_corr: None,
            max_quote_mismatch_pct: None,
            min_regime: None,
            rank_by: RankBy::Apr,
            export_csv: false,
        }
    }
}
impl BasisPortfolioConfig {
    pub(super) fn eval(&self, notional_usd: f64) -> CarryEvalConfig {
        CarryEvalConfig {
            notional_usd,
            extra_slip_bps: self.extra_slip_bps,
        }
    }
    pub(crate) fn validate(&self) -> Result<()> {
        self.eval(self.capital_usd)
            .validate()
            .context("invalid capital-usd or extra-slip-bps")?;
        for (name, v) in [
            ("max-per-pair-pct", self.max_per_pair_pct.unwrap_or(100.)),
            ("max-per-asset-pct", self.max_per_asset_pct),
            ("max-per-venue-pct", self.max_per_venue_pct),
            (
                "max-long-venue-pct",
                self.max_long_venue_pct.unwrap_or(self.max_per_venue_pct),
            ),
            (
                "max-short-venue-pct",
                self.max_short_venue_pct.unwrap_or(self.max_per_venue_pct),
            ),
        ] {
            ensure!(v > 0. && v <= 100., "{name} must be in (0, 100]");
        }
        ensure!(
            self.min_persistence_pct
                .is_none_or(|v| (0. ..=100.).contains(&v)),
            "min-persistence-pct must be in [0, 100]"
        );
        ensure!(
            self.max_pair_corr.is_none_or(|v| v > 0. && v <= 1.),
            "max-pair-corr must be in (0, 1]"
        );
        ensure!(
            self.max_quote_mismatch_pct
                .is_none_or(|v| (0. ..=100.).contains(&v)),
            "max-quote-mismatch-pct must be in [0, 100]"
        );
        ensure!(
            self.min_regime != Some(RegimeClass::Negative),
            "invalid min-regime"
        );
        ensure!(self.max_pairs > 0, "max-pairs must be at least 1");
        ensure!(
            self.min_combined_apr_pct.is_finite(),
            "min-combined-apr-pct must be finite"
        );
        ensure!(
            self.max_combined_dd_bps.is_finite() && self.max_combined_dd_bps >= 0.,
            "max-combined-dd-bps must be finite and nonnegative"
        );
        Ok(())
    }
    fn split(&self) -> bool {
        self.max_long_venue_pct.is_some() || self.max_short_venue_pct.is_some()
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct PairKey {
    canonical_asset: String,
    long_venue: String,
    short_venue: String,
}
impl PairKey {
    fn new(a: &BasisCarryArchive) -> Self {
        Self {
            canonical_asset: a.carry.canonical_asset.to_ascii_uppercase(),
            long_venue: a.carry.long_venue.clone(),
            short_venue: a.carry.short_venue.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct BasisPortfolioAllocation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hourly_vol_bps: Option<f64>,
    pub long_symbol: String,
    pub short_symbol: String,
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub notional_usd: f64,
    pub combined_net_apr_pct: f64,
    pub funding_net_apr_pct: f64,
    pub combined_max_dd_bps: f64,
    pub combined_calmar_ratio: Option<f64>,
    pub funding_gross_usd: f64,
    pub basis_pnl_usd: f64,
    pub round_trip_cost_usd: f64,
    pub combined_net_usd: f64,
}
#[derive(Serialize)]
pub struct BasisPortfolioExcluded {
    #[serde(flatten)]
    key: PairKey,
    pub reasons: Vec<&'static str>,
}
#[derive(Clone, Copy, Serialize)]
pub struct BasisPortfolioHourlyRow {
    pub ts_ms: i64,
    pub cumulative_funding_usd: f64,
    pub cumulative_basis_usd: f64,
    pub cumulative_net_usd: f64,
}
#[derive(Serialize)]
pub struct BasisPortfolioDailyRow {
    pub utc_date: String,
    pub daily_net_change_usd: f64,
    pub cumulative_funding_usd: f64,
    pub cumulative_basis_usd: f64,
    pub cumulative_net_usd: f64,
    pub cumulative_net_pct: f64,
}
#[derive(Serialize)]
pub struct BasisPortfolioReport {
    pub report_dir: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub config: BasisPortfolioConfig,
    pub capital_usd: f64,
    pub allocated_capital_usd: f64,
    pub idle_capital_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote_mismatch_notional_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote_mismatch_pct_of_capital: Option<f64>,
    pub utilization_pct: f64,
    pub held_start_ms: Option<i64>,
    pub held_end_ms: Option<i64>,
    pub actual_span_days: f64,
    pub total_funding_gross_usd: f64,
    pub total_basis_pnl_usd: f64,
    pub total_round_trip_cost_usd: f64,
    pub total_combined_net_usd: f64,
    pub portfolio_combined_net_return_pct: f64,
    pub portfolio_combined_net_apr_pct: f64,
    pub portfolio_combined_max_dd_usd: f64,
    pub portfolio_combined_max_dd_bps: f64,
    pub weighted_pair_dd_bps: f64,
    pub diversification_ratio: Option<f64>,
    pub daily_mtm_sharpe_ann: Option<f64>,
    pub portfolio_combined_calmar: Option<f64>,
    pub asset_exposure: BTreeMap<String, ExposureRow>,
    pub venue_exposure: BTreeMap<String, ExposureRow>,
    pub long_venue_exposure: BTreeMap<String, ExposureRow>,
    pub short_venue_exposure: BTreeMap<String, ExposureRow>,
    pub allocations: Vec<BasisPortfolioAllocation>,
    pub hourly_curve: Vec<BasisPortfolioHourlyRow>,
    pub daily_curve: Vec<BasisPortfolioDailyRow>,
    pub excluded: Vec<BasisPortfolioExcluded>,
    pub return_scope: &'static str,
}

fn ratio(numerator: f64, denominator: f64) -> Option<f64> {
    (denominator > 1e-9)
        .then(|| numerator / denominator)
        .filter(|v| v.is_finite())
}
fn calmar(apr: f64, dd_bps: f64) -> Option<f64> {
    ratio(apr * 100., dd_bps)
}

#[derive(Default)]
struct Exposure {
    allocated: f64,
    mismatch_used_usd: f64,
    assets: BTreeMap<String, f64>,
    venues: BTreeMap<String, f64>,
    longs: BTreeMap<String, f64>,
    shorts: BTreeMap<String, f64>,
}
impl Exposure {
    fn remaining(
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

    fn add(&mut self, key: &PairKey, amount: f64) {
        self.allocated += amount;
        *self.assets.entry(key.canonical_asset.clone()).or_default() += amount;
        *self.longs.entry(key.long_venue.clone()).or_default() += amount;
        *self.shorts.entry(key.short_venue.clone()).or_default() += amount;
        for venue in [&key.long_venue, &key.short_venue] {
            *self.venues.entry(venue.clone()).or_default() += amount;
        }
    }
}

pub(crate) fn ensure_not_banned(a: &BasisCarryArchive, config: Option<&Config>) -> Result<()> {
    for symbol in [
        &a.carry.canonical_asset,
        &a.carry.long_symbol,
        &a.carry.short_symbol,
    ] {
        ensure!(
            !is_banned(symbol, None, None)
                && !config.is_some_and(|cfg| is_banned_from_cfg(symbol, cfg)),
            "blacklisted carry symbol {symbol}"
        );
    }
    Ok(())
}

fn daily_funding_persistence(a: &BasisCarryArchive) -> Result<Option<f64>> {
    let buckets = super::carry::daily_net_funding(&a.carry)?;
    Ok((!buckets.is_empty())
        .then(|| 100. * buckets.iter().filter(|v| **v > 0.).count() as f64 / buckets.len() as f64))
}

fn hourly_volatility(report: &BasisCarryReport) -> Result<f64> {
    let (mut n, mut mean, mut m2) = (0_u64, 0., 0.);
    for w in report.hourly_curve.windows(2) {
        if w[1].ts_ms.checked_sub(w[0].ts_ms) != Some(crate::timeutil::HOUR_MS) {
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
                super::model::instrument_settlement_quote(venue, symbol)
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
                let reason = match super::correlation::pair_correlation(&r, selected)? {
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

fn allocation(key: PairKey, r: &BasisCarryReport) -> BasisPortfolioAllocation {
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
pub(super) struct ScheduledBasisFees {
    pub before_mark_usd: f64,
    pub after_mark_usd: f64,
}

/// Aggregate already evaluated slices with actual turnover charged on its event hour.
pub(super) fn summarize_timed_basis(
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

fn summarize(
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

pub(crate) fn load_basis_archives(
    config: &Config,
    inputs: &[PathBuf],
) -> Result<Vec<BasisCarryArchive>> {
    let mut archives = Vec::new();
    for path in inputs {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum ArchiveInput {
            Matrix(BasisMatrixArchiveBundle),
            Pair(BasisCarryArchive),
        }
        let input = serde_json::from_slice(
            &fs::read(path).with_context(|| format!("read {}", path.display()))?,
        )
        .with_context(|| format!("parse {}", path.display()))?;
        let bundle = match input {
            ArchiveInput::Matrix(bundle) => bundle,
            ArchiveInput::Pair(pair) => BasisMatrixArchiveBundle {
                archives: vec![pair],
                skipped: Vec::new(),
                window: None,
            },
        };
        for a in &bundle.archives {
            ensure_not_banned(a, Some(config))?;
        }
        for row in &bundle.skipped {
            ensure!(
                !is_banned(&row.canonical_asset, None, None)
                    && !is_banned_from_cfg(&row.canonical_asset, config),
                "blacklisted asset {}",
                row.canonical_asset
            );
        }
        archives.extend(bundle.archives);
    }
    Ok(archives)
}

pub fn run_basis_portfolio(
    config: &Config,
    inputs: &[PathBuf],
    cfg: &BasisPortfolioConfig,
    reports_dir: Option<&Path>,
) -> Result<BasisPortfolioReport> {
    cfg.validate()?;
    ensure!(!inputs.is_empty(), "at least one archive-file is required");
    ensure!(
        !cfg.export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|dir| resolve_output_dir(&config.repo_root, dir, false))
        .transpose()?;
    let archives = load_basis_archives(config, inputs)?;
    let mut report = allocate_basis_portfolio(&archives, cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        if cfg.export_csv {
            let path = dir.join("global_basis_portfolio_daily.csv");
            fs::write(&path, report.csv())?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_basis_portfolio.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_basis_portfolio.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl BasisPortfolioReport {
    fn csv(&self) -> String {
        let mut out=String::from("utc_date,daily_net_change_usd,cumulative_funding_usd,cumulative_basis_usd,cumulative_net_usd,cumulative_net_pct\r\n");
        for row in &self.daily_curve {
            out.push_str(&csv_row([
                row.utc_date.clone(),
                row.daily_net_change_usd.to_string(),
                row.cumulative_funding_usd.to_string(),
                row.cumulative_basis_usd.to_string(),
                row.cumulative_net_usd.to_string(),
                row.cumulative_net_pct.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    pub(super) fn markdown(&self) -> Result<String> {
        let mut out=format!("# Global basis portfolio\n\n{}\n\n## Portfolio Summary\n\n| Metric | Value |\n|---|---:|\n",self.return_scope);
        for (label, value) in [
            ("Allocated USD", Some(self.allocated_capital_usd)),
            ("Idle USD", Some(self.idle_capital_usd)),
            ("Net USD", Some(self.total_combined_net_usd)),
            ("Net APR %", Some(self.portfolio_combined_net_apr_pct)),
            ("MTM drawdown bps", Some(self.portfolio_combined_max_dd_bps)),
            (
                "Weighted pair drawdown bps",
                Some(self.weighted_pair_dd_bps),
            ),
            ("Diversification ratio", self.diversification_ratio),
            ("Combined Calmar", self.portfolio_combined_calmar),
            ("Daily MTM Sharpe", self.daily_mtm_sharpe_ann),
        ] {
            let text = value.map_or_else(|| "—".into(), |v| format!("{v:.6}"));
            writeln!(out, "| {label} | {text} |")?;
        }
        if let Some((usd, pct)) = self
            .quote_mismatch_notional_usd
            .zip(self.quote_mismatch_pct_of_capital)
        {
            writeln!(out, "| Cross-quote notional USD | {usd:.6} |")?;
            writeln!(out, "| Cross-quote % of total capital | {pct:.6} |")?;
        }
        if self.config.weight_mode == WeightMode::InvVol {
            out.push_str("\nWeight mode **inv-vol**. Sample hourly MTM volatility uses a 0.01 bps floor for sizing.\n\n| Asset | Long | Short | Hourly volatility bps |\n|---|---|---|---:|\n");
            for a in &self.allocations {
                if let Some(vol) = a.hourly_vol_bps {
                    writeln!(
                        out,
                        "| {} | {} | {} | {:.6} |",
                        a.canonical_asset, a.long_venue, a.short_venue, vol
                    )?;
                }
            }
        }
        out.push_str("\n## Selected Allocations\n\n| Asset | Long | Short | Notional USD | Net USD | APR % | Drawdown bps |\n|---|---|---|---:|---:|---:|---:|\n");
        for r in &self.allocations {
            writeln!(
                out,
                "| {} | {} | {} | {:.2} | {:.6} | {:.6} | {:.6} |",
                r.canonical_asset,
                r.long_venue,
                r.short_venue,
                r.notional_usd,
                r.combined_net_usd,
                r.combined_net_apr_pct,
                r.combined_max_dd_bps
            )?;
        }
        out.push_str("\n## Exposure\n\n| Scope | Name | USD | Capital % |\n|---|---|---:|---:|\n");
        for (scope, rows) in [
            ("Asset", &self.asset_exposure),
            ("Venue combined", &self.venue_exposure),
            ("Venue long", &self.long_venue_exposure),
            ("Venue short", &self.short_venue_exposure),
        ] {
            for (name, r) in rows {
                writeln!(
                    out,
                    "| {scope} | {name} | {:.2} | {:.4} |",
                    r.usd, r.pct_of_capital
                )?;
            }
        }
        out.push_str("\n## Daily MTM\n\n| UTC date | Net change USD | Cumulative funding USD | Cumulative basis USD | Cumulative net USD |\n|---|---:|---:|---:|---:|\n");
        for r in &self.daily_curve {
            writeln!(
                out,
                "| {} | {:.6} | {:.6} | {:.6} | {:.6} |",
                r.utc_date,
                r.daily_net_change_usd,
                r.cumulative_funding_usd,
                r.cumulative_basis_usd,
                r.cumulative_net_usd
            )?;
        }
        out.push_str(
            "\n## Excluded Candidates\n\n| Asset | Long | Short | Reasons |\n|---|---|---|---|\n",
        );
        for r in &self.excluded {
            writeln!(
                out,
                "| {} | {} | {} | {} |",
                r.key.canonical_asset,
                r.key.long_venue,
                r.key.short_venue,
                r.reasons.join(", ")
            )?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        global::{basis_carry::CandlePoint, carry::CarryArchive},
        timeutil::HOUR_MS,
    };

    fn pair(asset: &str, venue: &str, short: [f64; 4]) -> BasisCarryArchive {
        let points = |closes: [f64; 4]| {
            closes
                .into_iter()
                .enumerate()
                .map(|(i, close)| CandlePoint {
                    ts_ms: (i as i64 + 1) * HOUR_MS,
                    close,
                })
                .collect()
        };
        BasisCarryArchive {
            carry: CarryArchive {
                canonical_asset: asset.into(),
                long_venue: "hl_perp".into(),
                short_venue: venue.into(),
                long_symbol: asset.into(),
                short_symbol: asset.into(),
                start_ms: 0,
                end_ms: 2 * DAY_MS,
                days: 2,
                long_taker_bps: 0.,
                short_taker_bps: 0.,
                long_funding: vec![],
                short_funding: vec![],
            },
            long_candles: points([100.; 4]),
            short_candles: points(short),
        }
    }

    #[test]
    fn treasury_budget_redistributes_to_same_quote_pairs() -> Result<()> {
        let archives = [
            pair("BTC", "binance_perp", [100.; 4]),
            pair("ETH", "lighter", [100.; 4]),
        ];
        for weight_mode in [WeightMode::Greedy, WeightMode::InvVol] {
            for pct in [0., 50.] {
                let cfg = BasisPortfolioConfig {
                    weight_mode,
                    max_quote_mismatch_pct: Some(pct),
                    max_per_asset_pct: 100.,
                    max_per_venue_pct: 100.,
                    min_combined_apr_pct: -1000.,
                    ..Default::default()
                };
                let report = allocate_basis_portfolio(&archives, &cfg)?;
                assert_eq!(report.allocated_capital_usd, 100_000.);
                assert_eq!(report.quote_mismatch_notional_usd, Some(pct * 1000.));
                assert_eq!(report.quote_mismatch_pct_of_capital, Some(pct));
                if pct == 0. {
                    assert_eq!(report.allocations.len(), 1);
                    assert_eq!(report.excluded[0].reasons, ["quote_mismatch_cap_reached"]);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn structural_gate_excludes_persistent_and_spiky_carry() -> Result<()> {
        let archives: Vec<_> = [("BTC", 8), ("ETH", 6), ("SOL", 1)]
            .into_iter()
            .map(|(asset, positive_days)| {
                let mut a = pair(asset, "lighter", [100.; 4]);
                a.carry.end_ms = 8 * DAY_MS;
                a.carry.days = 8;
                a.carry.short_funding = (0..positive_days)
                    .map(|day| super::super::carry::FundingPoint {
                        ts_ms: day * DAY_MS + 2 * HOUR_MS,
                        rate: 0.01,
                    })
                    .collect();
                a
            })
            .collect();
        assert_eq!(
            classify_archive_regime(&archives[1], 4., 7)?,
            RegimeClass::Persistent
        );
        assert_eq!(
            classify_archive_regime(&archives[2], 4., 7)?,
            RegimeClass::Spiky
        );
        let report = allocate_basis_portfolio(
            &archives,
            &BasisPortfolioConfig {
                min_regime: Some(RegimeClass::Structural),
                min_combined_apr_pct: -1000.,
                ..Default::default()
            },
        )?;
        assert_eq!(report.allocations.len(), 1);
        assert_eq!(report.allocations[0].canonical_asset, "BTC");
        assert_eq!(report.excluded.len(), 2);
        assert!(report
            .excluded
            .iter()
            .all(|r| r.reasons == ["funding_regime_below_min"]));
        Ok(())
    }

    #[test]
    fn inverse_vol_matches_analytic_ratio_and_redistributes_binding_caps() -> Result<()> {
        let archive = [
            pair("BTC", "aster", [100., 101., 100., 101.]),
            pair("ETH", "lighter", [100., 103., 100., 103.]),
        ];
        let mut cfg = BasisPortfolioConfig {
            weight_mode: WeightMode::InvVol,
            max_per_asset_pct: 100.,
            max_per_venue_pct: 100.,
            min_combined_apr_pct: -1e6,
            max_combined_dd_bps: 1000.,
            ..Default::default()
        };
        let eval = |cfg: &BasisPortfolioConfig| -> Result<BTreeMap<String, (f64, f64)>> {
            allocate_basis_portfolio(&archive, cfg)?
                .allocations
                .into_iter()
                .map(|a| {
                    Ok((
                        a.canonical_asset,
                        (
                            a.notional_usd,
                            a.hourly_vol_bps.context("missing volatility")?,
                        ),
                    ))
                })
                .collect()
        };
        let r = eval(&cfg)?;
        assert!((r["BTC"].0 / r["ETH"].0 - 3.).abs() < 1e-12);
        assert!((r["ETH"].1 / r["BTC"].1 - 3.).abs() < 1e-12);
        cfg.max_per_pair_pct = Some(60.);
        let r = eval(&cfg)?;
        assert!((r["BTC"].0 - 60_000.).abs() < 1e-9);
        assert!((r["ETH"].0 - 40_000.).abs() < 1e-9);
        let flat = allocate_basis_portfolio(&[pair("BTC", "aster", [100.; 4])], &cfg)?;
        assert_eq!(flat.allocations[0].hourly_vol_bps, Some(0.));
        assert_eq!(flat.allocated_capital_usd, 60_000.);
        Ok(())
    }

    #[test]
    fn daily_persistence_rejects_spike_and_keeps_steady_funding() -> Result<()> {
        use crate::global::carry::FundingPoint;
        let mut spike = pair("BTC", "aster", [100.; 4]);
        let mut steady = pair("ETH", "lighter", [100.; 4]);
        for a in [&mut spike, &mut steady] {
            a.carry.days = 4;
            a.carry.end_ms = 4 * DAY_MS;
        }
        spike.carry.short_funding = vec![FundingPoint {
            ts_ms: 2 * HOUR_MS,
            rate: 0.02,
        }];
        steady.carry.short_funding = (0..4)
            .map(|d| FundingPoint {
                ts_ms: d * DAY_MS + 2 * HOUR_MS,
                rate: 0.001,
            })
            .collect();
        let cfg = BasisPortfolioConfig {
            min_persistence_pct: Some(75.),
            ..Default::default()
        };
        let r = allocate_basis_portfolio(&[spike, steady], &cfg)?;
        assert_eq!(r.allocations[0].canonical_asset, "ETH");
        assert!(r.excluded[0]
            .reasons
            .contains(&"funding_persistence_below_min"));
        let bytes = serde_json::to_vec(&BasisPortfolioConfig::default())?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        assert!(value.get("max_pair_corr").is_none() && value.get("min_persistence_pct").is_none());
        assert_eq!(
            serde_json::to_vec(&serde_json::from_slice::<BasisPortfolioConfig>(&bytes)?)?,
            bytes
        );
        Ok(())
    }

    #[test]
    fn correlation_gate_rejects_clone_and_keeps_offset() -> Result<()> {
        let cfg = BasisPortfolioConfig {
            max_long_venue_pct: Some(100.),
            max_short_venue_pct: Some(25.),
            max_combined_dd_bps: 1500.,
            min_combined_apr_pct: -1e6,
            max_pair_corr: Some(0.70),
            ..Default::default()
        };
        let r = allocate_basis_portfolio(
            &[
                pair("BTC", "aster", [100., 101., 99., 100.]),
                pair("ETH", "lighter", [100., 101., 99., 100.]),
                pair("SOL", "binance_perp", [100., 99., 101., 100.]),
            ],
            &cfg,
        )?;
        assert_eq!(r.allocations.len(), 2);
        assert!(r.allocations.iter().any(|p| p.canonical_asset == "SOL"));
        assert_eq!(r.excluded[0].reasons, vec!["pair_corr_above_max"]);
        Ok(())
    }

    #[test]
    fn funding_rank_prefers_settled_returns_over_basis_convergence() -> Result<()> {
        use crate::global::carry::FundingPoint;
        let mut archives = [
            pair("BTC", "aster", [100., 104., 100., 97.]),
            pair("ETH", "binance_perp", [100., 100., 100., 100.]),
        ];
        archives[1].carry.short_funding.push(FundingPoint {
            ts_ms: 2 * HOUR_MS,
            rate: 0.01,
        });
        let mut cfg = BasisPortfolioConfig {
            max_pairs: 1,
            max_combined_dd_bps: 1000.,
            ..BasisPortfolioConfig::default()
        };
        assert_eq!(
            allocate_basis_portfolio(&archives, &cfg)?.allocations[0].canonical_asset,
            "BTC"
        );
        cfg.rank_by = RankBy::FundingApr;
        assert_eq!(
            allocate_basis_portfolio(&archives, &cfg)?.allocations[0].canonical_asset,
            "ETH"
        );
        Ok(())
    }

    #[test]
    fn opposing_mtm_swings_diversify_and_ranking_changes() -> Result<()> {
        let mut a = [
            pair("BTC", "aster", [100., 104., 100., 97.]),
            pair("ETH", "binance_perp", [100., 97., 103., 96.]),
        ];
        a[1].carry.start_ms = 1;
        let mut cfg = BasisPortfolioConfig {
            extra_slip_bps: 0.,
            max_per_asset_pct: 50.,
            max_long_venue_pct: Some(100.),
            max_short_venue_pct: Some(35.),
            max_combined_dd_bps: 1000.,
            ..BasisPortfolioConfig::default()
        };
        let apr = allocate_basis_portfolio(&a, &cfg)?;
        assert_eq!(apr.allocations[0].canonical_asset, "ETH");
        assert_eq!(apr.allocated_capital_usd, 70_000.);
        assert_eq!(apr.long_venue_exposure["hl_perp"].pct_of_capital, 70.);
        assert_eq!(apr.short_venue_exposure["aster"].pct_of_capital, 35.);
        assert_eq!(apr.total_combined_net_usd, 2450.);
        assert_eq!(apr.daily_curve[0].cumulative_net_usd, 2450.);
        assert!((apr.portfolio_combined_max_dd_bps - 105.).abs() < 1e-10);
        assert!(apr.portfolio_combined_max_dd_bps < apr.weighted_pair_dd_bps);
        assert!(
            apr.diversification_ratio
                .context("missing diversification ratio")?
                > 1.
        );
        cfg.rank_by = RankBy::Calmar;
        let calmar = allocate_basis_portfolio(&a, &cfg)?;
        assert_eq!(calmar.allocations[0].canonical_asset, "BTC");
        a[0].carry.short_symbol = "SKHYNIXUSDT".into();
        assert!(allocate_basis_portfolio(&a, &cfg).is_err());
        Ok(())
    }
}
