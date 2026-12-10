use super::*;

fn route() -> (PaperTarget, PaperLegObservation) {
    (
        PaperTarget {
            canonical_asset: "BTC".into(),
            long_venue: "binance_spot".into(),
            short_venue: "hl_perp".into(),
            target_notional_usd: 20_000.,
        },
        PaperLegObservation {
            canonical_asset: "BTC".into(),
            long_venue: "binance_spot".into(),
            short_venue: "hl_perp".into(),
            ready: true,
            l2_verified: true,
            long_entry_vwap: Some(100.),
            short_entry_vwap: Some(100.),
            long_exit_vwap: Some(100.),
            short_exit_vwap: Some(100.),
            live_exec_spread_bps: Some(0.),
            live_funding_apr_pct: Some(10.),
            long_fee_bps: Some(10.),
            short_fee_bps: Some(5.),
            warnings: vec!["quote_currency_mismatch".into()],
            issues: vec![],
        },
    )
}

#[test]
fn lifecycle_reconciles_spread_funding_and_fees() -> Result<()> {
    let (mut target, mut obs) = route();
    let mut engine = GlobalPaperEngine::new(GlobalPaperConfig::default())?;
    assert_eq!(
        engine.step(0, std::slice::from_ref(&target), std::slice::from_ref(&obs))?[0].kind,
        PaperActionKind::Open
    );
    obs.long_exit_vwap = Some(101.);
    target.target_notional_usd = 10_000.;
    let events = engine.step(900_000, &[target], std::slice::from_ref(&obs))?;
    assert_eq!(events[0].kind, PaperActionKind::FundingAccrual);
    assert_eq!(events[1].kind, PaperActionKind::Reduce);
    assert!((events[1].pnl_usd - 100.).abs() < 1e-9);
    let funding = 20_000. * 0.10 * (900. / 31_536_000.);
    let events = engine.step(3_000_000, &[], &[obs])?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, PaperActionKind::Close);
    let s = engine.state();
    assert!((s.realized_funding_usd - funding).abs() < 1e-9);
    assert!((s.total_fees_usd - 68.).abs() < 1e-9);
    assert!((s.equity_usd - (100_000. + 200. + funding - 68.)).abs() < 1e-9);
    assert!(s.positions.is_empty());
    Ok(())
}

#[test]
fn forced_exits_do_not_reopen_on_the_same_poll() -> Result<()> {
    for reason in ["comparability_hazard", "funding_flip", "position_drawdown"] {
        let (target, mut obs) = route();
        let mut engine = GlobalPaperEngine::new(GlobalPaperConfig::default())?;
        engine.step(0, std::slice::from_ref(&target), std::slice::from_ref(&obs))?;
        match reason {
            "comparability_hazard" => obs.warnings.push("missing_reference_price".into()),
            "funding_flip" => obs.live_funding_apr_pct = Some(-3.),
            _ => obs.long_exit_vwap = Some(99.),
        }
        let events = engine.step(0, &[target], &[obs])?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, PaperActionKind::Close);
        assert_eq!(events[0].reason, reason);
    }
    Ok(())
}

#[test]
fn hard_circuit_remains_sticky_after_midnight_and_restore() -> Result<()> {
    let (target, mut obs) = route();
    let cfg = GlobalPaperConfig::default();
    let mut engine = GlobalPaperEngine::new(cfg.clone())?;
    engine.step(0, std::slice::from_ref(&target), std::slice::from_ref(&obs))?;
    obs.long_exit_vwap = Some(50.);
    let events = engine.step(1, std::slice::from_ref(&target), std::slice::from_ref(&obs))?;
    assert!(events
        .iter()
        .any(|e| e.kind == PaperActionKind::HardCircuit));
    assert!(engine.state().positions.is_empty());
    let image = serde_json::to_vec(engine.state())?;
    let mut restored = GlobalPaperEngine::from_state(cfg, serde_json::from_slice(&image)?)?;
    obs.long_exit_vwap = Some(100.);
    let run = |e: &mut GlobalPaperEngine| {
        e.step(
            86_400_000,
            std::slice::from_ref(&target),
            std::slice::from_ref(&obs),
        )
    };
    assert_eq!(
        serde_json::to_vec(&run(&mut engine)?)?,
        serde_json::to_vec(&run(&mut restored)?)?
    );
    assert_eq!(
        serde_json::to_vec(restored.state())?,
        serde_json::to_vec(engine.state())?
    );
    assert!(restored.state().hard_circuit && restored.state().positions.is_empty());
    Ok(())
}

#[test]
fn invalid_targets_and_restores_are_transactional() -> Result<()> {
    let (mut target, obs) = route();
    let cfg = GlobalPaperConfig::default();
    let mut engine = GlobalPaperEngine::new(cfg.clone())?;
    for asset in ["SKHYNIX", "SKHX", "SKHY"] {
        target.canonical_asset = asset.into();
        assert!(engine
            .step(0, std::slice::from_ref(&target), std::slice::from_ref(&obs))
            .is_err());
    }
    target.canonical_asset = "BTC".into();
    target.short_venue = "okx_spot".into();
    assert!(engine.step(0, &[target], &[obs]).is_err());
    assert_eq!(engine.state().poll_count, 0);
    let mut bad = engine.state().clone();
    bad.equity_usd += 1.;
    assert!(GlobalPaperEngine::from_state(cfg, bad).is_err());
    Ok(())
}

#[test]
fn open_state_json_roundtrip_preserves_following_execution() -> Result<()> {
    let (mut target, mut obs) = route();
    let cfg = GlobalPaperConfig::default();
    let mut a = GlobalPaperEngine::new(cfg.clone())?;
    a.step(0, std::slice::from_ref(&target), std::slice::from_ref(&obs))?;
    obs.long_exit_vwap = Some(100.1);
    a.step(
        10_000,
        std::slice::from_ref(&target),
        std::slice::from_ref(&obs),
    )?;
    let mut b = GlobalPaperEngine::from_state(
        cfg,
        serde_json::from_slice(&serde_json::to_vec(a.state())?)?,
    )?;
    target.target_notional_usd -= 2_345.;
    let step = |e: &mut GlobalPaperEngine| {
        e.step(
            20_000,
            std::slice::from_ref(&target),
            std::slice::from_ref(&obs),
        )
    };
    assert_eq!(
        serde_json::to_vec(&step(&mut a)?)?,
        serde_json::to_vec(&step(&mut b)?)?
    );
    assert_eq!(
        serde_json::to_vec(a.state())?,
        serde_json::to_vec(b.state())?
    );
    Ok(())
}
