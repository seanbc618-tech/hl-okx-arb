use super::*;

fn pos(asset: &str, usd: f64) -> PositionSpec {
    PositionSpec {
        canonical_asset: asset.into(),
        long_venue: " OKX_PERP ".into(),
        short_venue: "lighter".into(),
        notional_usd: usd,
    }
}

#[test]
fn spot_short_target_rejected_but_existing_short_can_close() -> Result<()> {
    let p = PositionSpec {
        canonical_asset: "BTC".into(),
        long_venue: "hl_perp".into(),
        short_venue: "bingx_spot".into(),
        notional_usd: 10_000.,
    };
    let cfg = RebalanceConfig::default();
    assert!(plan_rebalance(&[], std::slice::from_ref(&p), None, &cfg).is_err());
    let report = plan_rebalance(&[p], &[], None, &cfg)?;
    assert_eq!(report.instructions[0].action, RebalanceAction::Close);
    Ok(())
}

#[test]
fn live_carry_gates_only_block_increased_risk() -> Result<()> {
    let current = [pos("NVDA", 1000.)];
    let target = [pos("ETH", 1000.), pos("BTC", 1000.)];
    let gate = LiveGate {
        l2_verified: true,
        min_depth_usd: Some(2000.),
        has_hard_hazard: false,
        market_hours_warning: false,
        round_trip_fee_bps: None,
        indicative_funding_apr_pct: Some(-9.21),
        l2_exec_spread_bps: Some(2.),
        l2_fee_breakeven_hours: Some(24.),
    };
    let gates = BTreeMap::from([
        (key("NVDA", "okx_perp", "lighter")?, gate.clone()),
        (key("BTC", "okx_perp", "lighter")?, gate.clone()),
        (
            key("ETH", "okx_perp", "lighter")?,
            LiveGate {
                indicative_funding_apr_pct: Some(5.),
                l2_exec_spread_bps: Some(-50.),
                l2_fee_breakeven_hours: Some(240.),
                ..gate
            },
        ),
    ]);
    let cfg = RebalanceConfig {
        min_live_apr_pct: Some(2.),
        max_live_breakeven_hours: Some(168.),
        ..Default::default()
    };
    let r = plan_rebalance(&current, &target, Some(&gates), &cfg)?;
    assert_eq!(r.instructions[0].action, RebalanceAction::Close);
    assert_eq!(r.instructions[1].reasons, ["live_apr_below_min"]);
    assert_eq!(r.instructions[2].reasons, ["live_breakeven_above_max"]);
    assert_eq!(
        plan_rebalance(&[], &target, None, &cfg)?.instructions[0].action,
        RebalanceAction::Blocked
    );
    Ok(())
}
#[test]
fn entry_spread_gate_blocks_only_risk_increases() -> Result<()> {
    let cfg = RebalanceConfig {
        min_live_exec_spread_bps: Some(-2.),
        ..Default::default()
    };
    for (spread, expected) in [
        (Some(-50.), RebalanceAction::Blocked),
        (None, RebalanceAction::Blocked),
        (Some(-2.), RebalanceAction::Open),
        (Some(0.), RebalanceAction::Open),
    ] {
        let gates = BTreeMap::from([(
            key("BTC", "okx_perp", "lighter")?,
            LiveGate {
                l2_verified: true,
                min_depth_usd: Some(5000.),
                has_hard_hazard: false,
                market_hours_warning: false,
                round_trip_fee_bps: None,
                indicative_funding_apr_pct: None,
                l2_fee_breakeven_hours: None,
                l2_exec_spread_bps: spread,
            },
        )]);
        let report = plan_rebalance(&[], &[pos("BTC", 2000.)], Some(&gates), &cfg)?;
        assert_eq!(report.instructions[0].action, expected);
        if expected == RebalanceAction::Blocked {
            assert_eq!(
                report.instructions[0].reasons,
                ["live_exec_spread_below_min"]
            );
            assert_eq!(report.total_turnover_usd, 0.);
            assert_eq!(report.total_estimated_cost_usd, 0.);
        }
        for (target, action) in [
            (0., RebalanceAction::Close),
            (1000., RebalanceAction::Decrease),
        ] {
            assert_eq!(
                plan_rebalance(
                    &[pos("BTC", 2000.)],
                    &[pos("BTC", target)],
                    Some(&gates),
                    &cfg
                )?
                .instructions[0]
                    .action,
                action
            );
        }
    }
    let report = plan_rebalance(&[], &[pos("BTC", 2000.)], None, &cfg)?;
    assert!(report.instructions[0]
        .reasons
        .contains(&"live_exec_spread_below_min"));
    Ok(())
}

#[test]
fn duplicate_scan_rows_merge_conservatively_in_either_order() {
    let good = LiveGate {
        l2_verified: true,
        min_depth_usd: Some(25_000.),
        has_hard_hazard: false,
        market_hours_warning: false,
        round_trip_fee_bps: Some(10.),
        indicative_funding_apr_pct: Some(5.),
        l2_exec_spread_bps: Some(2.),
        l2_fee_breakeven_hours: Some(24.),
    };
    let risky = LiveGate {
        l2_verified: false,
        min_depth_usd: Some(5_000.),
        has_hard_hazard: true,
        market_hours_warning: true,
        round_trip_fee_bps: Some(18.),
        indicative_funding_apr_pct: Some(-9.21),
        l2_exec_spread_bps: Some(-50.),
        l2_fee_breakeven_hours: Some(240.),
    };
    for (mut first, second) in [(good.clone(), risky.clone()), (risky, good)] {
        first.merge(&second);
        assert!(!first.l2_verified && first.has_hard_hazard && first.market_hours_warning);
        assert_eq!(first.min_depth_usd, Some(5_000.));
        assert_eq!(first.round_trip_fee_bps, Some(18.));
        assert_eq!(first.indicative_funding_apr_pct, Some(-9.21));
        assert_eq!(first.l2_fee_breakeven_hours, Some(240.));
        assert_eq!(first.l2_exec_spread_bps, Some(-50.));
        first.merge(&LiveGate {
            min_depth_usd: None,
            indicative_funding_apr_pct: None,
            l2_exec_spread_bps: None,
            l2_fee_breakeven_hours: None,
            ..second
        });
        assert_eq!(first.min_depth_usd, None);
        assert_eq!(first.indicative_funding_apr_pct, None);
        assert_eq!(first.l2_fee_breakeven_hours, None);
        assert_eq!(first.l2_exec_spread_bps, None);
    }
}

#[test]
fn prioritizes_reductions_and_preserves_exact_costs() -> Result<()> {
    let cfg = RebalanceConfig {
        max_turnover_usd: Some(900.),
        ..Default::default()
    };
    let current = [pos("btc", 300.), pos("ETH", 800.)];
    let target = [pos("eth", 600.), pos("SOL", 1000.)];
    let report = plan_rebalance(&current, &target, None, &cfg)?;
    let rows = &report.instructions;
    assert_eq!(rows[0].action, RebalanceAction::Close);
    assert_eq!(rows[1].reasons, ["below_min_trade_deadband"]);
    assert_eq!(rows[2].action, RebalanceAction::Open);
    assert_eq!(rows[2].planned_delta_usd, 600.);
    assert_eq!(rows[2].reasons, ["clipped_by_max_turnover"]);
    assert_eq!(report.total_turnover_usd, 900.);
    assert_eq!(report.planned_post_notional_usd, 1400.);
    assert!((report.total_estimated_cost_usd - 0.63).abs() < 1e-12);
    let partial = plan_rebalance(&[pos("BTC", 1000.)], &[], None, &cfg)?;
    assert_eq!(partial.instructions[0].action, RebalanceAction::Decrease);
    assert_eq!(partial.instructions[0].post_notional_usd, 100.);
    Ok(())
}

#[test]
fn live_gates_block_only_new_risk() -> Result<()> {
    let current = [pos("BTC", 50.)];
    let target = [pos("ETH", 1000.), pos("SOL", 1000.)];
    let gate = LiveGate {
        l2_verified: false,
        min_depth_usd: Some(900.),
        has_hard_hazard: true,
        market_hours_warning: true,
        round_trip_fee_bps: None,
        indicative_funding_apr_pct: None,
        l2_exec_spread_bps: None,
        l2_fee_breakeven_hours: None,
    };
    let gates = BTreeMap::from([
        (key("btc", "okx_perp", "lighter")?, gate.clone()),
        (key("eth", "okx_perp", "lighter")?, gate),
    ]);
    let cfg = RebalanceConfig::default();
    let report = plan_rebalance(&current, &target, Some(&gates), &cfg)?;
    let rows = &report.instructions;
    assert_eq!(rows[0].action, RebalanceAction::Close);
    assert_eq!(rows[1].action, RebalanceAction::Blocked);
    assert_eq!(
        rows[1].reasons,
        [
            "l2_not_verified",
            "comparability_hazard",
            "market_hours_warning",
            "insufficient_l2_depth"
        ]
    );
    assert_eq!(rows[2].reasons, ["missing_in_live_scan"]);
    assert!(plan_rebalance(&[], &[pos("SKHYNIX", 0.)], None, &cfg).is_err());
    assert!(plan_rebalance(&[], &[pos("eth", 1.), pos("ETH", 2.)], None, &cfg).is_err());
    assert!(plan_rebalance(&[], &[pos("eth", f64::NAN)], None, &cfg).is_err());
    Ok(())
}
