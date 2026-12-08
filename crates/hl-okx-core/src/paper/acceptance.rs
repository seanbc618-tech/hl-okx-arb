use super::{
    engine::{Engine, State},
    execution::execute,
    market::{Market, Markets},
};
use crate::{
    signals::Snapshot,
    types::{Book, Level},
    Config,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

pub(crate) fn fixture(ts: i64, okx: f64, hl: f64) -> Markets {
    let book = |mid: f64| Book {
        bids: vec![Level {
            px: mid * 0.99998,
            sz_base: 1000.,
        }],
        asks: vec![Level {
            px: mid * 1.00002,
            sz_base: 1000.,
        }],
        ts_ms: Some(ts),
        request_sent_ms: Some(ts),
    };
    let ob = book(okx);
    let hb = book(hl);
    [(
        "BTC".into(),
        Market {
            snap: Snapshot {
                coin: "BTC".into(),
                ts_ms: ts,
                okx_bid: okx * 0.99998,
                okx_ask: okx * 1.00002,
                okx_mid: okx,
                okx_index: Some(okx),
                okx_mark: Some(okx),
                hl_bid: hl * 0.99998,
                hl_ask: hl * 1.00002,
                hl_mid: hl,
                hl_oracle: Some(hl),
                hl_mark: Some(hl),
                okx_book: ob,
                hl_book: hb,
                okx_funding_rate: Some(0.0),
                okx_funding_time_ms: None,
                okx_interval_hours: Some(8.0),
                hl_funding_hourly: Some(0.0),
                usdc_usdt_mid: Some(1.),
            },
            settled_okx: Default::default(),
            settled_hl: Default::default(),
            previous_okx_time: None,
            okx_mark_ms: Some(ts),
            hl_oracle_ms: Some(ts),
            okx_tiers: vec![
                json!({"minSz":"0","maxSz":"1000000","mmr":"0.005","imr":"0.01","maxLever":"100"}),
            ],
            hl_tiers: vec![json!({"lowerBound":"0","maxLeverage":50})],
        },
    )]
    .into()
}

pub fn check(cfg: &Config) -> Result<Value> {
    let mut cfg = cfg.clone();
    cfg.strategy = "hl_okx_basis".into();
    let start = 60_000;
    let mut engine = Engine::new(cfg.clone(), None, start)?;
    for n in 0..120 {
        let ts = start + n * 5000;
        engine.step(&fixture(ts, 100., 100.), ts)?;
    }
    ensure!(
        engine.state.portfolio.positions.is_empty(),
        "flat replay opened exposure"
    );
    let ts = start + 120 * 5000;
    let edge = fixture(ts, 99.5, 100.);
    let first = &edge.get("BTC").context("missing edge fixture")?.snap;
    ensure!(
        execute(first, true, 10., &cfg, 0, 0, false).hedged,
        "book fill failed"
    );
    for (send, fill, forced) in [
        (0, 0, true),
        (cfg.risk.second_leg_send_deadline_ms + 1, 0, false),
        (0, cfg.risk.second_leg_fill_deadline_ms + 1, false),
    ] {
        let outcome = execute(first, true, 10., &cfg, send, fill, forced);
        ensure!(
            !outcome.hedged
                && !outcome.residual
                && outcome.fills.len() == 2
                && outcome.fills[0].buy != outcome.fills[1].buy,
            "one-leg flatten failed"
        );
    }
    let mut thin = fixture(ts, 99.5, 100.);
    let snap = &mut thin.get_mut("BTC").context("missing BTC fixture")?.snap;
    snap.okx_book
        .asks
        .first_mut()
        .context("missing fixture ask")?
        .sz_base = 20.;
    snap.okx_book.bids.clear();
    let outcome = execute(snap, true, 10., &cfg, 0, 0, true);
    ensure!(
        !outcome.hedged && outcome.residual && outcome.fills.len() == 1,
        "simulator lost unresolved exposure"
    );
    engine.step(&edge, ts)?;
    ensure!(
        engine.state.portfolio.positions.is_empty(),
        "entered before confirmation"
    );
    let ts = ts + 5000;
    engine.step(&fixture(ts, 99.5, 100.), ts)?;
    ensure!(
        engine.state.portfolio.positions.contains_key("BTC"),
        "confirmed entry failed"
    );
    let mut concurrent = Engine::new(cfg.clone(), None, start)?;
    for at in [start, start + 10_000] {
        let mut markets = fixture(at, 99.5, 100.);
        let mut eth = fixture(at, 99.5, 100.)
            .remove("BTC")
            .context("missing BTC fixture")?;
        eth.snap.coin = "ETH".into();
        markets.insert("ETH".into(), eth);
        concurrent.step(&markets, at)?;
    }
    let wallet = &concurrent.state.portfolio;
    ensure!(
        !wallet.positions.is_empty(),
        "default cadence never entered"
    );
    let leverage_okx = wallet
        .positions
        .values()
        .map(|p| p.qty * p.okx_entry_px)
        .sum::<f64>()
        / wallet.okx_usdt;
    let leverage_hl = wallet
        .positions
        .values()
        .map(|p| p.qty * p.hl_entry_px)
        .sum::<f64>()
        / wallet.hl_usdc;
    ensure!(
        leverage_okx <= cfg.leverage && leverage_hl <= cfg.leverage,
        "same-cycle collateral reused"
    );
    let settlement = crate::timeutil::HOUR_MS;
    let mut settled = fixture(settlement, 99.5, 100.);
    let funding_market = settled.get_mut("BTC").context("missing BTC fixture")?;
    funding_market.previous_okx_time = Some(settlement);
    funding_market.settled_okx.insert(settlement, 0.0001);
    funding_market.settled_hl.insert(settlement, 0.0002);
    let snap = &mut funding_market.snap;
    snap.okx_funding_time_ms = Some(settlement + 8 * crate::timeutil::HOUR_MS);
    snap.okx_funding_rate = Some(0.009);
    snap.hl_funding_hourly = Some(0.009);
    let qty = engine
        .state
        .portfolio
        .positions
        .get("BTC")
        .context("missing confirmed BTC position")?
        .qty;
    let expected = qty * (100. * 0.0002 - 99.5 * 0.0001);
    engine.step(&settled, settlement)?;
    engine.step(&settled, settlement)?;
    ensure!(
        (engine.state.portfolio.funding - expected).abs() < 1e-10,
        "funding sign, unit or duplicate settlement"
    );
    let ts = settlement;
    let state: State = serde_json::from_value(serde_json::to_value(&engine.state)?)?;
    let mut engine = Engine::new(cfg, Some(state), ts)?;
    let ts = ts + 5000;
    engine.step(&fixture(ts, 97., 100.), ts)?;
    ensure!(
        engine.state.portfolio.positions.is_empty(),
        "single-trade stop failed"
    );
    ensure!(
        engine
            .events
            .iter()
            .any(|e| e["reason"] == "single_trade_loss"),
        "missing single-trade stop event"
    );
    let mut risk = crate::risk::RiskState::new(&engine.cfg);
    risk.roll_day("day-one", engine.cfg.capital_usd);
    risk.observe_equity(engine.cfg.capital_usd * 0.9);
    risk.roll_day("day-two", engine.cfg.capital_usd);
    ensure!(
        risk.hard_circuit && risk.soft_circuit && !risk.can_open().0,
        "circuit reset across day boundary"
    );
    let mut banned = fixture(ts, 99.5, 100.);
    let snap = &mut banned.get_mut("BTC").context("missing BTC fixture")?.snap;
    snap.coin = "SKHYNIX".into();
    ensure!(
        crate::universe::is_banned_from_cfg(&snap.coin, &engine.cfg)
            && crate::signals::evaluate_entry(snap, &engine.cfg, ts).action == "reject",
        "blacklist"
    );
    Ok(
        json!({"ok":true,"aggregate_entry_leverage":{"okx":leverage_okx,"hl":leverage_hl},"flat_heartbeats":120,"confirmation":true,"one_leg_send_fill_and_rejection":true,"unresolved_exposure_detected":true,"state_round_trip":true,"single_trade_stop":true,"funding_once":true,"sticky_circuit":true,"blacklist":true}),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn deterministic_paper_acceptance() {
        let cfg = crate::config::load_config(None).unwrap();
        super::check(&cfg).unwrap();
    }
    #[test]
    fn delayed_settlement_survives_exit_and_restart() {
        use super::*;
        let cfg = crate::config::load_config(None).unwrap();
        let boundary = crate::timeutil::HOUR_MS;
        let mut engine = Engine::new(cfg.clone(), None, boundary - 100_000).unwrap();
        for ts in [boundary - 100_000, boundary - 90_000] {
            let mut m = fixture(ts, 99.5, 100.);
            m.get_mut("BTC").unwrap().snap.okx_funding_time_ms = Some(boundary);
            engine.step(&m, ts).unwrap();
        }
        let qty = engine.state.portfolio.positions["BTC"].qty;
        let ts = boundary + 1000;
        let mut m = fixture(ts, 100., 100.);
        m.get_mut("BTC").unwrap().snap.okx_funding_time_ms =
            Some(boundary + 8 * crate::timeutil::HOUR_MS);
        engine.step(&m, ts).unwrap();
        assert!(engine.state.portfolio.positions.is_empty());
        assert_eq!(engine.state.portfolio.funding, 0.);
        let saved = serde_json::to_value(&engine.state).unwrap();
        let mut resumed =
            Engine::new(cfg, Some(serde_json::from_value(saved).unwrap()), ts).unwrap();
        m.get_mut("BTC")
            .unwrap()
            .settled_okx
            .insert(boundary, 0.0007);
        for t in [ts + 1000, ts + 2000] {
            resumed.step(&m, t).unwrap();
        }
        assert!((resumed.state.portfolio.funding + qty * 100. * 0.0007).abs() < 1e-10);
        assert_eq!(
            resumed
                .events
                .iter()
                .filter(|e| e["type"] == "funding_okx")
                .count(),
            1
        );
    }

    #[test]
    fn okx_boundary_mark_tolerates_modest_host_clock_skew() {
        use super::*;
        let cfg = crate::config::load_config(None).unwrap();
        let boundary = crate::timeutil::HOUR_MS;
        let mut engine = Engine::new(cfg, None, boundary - 100_000).unwrap();
        for ts in [boundary - 100_000, boundary - 90_000] {
            let mut m = fixture(ts, 99.5, 100.);
            m.get_mut("BTC").unwrap().snap.okx_funding_time_ms = Some(boundary);
            engine.step(&m, ts).unwrap();
        }
        let qty = engine.state.portfolio.positions["BTC"].qty;
        // Simulate local clock lagging OKX server timestamp by 1.5s.
        let local_now = boundary + 500;
        let mut m = fixture(local_now, 99.5, 100.);
        let btc = m.get_mut("BTC").unwrap();
        btc.okx_mark_ms = Some(boundary + 2_000);
        btc.settled_okx.insert(boundary, 0.0005);
        btc.snap.okx_funding_time_ms = Some(boundary + 8 * crate::timeutil::HOUR_MS);
        engine.step(&m, local_now).unwrap();
        assert!((engine.state.portfolio.funding + qty * 99.5 * 0.0005).abs() < 1e-10);
        assert!(engine
            .events
            .iter()
            .all(|e| e["reason"] != "missing_boundary_mark"));
    }

    #[test]
    fn paper_rejects_directional_and_cross_venue_strategies() {
        use super::*;
        let base = crate::config::load_config(None).unwrap();
        for name in [
            "grid",
            "ma_trend",
            "cross_venue_basis",
            "okx_perp_vs_expiry",
        ] {
            let mut cfg = base.clone();
            cfg.strategy = name.into();
            assert!(
                Engine::new(cfg, None, 60_000).is_err(),
                "{name} should be rejected in paper mode"
            );
        }
    }

    #[test]
    fn thin_book_skips_open_instead_of_flattening_one_leg() {
        use super::*;
        let mut cfg = crate::config::load_config(None).unwrap();
        cfg.strategy = "confirmed_hl_okx_basis".into();
        let mut engine = Engine::new(cfg, None, 60_000).unwrap();
        // confirmed_hl_okx_basis needs two consecutive bars above threshold; provide thin HL book
        // so opening_qty preview fails to hedge and skips cleanly with zero fees lost.
        for ts in [60_000, 70_000, 80_000] {
            let mut m = fixture(ts, 99.0, 100.);
            m.get_mut("BTC").unwrap().snap.hl_book.bids[0].sz_base = 0.001;
            engine.step(&m, ts).unwrap();
        }
        assert!(engine.state.portfolio.positions.is_empty());
        assert_eq!(engine.state.portfolio.fees, 0.0);
        assert!(engine.events.iter().all(|e| e["type"] != "exec"));
    }

    #[test]
    fn expired_pending_okx_emits_gap_and_clears() {
        use super::*;
        let cfg = crate::config::load_config(None).unwrap();
        let boundary = crate::timeutil::HOUR_MS;
        let mut engine = Engine::new(cfg, None, boundary - 100_000).unwrap();
        for ts in [boundary - 100_000, boundary - 90_000] {
            let mut m = fixture(ts, 99.5, 100.);
            m.get_mut("BTC").unwrap().snap.okx_funding_time_ms = Some(boundary);
            engine.step(&m, ts).unwrap();
        }
        let ts = boundary + 1000;
        let mut m = fixture(ts, 100., 100.);
        m.get_mut("BTC").unwrap().snap.okx_funding_time_ms =
            Some(boundary + 8 * crate::timeutil::HOUR_MS);
        engine.step(&m, ts).unwrap();
        assert!(!engine.settlement_coins().is_empty());
        let later = boundary + 8 * crate::timeutil::DAY_MS;
        let m_later = fixture(later, 100., 100.);
        engine.step(&m_later, later).unwrap();
        assert!(engine.settlement_coins().is_empty());
        assert!(engine
            .events
            .iter()
            .any(|e| e["reason"] == "settlement_history_expired"));
    }

    #[test]
    fn delayed_hl_settlement_survives_exit_and_restart() {
        use super::*;
        let cfg = crate::config::load_config(None).unwrap();
        let boundary = crate::timeutil::HOUR_MS;
        let mut engine = Engine::new(cfg.clone(), None, boundary - 100_000).unwrap();
        for ts in [boundary - 100_000, boundary - 90_000] {
            let m = fixture(ts, 99.5, 100.);
            engine.step(&m, ts).unwrap();
        }
        let qty = engine.state.portfolio.positions["BTC"].qty;
        // Cross UTC hour boundary with a different predicted HL rate; realized HL rate not published yet.
        let ts = boundary + 1000;
        let mut m = fixture(ts, 100., 100.);
        m.get_mut("BTC").unwrap().snap.hl_funding_hourly = Some(0.009);
        engine.step(&m, ts).unwrap();
        assert!(engine.state.portfolio.positions.is_empty());
        assert_eq!(engine.state.portfolio.funding, 0.);
        assert_eq!(engine.state.pending_hl_len(), 1);
        let saved = serde_json::to_value(&engine.state).unwrap();
        let mut resumed =
            Engine::new(cfg, Some(serde_json::from_value(saved).unwrap()), ts).unwrap();
        m.get_mut("BTC")
            .unwrap()
            .settled_hl
            .insert(boundary, 0.0004);
        for t in [ts + 1000, ts + 2000] {
            resumed.step(&m, t).unwrap();
        }
        assert!((resumed.state.portfolio.funding - qty * 100. * 0.0004).abs() < 1e-10);
        assert_eq!(resumed.state.pending_hl_len(), 0);
        assert_eq!(
            resumed
                .events
                .iter()
                .filter(|e| e["type"] == "funding_hl")
                .count(),
            1
        );
    }

    #[test]
    fn hard_circuit_logs_pending_close_when_snapshot_missing() {
        use super::*;
        let cfg = crate::config::load_config(None).unwrap();
        let mut engine = Engine::new(cfg, None, 60_000).unwrap();
        for ts in [60_000, 70_000] {
            engine.step(&fixture(ts, 99.5, 100.), ts).unwrap();
        }
        assert!(engine.state.portfolio.positions.contains_key("BTC"));
        engine.state.risk.hard_circuit = true;
        engine.state.risk.hard_reason = "test_hard".into();
        // Step with only ETH snapshot (BTC missing) -> should log hard_circuit_pending_close.
        let mut eth_only = fixture(80_000, 100., 100.);
        let mut eth = eth_only.remove("BTC").unwrap();
        eth.snap.coin = "ETH".into();
        eth_only.insert("ETH".into(), eth);
        engine.step(&eth_only, 80_000).unwrap();
        assert!(engine.state.portfolio.positions.contains_key("BTC"));
        assert!(engine
            .events
            .iter()
            .any(|e| e["type"] == "hard_circuit_pending_close" && e["coins"] == json!(["BTC"])));
        // Next step with BTC snapshot present -> closes BTC immediately.
        engine.step(&fixture(90_000, 100., 100.), 90_000).unwrap();
        assert!(engine.state.portfolio.positions.is_empty());
    }
}

#[cfg(test)]
mod entry_funding_tests {
    use super::*;
    use crate::{signals::evaluate_entry, timeutil::HOUR_MS};

    #[test]
    fn entry_counts_only_next_settlements_inside_hold_window() -> Result<()> {
        let mut cfg = crate::config::load_config(None)?;
        let now = HOUR_MS / 2;
        let mut markets = fixture(now, 100., 100.);
        let snap = &mut markets.get_mut("BTC").unwrap().snap;
        snap.hl_funding_hourly = Some(0.003);
        snap.okx_funding_rate = Some(-0.002);
        snap.okx_funding_time_ms = Some(now + HOUR_MS);
        for (hours, expected) in [(0.25, 0.), (0.5, 30.), (1., 50.), (24., 50.)] {
            cfg.risk.max_hold_hours = hours;
            let decision = evaluate_entry(snap, &cfg, now);
            assert!(
                (decision.detail_f64("committed_funding_losh_bps").unwrap() - expected).abs()
                    < 1e-9
            );
            assert_eq!(decision.detail_f64("threshold_bps"), Some(32.));
            assert_eq!(
                decision.action,
                if expected > 32. { "enter_losh" } else { "flat" }
            );
        }
        for timestamp in [None, Some(now - 1), Some(now)] {
            snap.okx_funding_time_ms = timestamp;
            // At exactly now the existing OKX blackout rejects the entry.
            let decision = evaluate_entry(snap, &cfg, now);
            if timestamp == Some(now) {
                assert_eq!(decision.reason, "okx_funding_blackout");
            } else {
                assert_eq!(decision.detail_f64("committed_funding_losh_bps"), Some(30.));
            }
        }
        snap.okx_funding_time_ms = Some(now + HOUR_MS / 4);
        cfg.risk.max_hold_hours = 0.25;
        assert_eq!(
            evaluate_entry(snap, &cfg, now).detail_f64("committed_funding_losh_bps"),
            Some(20.)
        );
        Ok(())
    }

    #[test]
    fn accelerated_okx_interval_blocks_otherwise_valid_entry() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let now = HOUR_MS / 2;
        let mut markets = fixture(now, 99.5, 100.);
        let snap = &mut markets.get_mut("BTC").unwrap().snap;
        for interval in [Some(1.), Some(2.), Some(4.), Some(7.99)] {
            snap.okx_interval_hours = interval;
            let decision = evaluate_entry(snap, &cfg, now);
            assert_eq!(decision.action, "reject");
            assert_eq!(decision.reason, "okx_accelerated_funding_interval");
            assert_eq!(decision.detail_f64("okx_interval_hours"), interval);
        }
        for interval in [None, Some(8.)] {
            snap.okx_interval_hours = interval;
            assert_eq!(evaluate_entry(snap, &cfg, now).action, "enter_losh");
        }
        Ok(())
    }
}

#[cfg(test)]
mod recording_tests {
    use super::*;
    use crate::paper::record::{append_frame, read_frames, SCHEMA_VERSION};
    use std::{
        fs::{self, File},
        io::BufReader,
    };

    #[test]
    fn recorded_book_frames_round_trip_and_drive_identical_engine_steps() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("hl-okx-record-unit-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("snapshots.jsonl");
        let cfg = crate::config::load_config(None)?;
        let mut original = Engine::new(cfg.clone(), None, 60_000)?;
        let mut decoded = Engine::new(cfg, None, 60_000)?;
        let mut originals = Vec::new();
        for ts in [60_000, 65_000] {
            let mut markets = fixture(ts, 99.5, 100.0);
            let market = markets.get_mut("BTC").unwrap();
            market.previous_okx_time = Some(0);
            market.settled_okx.insert(0, -0.00012345678912345678);
            market.settled_hl.insert(0, 0.00003219876543219876);
            market.snap.okx_funding_time_ms = Some(28_800_000);
            market.snap.usdc_usdt_mid = Some(f64::from_bits(1.0f64.to_bits() + 1));
            for book in [&mut market.snap.okx_book, &mut market.snap.hl_book] {
                book.request_sent_ms = Some(ts - 10);
                book.bids.push(Level {
                    px: book.bid().unwrap() - 0.01,
                    sz_base: 0.12345678912345678,
                });
                book.asks.push(Level {
                    px: book.ask().unwrap() + 0.01,
                    sz_base: 0.9876543219876543,
                });
            }
            append_frame(&path, ts, &markets)?;
            originals.push((ts, markets));
        }
        let frames = read_frames(BufReader::new(File::open(&path)?)).collect::<Result<Vec<_>>>()?;
        fs::remove_file(&path)?;
        fs::remove_dir(&dir)?;
        assert_eq!(frames.len(), originals.len());
        for ((ts, markets), frame) in originals.into_iter().zip(frames) {
            assert_eq!(frame.schema_version, SCHEMA_VERSION);
            assert_eq!(frame.ts_ms, ts);
            assert_eq!(
                serde_json::to_vec(&frame.markets)?,
                serde_json::to_vec(&markets)?
            );
            original.step(&markets, ts)?;
            decoded.step(&frame.markets, frame.ts_ms)?;
            assert_eq!(
                serde_json::to_vec(&original.state)?,
                serde_json::to_vec(&decoded.state)?
            );
            assert_eq!(original.events, decoded.events);
            assert_eq!(original.fx.to_bits(), decoded.fx.to_bits());
            assert_eq!(original.signals.len(), decoded.signals.len());
            for ((coin, expected), (other_coin, actual)) in
                original.signals.iter().zip(&decoded.signals)
            {
                assert_eq!(
                    (coin, &expected.action, &expected.reason, &expected.details),
                    (other_coin, &actual.action, &actual.reason, &actual.details)
                );
            }
        }
        assert!(original.state.portfolio.positions.contains_key("BTC"));
        Ok(())
    }

    #[test]
    fn recording_reader_stops_on_bad_json_or_unknown_version() {
        let valid = r#"{"schema_version":1,"ts_ms":42,"markets":{}}"#;
        for (bad, detail) in [
            (
                r#"{"schema_version":2,"ts_ms":42,"markets":{}}"#,
                "unsupported market frame schema_version 2",
            ),
            ("{", "EOF"),
        ] {
            let text = format!("{valid}\n{bad}\n{valid}\n");
            let mut frames = read_frames(text.as_bytes());
            assert!(frames.next().unwrap().is_ok());
            let error = frames.next().unwrap().err().unwrap();
            assert!(error.to_string().contains("line 2"));
            assert!(format!("{error:#}").contains(detail));
            assert!(frames.next().is_none());
        }
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use crate::paper::{record::append_frame, replay::replay};
    use std::{fs, path::PathBuf};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Result<Self> {
            let path =
                std::env::temp_dir().join(format!("hl-okx-replay-{name}-{}", std::process::id()));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove isolated replay test directory");
        }
    }

    #[test]
    fn replay_rejects_truncated_and_blank_trailing_records() -> Result<()> {
        let dir = TempDir::new("truncated")?;
        let input = dir.0.join("snapshots.jsonl");
        let output = dir.0.join("reports");
        let cfg = crate::config::load_config(None)?;
        for tail in ["{\"schema_version\":1", "\n", "  \t\n"] {
            fs::write(&input, [])?;
            append_frame(&input, 60000, &fixture(60000, 100., 100.))?;
            use std::io::Write as _;
            fs::OpenOptions::new()
                .append(true)
                .open(&input)?
                .write_all(tail.as_bytes())?;
            let error = replay(cfg.clone(), &input, &output)
                .err()
                .expect("corrupt recording accepted");
            assert!(format!("{error:#}").contains("market frame line 2"));
            assert!(!output.exists());
        }
        Ok(())
    }

    #[test]
    fn funding_replay_refuses_a_market_with_no_symbol_spec() -> Result<()> {
        let dir = TempDir::new("missing-spec")?;
        let input = dir.0.join("snapshots.jsonl");
        let output = dir.0.join("reports");
        let mut cfg = crate::config::load_config(None)?;
        cfg.strategy = "funding_carry".into();
        cfg.specs.remove("BTC");
        append_frame(&input, 60_000, &fixture(60_000, 100., 100.))?;
        let error = replay(cfg, &input, &output)
            .err()
            .context("replay accepted a market without a symbol spec")?;
        assert!(format!("{error:#}").contains("missing symbol spec for BTC"));
        assert!(!output.exists());
        Ok(())
    }

    #[test]
    fn batch_compares_neutral_strategies_and_tightens_basis_entry() -> Result<()> {
        use crate::paper::replay::replay_batch;
        let dir = TempDir::new("compare")?;
        let input = dir.0.join("frames.jsonl");
        let cfg = crate::config::load_config(None)?;
        for (ts, px) in [(60_000, 99.5), (65_000, 99.5), (70_000, 100.0)] {
            append_frame(&input, ts, &fixture(ts, px, 100.0))?;
        }
        let baseline = replay(cfg.clone(), &input, &dir.0)?;
        let batch = replay_batch(cfg.clone(), &input, &dir.0, true, None)?;
        assert_eq!(
            batch
                .runs
                .iter()
                .map(|r| (
                    r.outcome.strategy.as_str(),
                    r.outcome.closed_trades,
                    r.outcome.net_pnl
                ))
                .collect::<Vec<_>>(),
            vec![
                ("hl_okx_basis", 1, baseline.net_pnl),
                ("funding_carry", 0, Some(0.)),
                ("patient_funding_carry", 0, Some(0.))
            ]
        );
        let json: Value =
            serde_json::from_slice(&fs::read(batch.report_dir.join("replay_l2_compare.json"))?)?;
        assert_eq!(json, serde_json::to_value(&batch)?);
        assert!(
            fs::read_to_string(batch.report_dir.join("replay_l2_compare.md"))?
                .contains("Entry Gate bps")
        );
        let sweep = replay_batch(cfg.clone(), &input, &dir.0, false, Some("60,32,45,32"))?;
        assert_eq!(
            sweep
                .runs
                .iter()
                .map(|r| (
                    r.entry_gate_bps,
                    r.alt_entry_gate_bps,
                    r.outcome.closed_trades
                ))
                .collect::<Vec<_>>(),
            vec![
                (32., Some(40.), 1),
                (45., Some(45.), 1),
                (60., Some(60.), 0)
            ]
        );
        assert_eq!(sweep.runs[0].outcome.net_pnl, baseline.net_pnl);
        let both = replay_batch(cfg, &input, &dir.0, true, Some("32,45"))?;
        assert_eq!(both.runs.len(), 6);
        Ok(())
    }

    #[test]
    fn batch_validates_entire_grid_and_stream_before_creating_reports() -> Result<()> {
        use crate::paper::replay::replay_batch;
        let dir = TempDir::new("grid-invalid")?;
        let input = dir.0.join("frames.jsonl");
        append_frame(&input, 60_000, &fixture(60_000, 100., 100.))?;
        let out = dir.0.join("reports");
        let cfg = crate::config::load_config(None)?;
        for grid in ["20", "32,20", "NaN", "inf", "abc", "", "32,", "32,,36"] {
            assert!(
                replay_batch(cfg.clone(), &input, &out, false, Some(grid)).is_err(),
                "{grid}"
            );
            assert!(!out.exists());
        }
        let mut carry = cfg.clone();
        carry.strategy = "funding_carry".into();
        assert!(replay_batch(carry.clone(), &input, &out, false, Some("25")).is_err());
        carry
            .params_mut("funding_carry")
            .insert("min_cover_bps".into(), serde_json::json!(35.));
        assert!(replay_batch(carry, &input, &out, true, Some("34")).is_err());
        assert!(!out.exists());
        fs::write(&input, "{")?;
        assert!(replay_batch(cfg, &input, &out, true, None).is_err());
        assert!(!out.exists());
        Ok(())
    }

    #[test]
    fn multi_session_confirmation_and_inclusive_slice() -> Result<()> {
        use crate::paper::replay::replay_many;
        let dir = TempDir::new("multi-session")?;
        let inputs = [dir.0.join("a.jsonl"), dir.0.join("b.jsonl")];
        let cfg = crate::config::load_config(None)?;
        for (ts, price, session) in [
            (55_000, 100., 0),
            (60_000, 99.5, 0),
            (65_000, 99.5, 1),
            (70_000, 99.5, 1),
            (75_000, 100., 1),
        ] {
            append_frame(&inputs[session], ts, &fixture(ts, price, 100.))?;
        }
        let boundary = replay_many(cfg.clone(), &inputs, &dir.0, Some(60_000), Some(65_000))?;
        assert_eq!(
            (
                boundary.frames,
                boundary.sessions,
                boundary.open_positions_at_end,
                boundary.net_pnl
            ),
            (2, 2, 0, Some(0.))
        );
        let sliced = replay_many(cfg.clone(), &inputs, &dir.0, Some(65_000), Some(75_000))?;
        let standalone = replay(cfg, &inputs[1], &dir.0)?;
        assert_eq!(
            (
                sliced.frames,
                sliced.start_ts_ms,
                sliced.end_ts_ms,
                sliced.closed_trades
            ),
            (3, 65_000, 75_000, 1)
        );
        assert_eq!(sliced.net_pnl, standalone.net_pnl);
        assert!(sliced.net_pnl.is_some_and(|pnl| pnl != 0.));
        Ok(())
    }

    #[test]
    fn flat_replay_writes_reports() -> Result<()> {
        let dir = TempDir::new("flat")?;
        let input = dir.0.join("frames.jsonl");
        for ts in [60_000, 65_000, 70_000] {
            let markets = if ts == 65_000 {
                Markets::new()
            } else {
                fixture(ts, 100.0, 100.0)
            };
            append_frame(&input, ts, &markets)?;
        }
        let summary = replay(crate::config::load_config(None)?, &input, &dir.0)?;
        assert_eq!(
            (summary.frames, summary.empty_frames, summary.closed_trades),
            (3, 1, 0)
        );
        assert_eq!(summary.max_drawdown_pct, 0.0);
        assert_eq!(summary.net_pnl, Some(0.0));
        assert_eq!(summary.per_coin["BTC"].frames_seen, 2);
        let doc: Value =
            serde_json::from_slice(&fs::read(summary.report_dir.join("replay_l2.json"))?)?;
        assert_eq!(doc, serde_json::to_value(&summary)?);
        assert!(
            fs::read_to_string(summary.report_dir.join("replay_l2.md"))?.contains("## Per coin")
        );
        Ok(())
    }

    #[test]
    fn replay_csv_matches_equity_and_settlement_events() -> Result<()> {
        use crate::paper::replay::{replay_with_options, ReplayOptions};
        let dir = TempDir::new("replay-csv")?;
        let input = dir.0.join("snapshots.jsonl");
        let cfg = crate::config::load_config(None)?;
        let start = 60_000;
        let boundary = crate::timeutil::HOUR_MS;
        let mut engine = Engine::new(cfg.clone(), None, start)?;
        let mut equities = Vec::new();
        for (ts, price) in [
            (start, 99.5),
            (start + 5000, 99.5),
            (boundary, 99.5),
            (boundary + 5000, 100.),
        ] {
            let mut markets = fixture(ts, price, 100.);
            if ts == boundary {
                let market = markets.get_mut("BTC").unwrap();
                market.previous_okx_time = Some(ts);
                market.settled_okx.insert(ts, 0.0001);
                market.settled_hl.insert(ts, 0.0002);
                market.snap.okx_funding_time_ms = Some(ts + 8 * crate::timeutil::HOUR_MS);
            }
            append_frame(&input, ts, &markets)?;
            engine.step(&markets, ts)?;
            equities.push(engine.equity(&markets).unwrap());
        }
        let summary = replay_with_options(
            cfg.clone(),
            std::slice::from_ref(&input),
            &dir.0,
            ReplayOptions {
                export_csv: true,
                ..Default::default()
            },
        )?;
        let equity = fs::read_to_string(summary.equity_csv.as_ref().unwrap())?;
        let rows: Vec<_> = equity.lines().skip(1).collect();
        assert_eq!(rows.len(), summary.frames - summary.empty_frames);
        assert_eq!(
            rows.iter()
                .map(|row| row.split(',').nth(3).unwrap().parse::<f64>().unwrap())
                .collect::<Vec<_>>(),
            equities
        );
        assert_eq!(equities.last().copied(), summary.end_equity);
        let trades = fs::read_to_string(summary.trades_csv.as_ref().unwrap())?;
        let records: Vec<Vec<_>> = trades
            .lines()
            .skip(1)
            .map(|row| row.split(',').collect())
            .collect();
        assert_eq!(
            records.iter().map(|row| row[3]).collect::<Vec<_>>(),
            ["open", "funding_okx", "funding_hl", "close"]
        );
        for (row, event) in records.iter().zip(engine.events.iter().filter(|ev| {
            matches!(
                ev["type"].as_str(),
                Some("open" | "close" | "funding_okx" | "funding_hl")
            )
        })) {
            assert_eq!(row[4], event["coin"]);
            if row[3].starts_with("funding_") {
                assert_eq!(row[11].parse::<f64>()?, event["amount"].as_f64().unwrap());
            }
        }
        assert_eq!(records[0][5], "losh");
        assert_eq!(records[3][5], "losh");
        assert_eq!(
            records[3][10].parse::<f64>()?,
            engine.state.portfolio.spread_pnl
        );
        let charged = records[0][9].parse::<f64>()? + records[3][9].parse::<f64>()?;
        assert_eq!(charged, summary.fees_paid);
        let plain = replay(cfg, &input, &dir.0)?;
        let mut exported = serde_json::to_value(summary)?;
        let mut default = serde_json::to_value(&plain)?;
        for key in ["report_dir", "equity_csv", "trades_csv"] {
            exported.as_object_mut().unwrap().remove(key);
            default.as_object_mut().unwrap().remove(key);
        }
        assert_eq!(exported, default);
        let written: Value =
            serde_json::from_slice(&fs::read(plain.report_dir.join("replay_l2.json"))?)?;
        assert!(written.get("equity_csv").is_none() && written.get("trades_csv").is_none());
        assert_eq!(fs::read_dir(plain.report_dir)?.count(), 2);
        Ok(())
    }

    #[test]
    fn replay_confirms_enters_and_closes_with_engine_accounting() -> Result<()> {
        let dir = TempDir::new("trade")?;
        let input = dir.0.join("frames.jsonl");
        let cfg = crate::config::load_config(None)?;
        let mut direct = Engine::new(cfg.clone(), None, 60_000)?;
        for (ts, price) in [(60_000, 99.5), (65_000, 99.5), (70_000, 100.0)] {
            let markets = fixture(ts, price, 100.0);
            append_frame(&input, ts, &markets)?;
            direct.step(&markets, ts)?;
        }
        let summary = replay(cfg, &input, &dir.0)?;
        let wallet = &direct.state.portfolio;
        assert_eq!(summary.closed_trades, 1);
        assert_eq!(summary.per_coin["BTC"].closed_trades, 1);
        assert_eq!(summary.open_positions_at_end, 0);
        assert!(summary.fees_paid > 0.0);
        assert_eq!(summary.fees_paid, wallet.fees);
        assert_eq!(summary.funding_settled, wallet.funding);
        assert_eq!(
            summary.realized_pnl,
            wallet.spread_pnl + wallet.funding - wallet.fees
        );
        assert!((summary.net_pnl.unwrap() - summary.realized_pnl).abs() < 1e-9);
        assert_eq!(summary.unrealized_pnl, Some(0.0));
        assert!(summary.report_dir.join("replay_l2.md").is_file());
        assert!(summary.report_dir.join("replay_l2.json").is_file());
        Ok(())
    }

    #[test]
    fn replay_rejects_invalid_streams_without_creating_reports() -> Result<()> {
        let dir = TempDir::new("invalid")?;
        let input = dir.0.join("frames.jsonl");
        let reports = dir.0.join("reports");
        let cfg = crate::config::load_config(None)?;
        let valid = r#"{"schema_version":1,"ts_ms":42,"markets":{}}"#;
        for (contents, error) in [
            (String::new(), "0 frames"),
            (format!("{valid}\n{{\n"), "line 2"),
            (
                valid.replace(":1,", ":2,"),
                "unsupported market frame schema_version",
            ),
            (format!("{valid}\n{valid}\n"), "non-increasing timestamp"),
            (
                format!("{valid}\n{}\n", valid.replace(":42,", ":41,")),
                "non-increasing timestamp",
            ),
        ] {
            fs::write(&input, contents)?;
            let result = replay(cfg.clone(), &input, &reports);
            assert!(
                format!("{:#}", result.err().expect("invalid replay accepted")).contains(error)
            );
            assert!(!reports.exists());
        }
        fs::write(&input, valid)?;
        for name in ["directional_carry", "grid", "cross_venue_basis"] {
            let mut config = cfg.clone();
            config.strategy = name.into();
            assert!(replay(config, &input, &reports).is_err());
            assert!(!reports.exists());
        }
        assert!(replay(cfg, &dir.0.join("missing"), &reports).is_err());
        assert!(!reports.exists());
        Ok(())
    }
}
