use super::*;
use crate::global::{scoring::OpportunityKind, AssetClass};

fn obs(asset: &str, short: &str, depth: f64, spread: f64) -> GlobalWatchObservation {
    GlobalWatchObservation {
        canonical_asset: asset.into(),
        asset_class: AssetClass::Crypto,
        kind: OpportunityKind::PerpPerp,
        long_venue: "lighter".into(),
        short_venue: short.into(),
        l2_verified: true,
        l2_exec_spread_bps: Some(spread),
        round_trip_fee_bps: Some(6.),
        l2_net_spread_bps: Some(spread - 6.),
        l2_long_depth_usd: Some(depth + 100.),
        l2_short_depth_usd: Some(depth),
        funding_edge_per_hour_bps: Some(2.),
        indicative_funding_apr_pct: Some(10.),
        market_hours_warning: false,
        comparability_warnings: vec![],
        index_divergence_bps: None,
        fee_breakeven_hours: Some(0.),
        l2_fee_breakeven_hours: Some(0.),
    }
}

fn sample(hours: i64, verified: Vec<GlobalWatchObservation>) -> GlobalWatchSample {
    GlobalWatchSample {
        ts_ms: hours * HOUR_MS,
        ok: true,
        error: None,
        venues_ok: 2,
        venues_total: 2,
        verified,
    }
}

#[test]
fn informational_quote_mismatch_allows_entry_but_hard_warning_exits() -> Result<()> {
    let mut entry = obs("BTC", "aster", 10_000., 20.);
    entry
        .comparability_warnings
        .push("quote_currency_mismatch".into());
    let mut hazard = obs("BTC", "aster", 10_000., 19.);
    hazard
        .comparability_warnings
        .push("missing_reference_price".into());
    let mut blocked = obs("ETH", "aster", 10_000., 22.);
    blocked
        .comparability_warnings
        .push("reference_price_diverged".into());
    let r = simulate_global_shadow(
        &[sample(0, vec![entry, blocked]), sample(1, vec![hazard])],
        &ShadowConfig::default(),
    )?;
    assert_eq!(
        r.events.iter().map(|e| e.event_type).collect::<Vec<_>>(),
        ["entry", "exit"]
    );
    assert_eq!(r.closed_positions[0].reason, "comparability_hazard");
    Ok(())
}

#[test]
fn lifecycle_conserves_equity_and_skips_long_gaps() -> Result<()> {
    let mut hazard = obs("BTC", "aster", 10_000., 0.);
    hazard
        .comparability_warnings
        .push("index_oracle_diverged".into());
    let r = simulate_global_shadow(
        &[
            sample(0, vec![obs("BTC", "aster", 10_000., 20.)]),
            sample(1, vec![obs("BTC", "aster", 10_000., 10.)]),
            sample(4, vec![hazard]),
        ],
        &ShadowConfig::default(),
    )?;
    assert!(r.open_positions.is_empty());
    assert_eq!(r.closed_positions[0].reason, "comparability_hazard");
    assert_eq!(r.closed_positions[0].position.notional_usd, 10_000.);
    assert_eq!(r.skipped_gap_hours, 3.);
    assert_eq!(r.total_accrued_funding_usd, 2.);
    assert_eq!(r.total_spread_pnl_usd, 20.);
    assert_eq!(r.total_fees_slip_usd, 10.);
    assert_eq!(r.final_equity_usd, 100_012.);
    Ok(())
}

#[test]
fn split_caps_and_sticky_drawdown_block_later_entries() -> Result<()> {
    let cfg = ShadowConfig {
        max_long_venue_pct: Some(100.),
        max_short_venue_pct: Some(35.),
        max_drawdown_pct: 1.,
        ..ShadowConfig::default()
    };
    let r = simulate_global_shadow(
        &[
            sample(
                0,
                vec![
                    obs("BTC", "aster", 90_000., 20.),
                    obs("ETH", "aster", 90_000., 20.),
                    obs("SOL", "okx_perp", 90_000., 20.),
                ],
            ),
            sample(1, vec![obs("BTC", "aster", 90_000., 1000.)]),
            sample(
                2,
                vec![
                    obs("BTC", "aster", 90_000., 20.),
                    obs("NVDA", "bitget_perp", 90_000., 50.),
                ],
            ),
        ],
        &cfg,
    )?;
    assert_eq!(r.equity_curve[0].open_notional_usd, 60_000.);
    assert_eq!(
        r.open_positions
            .iter()
            .filter(|p| p.key.short_venue == "aster")
            .map(|p| p.notional_usd)
            .sum::<f64>(),
        35_000.
    );
    assert_eq!(r.circuit_tripped_ts_ms, Some(HOUR_MS));
    assert!(r.equity_curve[2].drawdown_pct < 1. && r.equity_curve[2].circuit_tripped);
    assert_eq!(
        r.events.iter().filter(|e| e.event_type == "entry").count(),
        3
    );
    assert!(
        simulate_global_shadow(&[sample(0, vec![obs("SKHYNIX", "aster", 100., 20.)])], &cfg)
            .is_err()
    );
    Ok(())
}
