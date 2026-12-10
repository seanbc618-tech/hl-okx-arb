use super::*;
use crate::{
    global::{basis_carry::CandlePoint, carry::CarryArchive, regime::classify_archive_regime},
    timeutil::{DAY_MS, HOUR_MS},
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
