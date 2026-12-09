//! Rolling out-of-sample basis and funding validation using frozen training allocations.
use super::{
    basis_carry::{candles, BasisCarryArchive},
    basis_portfolio::{
        allocate_basis_portfolio, ensure_not_banned, evaluate_fixed_basis_portfolio,
        load_basis_archives, BasisPortfolioConfig, PairTurnoverFees, PortfolioFeeTiming,
    },
};
use crate::{
    download::report_directory,
    paper::runtime::csv_row,
    timeutil::{DAY_MS, HOUR_MS},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize)]
pub struct WalkForwardConfig {
    pub train_days: u32,
    pub test_days: u32,
    pub step_days: u32,
    pub portfolio: BasisPortfolioConfig,
    pub carry_over: bool,
}

impl Default for WalkForwardConfig {
    fn default() -> Self {
        Self {
            train_days: 7,
            test_days: 7,
            step_days: 7,
            portfolio: BasisPortfolioConfig::default(),
            carry_over: false,
        }
    }
}

impl WalkForwardConfig {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.train_days > 0 && self.test_days > 0 && self.step_days > 0,
            "train-days, test-days and step-days must be at least 1"
        );
        ensure!(
            !self.carry_over || self.step_days == self.test_days,
            "carry-over requires step-days == test-days"
        );
        self.portfolio.validate()
    }
}

#[derive(Serialize)]
pub struct WalkForwardPairOos {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub notional_usd: f64,
    pub train_net_apr_pct: f64,
    pub oos_net_apr_pct: f64,
    pub oos_net_usd: f64,
    pub oos_max_dd_bps: f64,
    pub positive: bool,
}

#[derive(Serialize)]
pub struct WalkForwardFold {
    pub fold_index: usize,
    pub train_start_ms: i64,
    pub train_end_ms: i64,
    pub test_start_ms: i64,
    pub test_end_ms: i64,
    pub selected_pairs: usize,
    pub allocated_capital_usd: f64,
    pub train_net_apr_pct: f64,
    pub train_max_dd_bps: f64,
    pub oos_funding_gross_usd: f64,
    pub turnover_notional_usd: f64,
    pub oos_basis_pnl_usd: f64,
    pub oos_round_trip_cost_usd: f64,
    pub oos_combined_net_usd: f64,
    pub oos_net_return_pct: f64,
    pub oos_net_apr_pct: f64,
    pub oos_max_dd_bps: f64,
    pub oos_diversification_ratio: Option<f64>,
    pub pair_results: Vec<WalkForwardPairOos>,
}

#[derive(Serialize)]
pub struct WalkForwardReport {
    pub report_dir: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub config: WalkForwardConfig,
    pub common_start_ms: i64,
    pub common_end_ms: i64,
    pub folds_evaluated: usize,
    pub positive_oos_folds: usize,
    pub fold_hit_rate_pct: f64,
    pub total_oos_funding_gross_usd: f64,
    pub total_oos_basis_pnl_usd: f64,
    pub total_oos_round_trip_cost_usd: f64,
    pub total_oos_combined_net_usd: f64,
    pub oos_total_return_pct: f64,
    pub oos_span_days: f64,
    pub oos_annualized_apr_pct: f64,
    pub worst_fold_oos_dd_bps: f64,
    pub avg_fold_utilization_pct: f64,
    pub total_turnover_notional_usd: f64,
    pub avg_fold_turnover_pct: f64,
    pub pair_oos_hit_rate_pct: Option<f64>,
    pub train_vs_oos_apr_decay_pct: f64,
    pub folds: Vec<WalkForwardFold>,
    pub return_scope: &'static str,
}

fn key(a: &BasisCarryArchive) -> (String, &str, &str) {
    (
        a.carry.canonical_asset.to_ascii_uppercase(),
        &a.carry.long_venue,
        &a.carry.short_venue,
    )
}

fn slice(a: &BasisCarryArchive, start: i64, end: i64, days: u32) -> BasisCarryArchive {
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
struct Turnover {
    previous: BTreeMap<PairKey, (f64, f64)>,
    final_fold: bool,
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

fn fold(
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
    let oos_apr = if oos.actual_span_days > 0. {
        oos.portfolio_combined_net_apr_pct
    } else {
        oos.portfolio_combined_net_return_pct * (365. / f64::from(cfg.test_days))
    };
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
            oos_net_apr_pct: test.combined_net_apr_pct,
            oos_net_usd: test.combined_net_usd,
            oos_max_dd_bps: test.combined_max_dd_bps,
            positive: test.combined_net_usd > 0.,
        })
        .collect();
    Ok(WalkForwardFold {
        fold_index: index,
        train_start_ms: start,
        train_end_ms: train_end,
        test_start_ms: train_end,
        test_end_ms: test_end,
        selected_pairs: selected.allocations.len(),
        allocated_capital_usd: selected.allocated_capital_usd,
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
        folds,
        total_turnover_notional_usd: volume,
        avg_fold_turnover_pct: avg_turnover,
        return_scope: if cfg.carry_over {
            "Strict zero-lookahead OOS replay. Fees and slippage apply to one-way notional changes, including opening and final liquidation. Basis marks and funding remain fold-local. Excludes intrabar liquidation and borrow costs."
        } else {
            "Strict zero-lookahead rolling out-of-sample walk-forward evaluation on unseen hourly closes and settled funding. Each test fold deducts full round-trip fees and extra slippage (conservative turnover assumption). Excludes intrabar liquidation and borrow costs."
        },
    })
}

pub fn run_walk_forward(
    config: &Config,
    inputs: &[PathBuf],
    cfg: &WalkForwardConfig,
    reports_dir: Option<&Path>,
) -> Result<WalkForwardReport> {
    cfg.validate()?;
    ensure!(
        !inputs.is_empty(),
        "at least one --archive-file is required"
    );
    ensure!(
        !cfg.portfolio.export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let archives = load_basis_archives(config, inputs)?;
    let mut report = run_walk_forward_eval(&archives, cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        if cfg.portfolio.export_csv {
            let path = dir.join("global_walk_forward_folds.csv");
            fs::write(&path, report.csv())?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_walk_forward.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_walk_forward.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl WalkForwardReport {
    fn csv(&self) -> String {
        let mut out=String::from("fold_index,train_start_ms,train_end_ms,test_start_ms,test_end_ms,selected_pairs,allocated_capital_usd,train_net_apr_pct,train_max_dd_bps,oos_funding_gross_usd,oos_basis_pnl_usd,oos_round_trip_cost_usd,oos_combined_net_usd,oos_net_return_pct,oos_net_apr_pct,oos_max_dd_bps,oos_diversification_ratio,turnover_notional_usd\r\n");
        for f in &self.folds {
            out.push_str(&csv_row([
                f.fold_index.to_string(),
                f.train_start_ms.to_string(),
                f.train_end_ms.to_string(),
                f.test_start_ms.to_string(),
                f.test_end_ms.to_string(),
                f.selected_pairs.to_string(),
                f.allocated_capital_usd.to_string(),
                f.train_net_apr_pct.to_string(),
                f.train_max_dd_bps.to_string(),
                f.oos_funding_gross_usd.to_string(),
                f.oos_basis_pnl_usd.to_string(),
                f.oos_round_trip_cost_usd.to_string(),
                f.oos_combined_net_usd.to_string(),
                f.oos_net_return_pct.to_string(),
                f.oos_net_apr_pct.to_string(),
                f.oos_max_dd_bps.to_string(),
                f.oos_diversification_ratio
                    .map_or_else(String::new, |v| v.to_string()),
                f.turnover_notional_usd.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    fn markdown(&self) -> Result<String> {
        let mut out=format!("# Global basis walk-forward\n\n{}\n\n{} folds, {} positive, {:.2}% fold hit rate. Net OOS USD {:.6}, fixed-capital annualized APR {:.6}%. One-way turnover USD {:.2}, average {:.2}% of capital per fold.\n\n| Fold | Train start ms | Test start ms | Test end ms | Pairs | Allocated USD | Train APR % | OOS net USD | OOS APR % | OOS DD bps |\n|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n",self.return_scope,
            self.folds_evaluated,self.positive_oos_folds,self.fold_hit_rate_pct,self.total_oos_combined_net_usd,self.oos_annualized_apr_pct,self.total_turnover_notional_usd,self.avg_fold_turnover_pct);
        for f in &self.folds {
            writeln!(
                out,
                "| {} | {} | {} | {} | {} | {:.2} | {:.4} | {:.6} | {:.4} | {:.4} |",
                f.fold_index,
                f.train_start_ms,
                f.test_start_ms,
                f.test_end_ms,
                f.selected_pairs,
                f.allocated_capital_usd,
                f.train_net_apr_pct,
                f.oos_combined_net_usd,
                f.oos_net_apr_pct,
                f.oos_max_dd_bps
            )?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::{
        basis_carry::CandlePoint,
        basis_portfolio::RankBy,
        carry::{CarryArchive, FundingPoint},
    };

    fn archive(asset: &str, early: f64, low: f64, high: f64) -> BasisCarryArchive {
        let long_candles = (0..72)
            .map(|h| CandlePoint {
                ts_ms: h * HOUR_MS,
                close: 100.,
            })
            .collect();
        let short_candles = (0..72)
            .map(|h| CandlePoint {
                ts_ms: h * HOUR_MS,
                close: match h % 24 {
                    1 => low,
                    2 => high,
                    23 => early,
                    _ => 100.,
                },
            })
            .collect();
        BasisCarryArchive {
            carry: CarryArchive {
                canonical_asset: asset.into(),
                long_venue: "hl_perp".into(),
                short_venue: "aster".into(),
                long_symbol: asset.into(),
                short_symbol: asset.into(),
                start_ms: 0,
                end_ms: 3 * DAY_MS,
                days: 3,
                long_taker_bps: 0.,
                short_taker_bps: 0.,
                long_funding: vec![],
                short_funding: vec![],
            },
            long_candles,
            short_candles,
        }
    }

    fn options() -> WalkForwardConfig {
        WalkForwardConfig {
            train_days: 1,
            test_days: 1,
            step_days: 1,
            carry_over: false,
            portfolio: BasisPortfolioConfig {
                max_pairs: 1,
                extra_slip_bps: 0.,
                max_combined_dd_bps: 1000.,
                ..BasisPortfolioConfig::default()
            },
        }
    }

    #[test]
    fn test_window_mutation_cannot_change_training_selection_or_size() -> Result<()> {
        let mut archives = [
            archive("BTC", 97., 100., 104.),
            archive("ETH", 96., 97., 103.),
        ];
        let mut cfg = options();
        let before = run_walk_forward_eval(&archives, &cfg)?;
        assert_eq!(before.folds.len(), 2);
        assert_eq!(before.folds[0].pair_results[0].canonical_asset, "ETH");
        assert_eq!(
            before.total_oos_combined_net_usd,
            before
                .folds
                .iter()
                .map(|f| f.oos_combined_net_usd)
                .sum::<f64>()
        );
        cfg.portfolio.rank_by = RankBy::Calmar;
        let ranked = run_walk_forward_eval(&archives, &cfg)?;
        assert_eq!(ranked.folds[0].pair_results[0].canonical_asset, "BTC");
        cfg.portfolio.rank_by = RankBy::Apr;
        archives[1].short_candles[24].close = 105.;
        archives[1].short_candles[47].close = 110.;
        archives[1].carry.short_funding.push(FundingPoint {
            ts_ms: DAY_MS,
            rate: 0.01,
        });
        let after = run_walk_forward_eval(&archives, &cfg)?;
        let (x, y) = (&before.folds[0], &after.folds[0]);
        assert_eq!(x.selected_pairs, y.selected_pairs);
        assert_eq!(x.allocated_capital_usd, y.allocated_capital_usd);
        for (a, b) in x.pair_results.iter().zip(&y.pair_results) {
            assert_eq!(
                (
                    &a.canonical_asset,
                    &a.long_venue,
                    &a.short_venue,
                    a.notional_usd,
                    a.train_net_apr_pct
                ),
                (
                    &b.canonical_asset,
                    &b.long_venue,
                    &b.short_venue,
                    b.notional_usd,
                    b.train_net_apr_pct
                )
            );
        }
        assert_eq!(y.oos_funding_gross_usd, 250.);
        assert_ne!(x.oos_combined_net_usd, y.oos_combined_net_usd);
        assert_eq!(y.train_end_ms, y.test_start_ms);
        Ok(())
    }

    fn stable_pair(asset: &str, active_days: &[i64]) -> BasisCarryArchive {
        let mut pair = archive(asset, 100., 100., 100.);
        for hour in 72..96 {
            let point = CandlePoint {
                ts_ms: hour * HOUR_MS,
                close: 100.,
            };
            pair.long_candles.push(point);
            pair.short_candles.push(point);
        }
        pair.carry.end_ms = 4 * DAY_MS;
        pair.carry.days = 4;
        pair.carry.long_taker_bps = 5.;
        pair.carry.short_taker_bps = 5.;
        pair.carry.short_funding = active_days
            .iter()
            .map(|day| FundingPoint {
                ts_ms: *day * DAY_MS + HOUR_MS,
                rate: 0.01,
            })
            .collect();
        pair
    }

    #[test]
    fn carry_over_charges_kept_pairs_once_and_switches_at_full_cost() -> Result<()> {
        let mut cfg = options();
        cfg.portfolio.rank_by = RankBy::FundingApr;
        cfg.portfolio.extra_slip_bps = 4.;
        let mut archives = [stable_pair("BTC", &[0, 1, 2, 3])];
        let full = run_walk_forward_eval(&archives, &cfg)?;
        cfg.carry_over = true;
        let retained = run_walk_forward_eval(&archives, &cfg)?;
        assert_eq!(retained.folds_evaluated, 3);
        assert!((retained.total_oos_round_trip_cost_usd - 60.).abs() < 1e-9);
        assert!(
            (full.total_oos_round_trip_cost_usd - 3. * retained.total_oos_round_trip_cost_usd)
                .abs()
                < 1e-9
        );
        assert_eq!(retained.total_turnover_notional_usd, 50_000.);
        assert_eq!(retained.folds[1].oos_round_trip_cost_usd, 0.);
        assert!((retained.folds[2].oos_max_dd_bps - 3.).abs() < 1e-9);
        archives[0].carry.short_funding[1].rate = -0.02;
        archives[0].short_candles[31].close = 110.;
        let mutated = run_walk_forward_eval(&archives, &cfg)?;
        let (a, b) = (&retained.folds[0], &mutated.folds[0]);
        assert_eq!(a.allocated_capital_usd, b.allocated_capital_usd);
        assert_eq!(
            (
                &a.pair_results[0].canonical_asset,
                a.pair_results[0].train_net_apr_pct
            ),
            (
                &b.pair_results[0].canonical_asset,
                b.pair_results[0].train_net_apr_pct
            )
        );
        assert_ne!(a.oos_combined_net_usd, b.oos_combined_net_usd);

        let swapped = [stable_pair("BTC", &[0, 2]), stable_pair("ETH", &[1])];
        let rolling = run_walk_forward_eval(&swapped, &cfg)?;
        assert_eq!(
            rolling
                .folds
                .iter()
                .map(|f| f.pair_results[0].canonical_asset.as_str())
                .collect::<Vec<_>>(),
            ["BTC", "ETH", "BTC"]
        );
        cfg.carry_over = false;
        let churn = run_walk_forward_eval(&swapped, &cfg)?;
        assert_eq!(
            rolling.total_turnover_notional_usd,
            churn.total_turnover_notional_usd
        );
        assert!(
            (rolling.total_oos_round_trip_cost_usd - churn.total_oos_round_trip_cost_usd).abs()
                < 1e-9
        );
        cfg.carry_over = true;
        cfg.step_days = 2;
        assert!(run_walk_forward_eval(&swapped, &cfg).is_err());
        Ok(())
    }

    #[test]
    fn no_selection_short_span_duplicate_and_blacklist() -> Result<()> {
        let mut cfg = options();
        cfg.portfolio.min_combined_apr_pct = 100_000.;
        let report = run_walk_forward_eval(&[archive("BTC", 97., 100., 104.)], &cfg)?;
        assert_eq!(
            (
                report.folds_evaluated,
                report.total_oos_combined_net_usd,
                report.worst_fold_oos_dd_bps
            ),
            (2, 0., 0.)
        );
        assert!(report.folds.iter().all(|f| f.pair_results.is_empty()));
        cfg.test_days = 3;
        assert!(run_walk_forward_eval(&[archive("BTC", 97., 100., 104.)], &cfg).is_err());
        cfg.test_days = 1;
        assert!(run_walk_forward_eval(
            &[
                archive("BTC", 97., 100., 104.),
                archive("btc", 97., 100., 104.)
            ],
            &cfg
        )
        .is_err());
        assert!(run_walk_forward_eval(&[archive("SKHYNIX", 97., 100., 104.)], &cfg).is_err());
        Ok(())
    }
}
