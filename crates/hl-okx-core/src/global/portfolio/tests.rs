use super::*;
use crate::global::carry::FundingPoint;

fn pair(asset: &str, long: &str, short: &str, rate: f64) -> CarryArchive {
    CarryArchive {
        canonical_asset: asset.into(),
        long_venue: long.into(),
        short_venue: short.into(),
        long_symbol: asset.into(),
        short_symbol: asset.into(),
        start_ms: 0,
        end_ms: 2 * DAY_MS,
        days: 2,
        long_taker_bps: 0.,
        short_taker_bps: 0.,
        long_funding: vec![],
        short_funding: vec![
            FundingPoint { ts_ms: 1, rate },
            FundingPoint {
                ts_ms: 2,
                rate: -0.001,
            },
        ],
    }
}

#[test]
fn caps_and_chronological_accounting_conserve_capital() -> Result<()> {
    let config = PortfolioConfig {
        capital_usd: 10_000.,
        max_pairs: 3,
        ..PortfolioConfig::default()
    };
    let archives = [
        pair("BTC", "ondo_spot", "aster", 0.012),
        pair("btc", "hl_perp", "bitget_perp", 0.011),
        pair("ETH", "ondo_spot", "hl_perp", 0.010),
        pair("SOL", "aster", "hl_perp", 0.009),
        pair("ADA", "gate_perp", "ondo_perp", 0.008),
    ];
    let r = allocate_portfolio(&archives, &config)?;
    assert_eq!(r.allocations.len(), 3);
    assert_eq!(r.allocated_capital_usd, 5500.);
    assert_eq!(
        r.allocated_capital_usd + r.idle_capital_usd,
        config.capital_usd
    );
    assert!(r
        .asset_exposure
        .values()
        .all(|e| e.pct_of_capital <= 25. + 1e-9));
    assert!(r
        .venue_exposure
        .values()
        .all(|e| e.pct_of_capital <= 40. + 1e-9));
    assert_eq!(r.venue_exposure["ondo_spot"].usd, 4000.);
    assert!(r
        .excluded
        .iter()
        .any(|e| e.reasons.contains(&"asset_cap_reached")));
    assert!(r
        .excluded
        .iter()
        .any(|e| e.reasons.contains(&"max_pairs_reached")));
    assert_eq!(
        r.total_net_carry_usd,
        r.allocations.iter().map(|a| a.net_carry_usd).sum::<f64>()
    );
    assert!((r.daily_curve[1].cumulative_net_usd - r.total_net_carry_usd).abs() < 1e-9);
    assert!((r.portfolio_max_carry_dd_bps - 5.5).abs() < 1e-9);
    assert!(r.portfolio_net_return_pct < r.deployed_net_return_pct.context("deployed return")?);
    assert!(r.daily_carry_sharpe_ann.is_some());
    assert_eq!(r.csv().lines().count(), 3);
    assert!(r.csv_path.is_none());
    Ok(())
}

#[test]
fn split_caps_release_spot_custody_budget_and_limit_each_short() -> Result<()> {
    let archives = [
        pair("BTC", "ondo_spot", "aster", 0.015),
        pair("ETH", "ondo_spot", "aster", 0.014),
        pair("SOL", "ondo_spot", "aster", 0.013),
        pair("NVDA", "ondo_spot", "lighter", 0.012),
        pair("MU", "ondo_spot", "lighter", 0.011),
        pair("GOOGL", "ondo_spot", "ondo_perp", 0.010),
        pair("AAPL", "ondo_spot", "bitget_perp", 0.009),
        pair("SPY", "ondo_spot", "gate_perp", 0.008),
    ];
    let cfg = PortfolioConfig {
        max_long_venue_pct: Some(100.),
        max_short_venue_pct: Some(35.),
        ..PortfolioConfig::default()
    };
    let r = allocate_portfolio(&archives, &cfg)?;
    assert_eq!(r.long_venue_exposure["ondo_spot"].pct_of_capital, 100.);
    assert_eq!(r.short_venue_exposure["aster"].pct_of_capital, 35.);
    assert_eq!(r.short_venue_exposure["lighter"].pct_of_capital, 35.);
    assert!(r
        .excluded
        .iter()
        .any(|e| e.reasons.contains(&"short_venue_cap_reached")));
    assert!(r
        .excluded
        .iter()
        .any(|e| e.reasons.contains(&"long_venue_cap_reached")));
    for invalid in [0., -1., 101., f64::NAN, f64::INFINITY] {
        for options in [
            PortfolioConfig {
                max_long_venue_pct: Some(invalid),
                ..cfg.clone()
            },
            PortfolioConfig {
                max_short_venue_pct: Some(invalid),
                ..cfg.clone()
            },
        ] {
            assert!(allocate_portfolio(&archives, &options).is_err());
        }
    }
    Ok(())
}

#[test]
fn quality_empty_and_invalid_inputs_are_handled() -> Result<()> {
    let config = PortfolioConfig::default();
    let r = allocate_portfolio(&[pair("BTC", "ondo_spot", "aster", 0.)], &config)?;
    assert!(r.allocations.is_empty());
    assert_eq!(r.allocated_capital_usd, 0.);
    assert_eq!(r.total_net_carry_usd, 0.);
    assert_eq!(r.excluded[0].reasons, ["net_apr_below_min"]);
    assert!(r.daily_carry_sharpe_ann.is_none());
    assert!(allocate_portfolio(&[pair("SKHYNIX", "ondo_spot", "aster", 0.01)], &config).is_err());
    let invalid = PortfolioConfig {
        max_per_venue_pct: 101.,
        ..config
    };
    assert!(allocate_portfolio(&[], &invalid).is_err());
    Ok(())
}
