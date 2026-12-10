use super::{engine::*, *};
use crate::global::{
    basis_carry::{BasisCarryArchive, CandlePoint},
    basis_portfolio::RankBy,
    carry::{CarryArchive, FundingPoint},
};
use crate::timeutil::{DAY_MS, HOUR_MS};
use anyhow::Context;
use std::collections::BTreeMap;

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
        min_entry_basis_bps: None,
        portfolio: BasisPortfolioConfig {
            max_pairs: 1,
            extra_slip_bps: 0.,
            max_combined_dd_bps: 1000.,
            ..BasisPortfolioConfig::default()
        },
    }
}

#[test]
fn skipped_new_entry_is_flat_and_cannot_carry_to_the_next_fold() -> Result<()> {
    let mut a = archive("BTC", 102., 98., 103.);
    for h in [1, 25, 49] {
        a.carry.short_funding.push(FundingPoint {
            ts_ms: h * HOUR_MS,
            rate: 0.03,
        });
    }
    let mut cfg = options();
    cfg.carry_over = true;
    cfg.portfolio.rank_by = RankBy::FundingApr;
    cfg.portfolio.extra_slip_bps = 4.;
    let legacy = run_walk_forward_eval(std::slice::from_ref(&a), &cfg)?;
    assert!(!serde_json::to_string(&legacy)?.contains("entry_basis"));
    cfg.min_entry_basis_bps = Some(400.);
    a.short_candles[50].close = 105.;
    let report = run_walk_forward_eval(&[a], &cfg)?;
    let first = &report.folds[0];
    assert_eq!(first.selected_pairs, 1);
    assert_eq!(
        first.pair_results[0].notional_usd,
        legacy.folds[0].pair_results[0].notional_usd
    );
    assert_eq!(first.entry_basis_skipped_pairs, Some(1));
    assert_eq!(first.pair_results[0].active_notional_usd, Some(0.));
    assert_eq!(
        [
            first.oos_funding_gross_usd,
            first.oos_round_trip_cost_usd,
            first.turnover_notional_usd,
            first.oos_combined_net_usd
        ],
        [0.; 4]
    );
    let second = &report.folds[1];
    assert_eq!(second.pair_results[0].added_entry_ts_ms, Some(50 * HOUR_MS));
    assert_eq!(second.oos_funding_gross_usd, 0.);
    assert_eq!(second.turnover_notional_usd, 50_000.);
    assert_eq!(second.oos_round_trip_cost_usd, 10.);
    assert_eq!(report.entry_basis_skipped_pairs, Some(1));
    assert_eq!(
        report.total_oos_combined_net_usd,
        report.total_oos_funding_gross_usd + report.total_oos_basis_pnl_usd
            - report.total_oos_round_trip_cost_usd
    );
    Ok(())
}

#[test]
fn retained_slice_marks_and_accrues_while_topup_waits() -> Result<()> {
    let mut a = archive("BTC", 102., 98., 105.);
    a.carry.short_funding.push(FundingPoint {
        ts_ms: HOUR_MS,
        rate: 0.03,
    });
    a.carry.short_funding.push(FundingPoint {
        ts_ms: 25 * HOUR_MS,
        rate: 0.01,
    });
    let mut cfg = options();
    cfg.carry_over = true;
    cfg.portfolio.extra_slip_bps = 4.;
    cfg.min_entry_basis_bps = Some(400.);
    let indexed = BTreeMap::from([(key(&a), &a)]);
    let pair = ("BTC".into(), "hl_perp".into(), "aster".into());
    let mut turnover = Turnover {
        previous: BTreeMap::from([(pair, (10_000., 0.0002))]),
        final_fold: false,
    };
    let f = fold(&indexed, 0, DAY_MS, 2 * DAY_MS, 1, &cfg, &mut turnover)?;
    assert_eq!(f.pair_results[0].added_entry_ts_ms, Some(26 * HOUR_MS));
    assert_eq!(f.oos_funding_gross_usd, 100.);
    assert_eq!(f.turnover_notional_usd, 15_000.);
    assert_eq!(f.oos_round_trip_cost_usd, 3.);
    assert!((f.oos_max_dd_bps - 70.3).abs() < 1e-9);
    assert_eq!(
        f.oos_combined_net_usd,
        f.oos_funding_gross_usd + f.oos_basis_pnl_usd - f.oos_round_trip_cost_usd
    );
    assert_eq!(
        turnover
            .previous
            .values()
            .next()
            .context("retained pair")?
            .0,
        25_000.
    );
    Ok(())
}

#[test]
fn inverse_vol_weights_use_training_marks_only() -> Result<()> {
    let mut archives = [
        archive("BTC", 99., 99., 101.),
        archive("ETH", 98., 98., 102.),
    ];
    archives[1].carry.short_venue = "lighter".into();
    for archive in &mut archives {
        archive.carry.short_funding.push(FundingPoint {
            ts_ms: HOUR_MS,
            rate: 0.001,
        });
    }
    let mut cfg = options();
    cfg.portfolio.weight_mode = super::super::basis_portfolio::WeightMode::InvVol;
    cfg.portfolio.min_regime = Some(super::super::regime::RegimeClass::Spiky);
    cfg.portfolio.max_quote_mismatch_pct = Some(25.);
    cfg.portfolio.max_pairs = 2;
    cfg.portfolio.max_per_venue_pct = 100.;
    cfg.portfolio.max_per_asset_pct = 100.;
    let before = run_walk_forward_eval(&archives, &cfg)?;
    archives[0].short_candles[25].close = 120.;
    archives[1].carry.short_funding.push(FundingPoint {
        ts_ms: DAY_MS + HOUR_MS,
        rate: 0.02,
    });
    let after = run_walk_forward_eval(&archives, &cfg)?;
    let sizes = |r: &WalkForwardReport| {
        r.folds[0]
            .pair_results
            .iter()
            .map(|p| {
                (
                    p.canonical_asset.clone(),
                    p.notional_usd,
                    p.train_hourly_vol_bps,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(sizes(&before).len(), 2);
    assert_eq!(sizes(&before), sizes(&after));
    assert_ne!(
        before.folds[0].oos_combined_net_usd,
        after.folds[0].oos_combined_net_usd
    );
    Ok(())
}

#[test]
fn persistence_and_correlation_gates_ignore_test_marks() -> Result<()> {
    let mut archives = [
        archive("BTC", 97., 100., 104.),
        archive("ETH", 97., 100., 104.),
    ];
    for a in &mut archives {
        a.carry.short_funding = (0..3)
            .map(|day| FundingPoint {
                ts_ms: day * DAY_MS + HOUR_MS,
                rate: 0.001,
            })
            .collect();
    }
    let mut cfg = options();
    cfg.portfolio.max_pairs = 2;
    cfg.portfolio.max_per_venue_pct = 100.;
    cfg.portfolio.min_persistence_pct = Some(75.);
    cfg.portfolio.max_pair_corr = Some(0.70);
    let before = run_walk_forward_eval(&archives, &cfg)?;
    archives[1].short_candles[25].close = 140.;
    archives[1].carry.short_funding[1].rate = -0.05;
    let after = run_walk_forward_eval(&archives, &cfg)?;
    assert_eq!(before.folds[0].pair_results.len(), 1);
    assert_eq!(
        before.folds[0].pair_results[0].canonical_asset,
        after.folds[0].pair_results[0].canonical_asset
    );
    assert_eq!(
        before.folds[0].allocated_capital_usd,
        after.folds[0].allocated_capital_usd
    );
    Ok(())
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
        (full.total_oos_round_trip_cost_usd - 3. * retained.total_oos_round_trip_cost_usd).abs()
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
        (rolling.total_oos_round_trip_cost_usd - churn.total_oos_round_trip_cost_usd).abs() < 1e-9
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
