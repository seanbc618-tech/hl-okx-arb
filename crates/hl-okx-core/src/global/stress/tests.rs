use super::*;

fn portfolio() -> StressPortfolio {
    StressPortfolio {
        capital_usd: 100_000.,
        allocated_capital_usd: 50_000.,
        actual_span_days: 30.,
        total_funding_gross_usd: 1000.,
        total_basis_pnl_usd: -100.,
        total_round_trip_cost_usd: 200.,
        total_combined_net_usd: 700.,
        allocations: vec![StressAllocation {
            long_symbol: String::new(),
            short_symbol: String::new(),
            long_venue: "binance_spot".into(),
            short_venue: "binance_perp".into(),
            notional_usd: 50_000.,
        }],
        venue_exposure: BTreeMap::from([
            ("binance_spot".into(), Exposure { usd: 50_000. }),
            ("binance_perp".into(), Exposure { usd: 50_000. }),
        ]),
        asset_exposure: BTreeMap::from([("BTC".into(), Exposure { usd: 50_000. })]),
        hourly_curve: (0..=170)
            .rev()
            .map(|h| HourlyMark {
                ts_ms: h * HOUR_MS,
                cumulative_net_usd: -(h as f64) * 2.,
            })
            .collect(),
    }
}

#[test]
fn instrument_quote_drives_depeg_notional_and_loss_limit() -> Result<()> {
    use crate::global::{model::venue_settlement_quote, venues::VENUES};
    assert!(VENUES
        .iter()
        .all(|id| venue_settlement_quote(id.as_str()).is_some()));
    assert_eq!(venue_settlement_quote("hl_hip3_xyz"), Some("USD"));
    let mut p = portfolio();
    p.allocations[0].short_symbol = "BTCUSDC".into();
    let r = evaluate_stress(
        &p,
        StressConfig {
            max_tolerable_loss_pct: 0.4,
            ..Default::default()
        },
    )?;
    assert_eq!(r.quote_mismatch_notional_usd, 50_000.);
    assert_eq!(r.quote_mismatch_pct_of_allocated, 100.);
    let scenarios = &r.scenarios[10..];
    assert_eq!(
        scenarios.iter().map(|s| s.pnl_usd).collect::<Vec<_>>(),
        [-250., -500., -1000.]
    );
    assert_eq!(scenarios[0].within_loss_limit, Some(true));
    assert_eq!(scenarios[1].within_loss_limit, Some(false));
    Ok(())
}

#[test]
fn zero_tail_loss_formats_without_negative_zero() -> Result<()> {
    let mut p = portfolio();
    for (i, mark) in p.hourly_curve.iter_mut().rev().enumerate() {
        mark.cumulative_net_usd = i as f64;
    }
    let md = evaluate_stress(&p, StressConfig::default())?.markdown()?;
    assert!(md
        .lines()
        .any(|l| l.starts_with("| 168h |") && l.ends_with("| 0.00 | 0.00 |")));
    assert!(!md.contains("-0.00"));
    Ok(())
}

#[test]
fn exact_scenarios_tie_break_and_tail_endpoints() -> Result<()> {
    let r = evaluate_stress(&portfolio(), StressConfig::default())?;
    assert_eq!(
        r.largest_venue.context("largest venue")?.name,
        "binance_perp"
    );
    let values: Vec<_> = r.scenarios.iter().map(|s| s.pnl_usd).collect();
    assert_eq!(
        values,
        [
            200.,
            -5000. * (7. / 365.),
            -250.,
            -500.,
            -1000.,
            500.,
            300.,
            -5000.,
            -12500.,
            -50000.,
            0.,
            0.,
            0.
        ]
    );
    assert_eq!(r.scenarios[4].remaining_collateral_usd, Some(24_000.));
    assert_eq!(r.scenarios[0].delta_vs_baseline_usd, Some(-500.));
    assert!(r.market_shocks_within_limit);
    for (h, tail) in [
        (1, r.historical_tails.worst_1h),
        (24, r.historical_tails.worst_24h),
        (168, r.historical_tails.worst_168h),
    ] {
        let tail = tail.context("missing tail")?;
        assert_eq!((tail.start_ms, tail.end_ms), (0, h * HOUR_MS));
        assert_eq!(tail.pnl_usd, -2. * h as f64);
    }
    Ok(())
}

#[test]
fn empty_portfolio_and_invalid_inputs() -> Result<()> {
    let p: StressPortfolio = serde_json::from_str(
        r#"{"capital_usd":1000,"allocated_capital_usd":0,"actual_span_days":0,
        "total_funding_gross_usd":0,"total_basis_pnl_usd":0,"total_round_trip_cost_usd":0,"total_combined_net_usd":0,
        "allocations":[],"venue_exposure":{},"asset_exposure":{}}"#,
    )?;
    let r = evaluate_stress(&p, StressConfig::default())?;
    assert!(r.scenarios.iter().all(|s| s.pnl_usd == 0.));
    assert!(r.largest_venue.is_none() && r.historical_tails.worst_168h.is_none());
    assert!(evaluate_stress(
        &p,
        StressConfig {
            assumed_leverage: f64::NAN,
            ..StressConfig::default()
        }
    )
    .is_err());
    assert!(evaluate_stress(
        &p,
        StressConfig {
            max_tolerable_loss_pct: 101.,
            ..StressConfig::default()
        }
    )
    .is_err());
    assert!(serde_json::from_str::<StressPortfolio>("{}").is_err());
    let mut broken = portfolio();
    broken.hourly_curve.push(broken.hourly_curve[0].clone());
    assert!(evaluate_stress(&broken, StressConfig::default()).is_err());
    Ok(())
}
