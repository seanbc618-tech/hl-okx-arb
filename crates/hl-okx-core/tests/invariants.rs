use anyhow::Result;
use hl_okx_core::{
    config::load_config,
    margin::{hl_maintenance, okx_mmr_for_contracts},
    paper::{
        engine::Engine,
        market::{Market, Markets},
        record::append_frame,
        replay,
    },
    signals::Snapshot,
    timeutil::{DAY_MS, HOUR_MS},
    types::{Book, Level},
    Config,
};
use serde_json::json;
use std::{fs, path::PathBuf};

const SEED: u64 = 0x52dc_7a29_11e4_b603;
const COINS: [&str; 3] = ["BTC", "ETH", "SOL"];

struct SplitMix64(u64);
impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }
}
fn market(ts: i64, coin: &str, okx: f64, hl: f64, fx: f64, mmr: f64) -> Market {
    let book = |mid: f64| Book {
        bids: vec![Level {
            px: mid * 0.99998,
            sz_base: 10000.,
        }],
        asks: vec![Level {
            px: mid * 1.00002,
            sz_base: 10000.,
        }],
        ts_ms: Some(ts),
        request_sent_ms: Some(ts),
    };
    let ob = book(okx);
    let hb = book(hl);
    Market {
        snap: Snapshot {
            coin: coin.into(),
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
            usdc_usdt_mid: Some(fx),
        },
        settled_okx: Default::default(),
        settled_hl: Default::default(),
        previous_okx_time: None,
        okx_mark_ms: Some(ts),
        hl_oracle_ms: Some(ts),
        okx_tiers: vec![
            json!({"minSz":0,"maxSz":100,"mmr":mmr,"imr":"0.01","maxLever":"100"}),
            json!({"minSz":100,"maxSz":1000000,"mmr":mmr+0.004,"imr":"0.02","maxLever":"50"}),
        ],
        hl_tiers: vec![json!({"lowerBound":"0","maxLeverage":50})],
    }
}

struct PathSample {
    frames: Vec<(i64, Markets)>,
}

fn trajectory(seed: u64, fixed_fx: bool) -> PathSample {
    let mut rng = SplitMix64(seed);
    let mut frames = Vec::new();
    for boundary in [HOUR_MS, 8 * HOUR_MS, 9 * HOUR_MS] {
        let mids = COINS.map(|_| rng.range(60., 150.));
        let sign = if rng.next() & 1 == 0 { 1. } else { -1. };
        let basis = sign * rng.range(0.004, 0.007);
        let mmrs = COINS.map(|_| rng.range(0.003, 0.017));
        let rates = COINS.map(|_| rng.range(0.00005, 0.00025));
        let fx = if fixed_fx {
            1.
        } else {
            rng.range(0.9975, 1.0025)
        };
        for (offset, spread) in [
            (-105_000, basis),
            (-100_000, basis),
            (0, basis),
            (
                5_000,
                if boundary == 9 * HOUR_MS {
                    basis + sign * 0.025
                } else {
                    0.
                },
            ),
        ] {
            let ts = boundary + offset;
            let markets = COINS
                .into_iter()
                .enumerate()
                .map(|(i, coin)| {
                    let hl = mids[i];
                    let mut m = market(ts, coin, hl * (1. + spread), hl, fx, mmrs[i]);
                    m.snap.okx_funding_time_ms = Some(if offset < 0 {
                        8 * HOUR_MS
                    } else {
                        16 * HOUR_MS
                    });
                    if offset == 0 {
                        m.settled_hl.insert(boundary, rates[i]);
                        if boundary == 8 * HOUR_MS {
                            m.settled_okx.insert(boundary, -rates[i]);
                            m.previous_okx_time = Some(boundary);
                        }
                    }
                    (coin.into(), m)
                })
                .collect();
            frames.push((ts, markets));
        }
    }
    PathSample { frames }
}

fn near(a: f64, b: f64, seed: u64, ts: i64) {
    assert!((a - b).abs() <= 1e-6, "seed {seed:#x}, ts {ts}: {a} != {b}");
}

#[test]
fn accounting_conservation_across_random_paths() -> Result<()> {
    let cfg = load_config(None)?;
    let mut coverage = [0; 5];
    for n in 0..96 {
        let seed = SEED + n;
        let fixed = n % 2 == 0;
        let sample = trajectory(seed, fixed);
        let mut e = Engine::new(cfg.clone(), None, sample.frames[0].0)?;
        let mut fees = 0.;
        for (ts, markets) in sample.frames {
            e.step(&markets, ts)?;
            let w = &e.state.portfolio;
            let equity = e.equity(&markets).unwrap();
            let unreal = e.unreal(&markets).unwrap();
            assert!(equity.is_finite() && equity > 0., "seed {seed:#x}");
            if fixed {
                assert_eq!(e.fx, 1.);
                near(
                    equity,
                    cfg.capital_usd + w.spread_pnl + w.funding - w.fees + unreal,
                    seed,
                    ts,
                );
            } else {
                near(equity, w.okx_usdt + w.hl_usdc * e.fx + unreal, seed, ts);
            }
            assert!(
                w.fees >= fees
                    && fees >= 0.
                    && w.positions.len() <= cfg.risk.max_concurrent_symbols as usize,
                "seed {seed:#x}"
            );
            fees = w.fees;
        }
        for event in e.events {
            for (i, kind) in ["open", "close", "funding_okx", "funding_hl"]
                .into_iter()
                .enumerate()
            {
                coverage[i] += usize::from(event["type"] == kind);
            }
            coverage[4] += usize::from(event["reason"] == "single_trade_loss");
        }
    }
    assert!(coverage.into_iter().all(|n| n > 0), "{coverage:?}");
    Ok(())
}

fn verify_margin(cfg: &Config, e: &Engine, markets: &Markets, seed: u64) -> Result<()> {
    let wallet = &e.state.portfolio;
    let mut equity = [wallet.okx_usdt, wallet.hl_usdc];
    let mut notionals = [0.; 2];
    let mut required = [0.; 2];
    for (coin, p) in &wallet.positions {
        let m = &markets[coin];
        let s = &m.snap;
        let okx = p.qty * s.okx_mark.unwrap();
        let hl = p.qty * s.hl_oracle.unwrap();
        let okx_mmr =
            okx_mmr_for_contracts(&m.okx_tiers, p.qty / cfg.specs[coin].okx_ct_val)?["mmr"];
        let hl_mmr = hl_maintenance(hl, &m.hl_tiers)?.effective_mmr;
        let (o, h) = if p.direction == "losh" {
            (s.okx_bid - p.okx_entry_px, p.hl_entry_px - s.hl_ask)
        } else {
            (p.okx_entry_px - s.okx_ask, s.hl_bid - p.hl_entry_px)
        };
        equity[0] += p.qty * o.min(0.);
        equity[1] += p.qty * h.min(0.);
        for (i, (notional, mmr)) in [(okx, okx_mmr), (hl, hl_mmr)].into_iter().enumerate() {
            notionals[i] += notional;
            required[i] += notional * (1. / cfg.leverage + cfg.risk.mmr_buffer_multiple * mmr);
        }
    }
    for i in 0..2 {
        assert!(
            notionals[i] / equity[i] <= cfg.leverage_cap + 1e-9,
            "seed {seed:#x}, venue {i}"
        );
        assert!(
            equity[i] + 1e-6 >= required[i],
            "seed {seed:#x}, venue {i}: {} < {}",
            equity[i],
            required[i]
        );
    }
    Ok(())
}

#[test]
fn leverage_and_additive_margin_buffer_never_exceeded() -> Result<()> {
    let cfg = load_config(None)?;
    let mut opened = 0;
    let mut multiple = 0;
    let mut opened_coins = std::collections::BTreeSet::new();
    for n in 0..80 {
        let seed = SEED + 1000 + n;
        let mut frames = trajectory(seed, false).frames;
        if n % 3 != 0 {
            for (_, markets) in &mut frames {
                markets.remove(COINS[(n % 3 - 1) as usize]);
            }
        }
        let mut e = Engine::new(cfg.clone(), None, frames[0].0)?;
        for (ts, markets) in frames {
            e.step(&markets, ts)?;
            let mut opens = 0;
            for event in e.events.drain(..).filter(|ev| ev["type"] == "open") {
                opens += 1;
                opened_coins.insert(event["coin"].as_str().unwrap().to_owned());
            }
            if opens > 0 {
                opened += opens;
                multiple += usize::from(opens > 1);
                verify_margin(&cfg, &e, &markets, seed)?;
            }
        }
    }
    assert!(opened >= 80 && multiple > 0);
    assert_eq!(opened_coins, COINS.map(str::to_owned).into_iter().collect());
    Ok(())
}

#[test]
fn hard_circuit_is_absorbing_across_day_rollovers() -> Result<()> {
    let cfg = load_config(None)?;
    for n in 0..64 {
        let seed = SEED + 2000 + n;
        let mut rng = SplitMix64(seed);
        let mut e = Engine::new(cfg.clone(), None, 60_000)?;
        let tick = |ts| {
            COINS
                .into_iter()
                .map(|coin| (coin.into(), market(ts, coin, 99.4, 100., 1., 0.01)))
                .collect()
        };
        e.step(&tick(60_000), 60_000)?;
        let loss = if n % 2 == 0 {
            rng.range(0.081, 0.10)
        } else {
            rng.range(0.041, 0.07)
        };
        e.state.portfolio.okx_usdt -= cfg.capital_usd * loss;
        e.step(&tick(65_000), 65_000)?;
        assert!(e.state.risk.hard_circuit, "seed {seed:#x}");
        let expected = if n % 2 == 0 {
            "hard_circuit_drawdown"
        } else {
            "hard_circuit_daily_loss"
        };
        assert!(
            e.events.iter().any(|ev| ev["type"] == expected),
            "seed {seed:#x}"
        );
        e.events.clear();
        for day in 1..=3 {
            for ts in [
                day * DAY_MS - 8 * HOUR_MS + 60_000,
                day * DAY_MS - 8 * HOUR_MS + 65_000,
                day * DAY_MS + 60_000,
                day * DAY_MS + 65_000,
            ] {
                e.step(&tick(ts), ts)?;
                assert!(e.state.risk.hard_circuit, "seed {seed:#x}, ts {ts}");
            }
        }
        assert!(
            !e.events.iter().any(|ev| ev["type"] == "open"),
            "seed {seed:#x}"
        );
    }
    Ok(())
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn recording_replay_bit_identical_on_random_paths() -> Result<()> {
    let cfg = load_config(None)?;
    let root = Temp(hl_okx_core::download::report_directory(
        &std::env::temp_dir(),
    )?);
    for n in 0..8 {
        let seed = SEED + 3000 + n;
        let input = root.0.join(format!("{seed}.jsonl"));
        let sample = trajectory(seed, n % 2 == 0);
        let mut e = Engine::new(cfg.clone(), None, sample.frames[0].0)?;
        let mut peak = cfg.capital_usd;
        let mut dd = 0_f64;
        let mut last = None;
        for (ts, markets) in sample.frames {
            append_frame(&input, ts, &markets)?;
            e.step(&markets, ts)?;
            last = e.equity(&markets);
            let equity = last.unwrap();
            peak = peak.max(equity);
            dd = dd.max((peak - equity) / peak * 100.);
        }
        let count = |kind: &str| {
            e.events
                .iter()
                .filter(|event| event["type"] == kind)
                .count()
        };
        assert!(
            count("open") > 0
                && count("close") > 0
                && count("funding_okx") > 0
                && count("funding_hl") > 0,
            "seed {seed:#x}"
        );
        let out = replay::replay(cfg.clone(), &input, &root.0)?;
        let w = &e.state.portfolio;
        for (name, want, actual) in [
            ("equity", last.unwrap(), out.end_equity.unwrap()),
            ("fees", w.fees, out.fees_paid),
            ("funding", w.funding, out.funding_settled),
            (
                "realized",
                w.spread_pnl + w.funding - w.fees,
                out.realized_pnl,
            ),
            ("drawdown", dd, out.max_drawdown_pct),
        ] {
            assert_eq!(actual.to_bits(), want.to_bits(), "seed {seed:#x}: {name}");
        }
        assert_eq!(out.closed_trades, count("close"), "seed {seed:#x}");
    }
    Ok(())
}

#[test]
fn blacklist_and_invalid_inputs_never_open() -> Result<()> {
    let cfg = load_config(None)?;
    for n in 0..64 {
        let seed = SEED + 4000 + n;
        let mut rng = SplitMix64(seed);
        for case in 0..8 {
            let mut test_cfg = cfg.clone();
            let coin = ["SKHYNIX", "SKHX", "SKHY", "skhynix_perp"]
                .get(case)
                .copied()
                .unwrap_or("BTC");
            if coin != "BTC" {
                let mut spec = cfg.specs["BTC"].clone();
                spec.okx_inst_id = format!("{coin}-USDT-SWAP");
                spec.hl_coin = coin.into();
                test_cfg.specs.insert(coin.into(), spec);
            }
            let mut e = Engine::new(test_cfg, None, 60_000)?;
            for ts in [60_000, 65_000, 70_000] {
                let mut m = market(ts, coin, rng.range(97., 99.), 100., 1., 0.01);
                let s = &mut m.snap;
                match case {
                    4 => {
                        s.okx_ask = f64::NAN;
                        s.okx_book.asks[0].px = f64::NAN;
                    }
                    5 => {
                        s.okx_ask = 0.;
                        s.okx_book.asks[0].px = 0.;
                    }
                    6 => {
                        s.okx_bid = s.okx_ask + 0.1;
                        s.okx_book.bids[0].px = s.okx_bid;
                    }
                    7 if n % 2 == 0 => {
                        s.okx_book.request_sent_ms = Some(ts - 6000);
                        s.okx_book.ts_ms = Some(ts - 6000);
                    }
                    7 => {
                        s.usdc_usdt_mid = Some(1. + rng.range(0.0031, 0.005));
                    }
                    _ => {}
                }
                e.step(&[(coin.into(), m)].into(), ts)?;
            }
            assert!(
                e.state.portfolio.positions.is_empty()
                    && !e.events.iter().any(|ev| ev["type"] == "open"),
                "seed {seed:#x}, case {case}"
            );
        }
    }
    Ok(())
}

#[test]
fn funding_and_patient_carry_invariants_across_random_paths() -> Result<()> {
    let mut cfg = load_config(None)?;
    let root = Temp(hl_okx_core::download::report_directory(
        &std::env::temp_dir(),
    )?);
    for strategy in ["funding_carry", "patient_funding_carry"] {
        cfg.strategy = strategy.into();
        for n in 0..24 {
            let seed = SEED + 5000 + n;
            let mut rng = SplitMix64(seed);
            let boundary = 8 * HOUR_MS;
            let mid = rng.range(90., 120.);
            let sign = if n % 2 == 0 { 1. } else { -1. };
            let fixed = n % 4 < 2;
            let earns = n % 6 != 5;
            let okx_rate = sign
                * if earns {
                    rng.range(0.0028, 0.005)
                } else {
                    0.0001
                };
            let hl_rate = -sign * rng.range(0.0001, 0.0004);
            let input = root.0.join(format!("{strategy}-{n}.jsonl"));
            let mut engine = Engine::new(cfg.clone(), None, boundary - 105_000)?;
            let mut fees = 0.;
            let mut ending = None;
            for offset in [-105_000, -100_000, -95_000, -5000, 0, 5000, HOUR_MS] {
                let ts = boundary + offset;
                let fx = if fixed { 1. } else { rng.range(0.9985, 1.0015) };
                let mut m = market(ts, "BTC", mid, mid, fx, 0.005);
                m.snap.okx_funding_rate = Some(okx_rate);
                m.snap.hl_funding_hourly = Some(hl_rate);
                m.snap.okx_funding_time_ms = Some(if offset < 0 {
                    boundary
                } else {
                    boundary + 8 * HOUR_MS
                });
                if offset == 0 {
                    m.settled_okx.insert(ts, okx_rate);
                    m.previous_okx_time = Some(ts);
                }
                if offset == 0 || offset == HOUR_MS {
                    m.settled_hl.insert(ts, hl_rate);
                }
                let markets = Markets::from([("BTC".into(), m)]);
                if n < 4 {
                    append_frame(&input, ts, &markets)?;
                }
                engine.step(&markets, ts)?;
                let wallet = &engine.state.portfolio;
                let unreal = engine.unreal(&markets).unwrap();
                let equity = engine.equity(&markets).unwrap();
                assert!(equity.is_finite() && equity > 0., "{strategy} {seed:#x}");
                near(
                    equity,
                    wallet.okx_usdt + wallet.hl_usdc * fx + unreal,
                    seed,
                    ts,
                );
                if fixed {
                    near(
                        equity,
                        cfg.capital_usd + wallet.spread_pnl + wallet.funding - wallet.fees + unreal,
                        seed,
                        ts,
                    );
                }
                assert!(
                    wallet.fees >= fees
                        && fees >= 0.
                        && wallet.positions.len() <= cfg.risk.max_concurrent_symbols as usize,
                    "{strategy} {seed:#x}"
                );
                for (cash, price) in [(wallet.okx_usdt, mid), (wallet.hl_usdc, mid)] {
                    let gross = wallet
                        .positions
                        .values()
                        .map(|p| p.qty * price)
                        .sum::<f64>();
                    assert!(
                        gross / cash <= cfg.leverage_cap + 1e-9,
                        "{strategy} {seed:#x}"
                    );
                }
                fees = wallet.fees;
                ending = Some(equity);
            }
            let seen = |kind: &str| engine.events.iter().filter(|e| e["type"] == kind).count();
            assert_eq!(seen("open") > 0, earns, "{strategy} {seed:#x}");
            assert_eq!(
                seen("funding_okx"),
                usize::from(earns),
                "{strategy} {seed:#x}"
            );
            assert_eq!(
                seen("funding_hl"),
                2 * usize::from(earns),
                "{strategy} {seed:#x}"
            );
            if n < 4 {
                let out = replay::replay(cfg.clone(), &input, &root.0)?;
                let w = &engine.state.portfolio;
                for (direct, replayed) in [
                    (ending.unwrap(), out.end_equity.unwrap()),
                    (w.fees, out.fees_paid),
                    (w.funding, out.funding_settled),
                    (w.spread_pnl + w.funding - w.fees, out.realized_pnl),
                ] {
                    assert_eq!(direct.to_bits(), replayed.to_bits(), "{strategy} {seed:#x}");
                }
                assert_eq!(seen("close"), out.closed_trades);
            }
        }
    }
    Ok(())
}

#[test]
fn score_books_multi_venue_invariants_across_random_books() -> Result<()> {
    use hl_okx_core::venues::{books::score_books, registry::get_venue};
    let cfg = load_config(None)?;
    let now = 1_700_000_000_000_i64;
    let mut clears = 0;
    let mut missing_fx = 0;
    for n in 0..128 {
        let seed = SEED + 6000 + n;
        let mut rng = SplitMix64(seed);
        let mut books = serde_json::Map::new();
        for coin in ["BTC", "SKHYNIX", "SKHX"] {
            for venue in ["okx", "hl", "bitget", "kraken", "gate", "dydx"] {
                let quote = get_venue(venue)?.quote;
                let mid = rng.range(99.2, 100.8);
                let half = rng.range(0.001, 0.02)
                    * if n % 9 == 0 && venue == "gate" {
                        -1.
                    } else {
                        1.
                    };
                let depth = if n % 11 == 0 {
                    rng.range(0.1, 2.)
                } else {
                    rng.range(700., 2000.)
                };
                books.insert(format!("{venue}|{coin}"),json!({"venue":venue,"coin":coin,"symbol":format!("{coin}-{venue}"),"quote":quote,
                    "bids":[[mid-half,depth]],"asks":[[mid+half,depth]],"exchange_ts_ms":now,"size_known":true,"error":null}));
            }
        }
        let fx_top =
            json!({"bid":0.9998,"ask":0.9999,"bid_size_quote":5000000.,"ask_size_quote":5000000.});
        let fx = match n % 4 {
            0 => json!({}),
            1 => json!({"USDT":fx_top}),
            _ => json!({"USDT":fx_top,"USDC":fx_top}),
        };
        let doc = score_books(
            &cfg,
            &books,
            &fx,
            now,
            &["BTC".into(), "SKHYNIX".into(), "SKHX".into()],
        )?;
        assert_eq!(doc["orders_submitted"], false, "{seed:#x}");
        for row in ["rows", "locked_hl_okx_rows"]
            .into_iter()
            .flat_map(|key| doc[key].as_array().unwrap())
        {
            assert_eq!(row["coin"], "BTC", "{seed:#x}");
            if row["clears_shared_notional"] == true {
                clears += 1;
                assert_eq!(row["status"], "scored", "{seed:#x}");
                assert_eq!(row["executable_book"], true, "{seed:#x}");
                assert!(
                    row["best_fillable_edge_bps"].as_f64().unwrap() + 1e-9
                        >= row["hurdle_bps"].as_f64().unwrap(),
                    "{seed:#x}"
                );
            }
            if let Some((a, b)) = row["pair"].as_str().and_then(|pair| pair.split_once('/')) {
                let (a, b) = (get_venue(a)?.quote, get_venue(b)?.quote);
                if a != b
                    && [a, b]
                        .into_iter()
                        .any(|quote| quote != "USD" && fx[quote].is_null())
                {
                    missing_fx += 1;
                    assert_ne!(row["clears_shared_notional"], true, "{seed:#x}");
                }
            }
        }
    }
    assert!(clears > 0 && missing_fx > 0);
    Ok(())
}

#[test]
fn pack_inspect_replay_round_trip_invariants() -> Result<()> {
    use hl_okx_core::paper::{inspect_snapshots::inspect_snapshots, pack::pack_snapshots};
    let cfg = load_config(None)?;
    let root = Temp(hl_okx_core::download::report_directory(
        &std::env::temp_dir(),
    )?);
    for n in 0..8 {
        let seed = SEED + 7000 + n;
        let sample = trajectory(seed, n % 2 == 0);
        let inputs = [
            root.0.join(format!("{n}-a.jsonl")),
            root.0.join(format!("{n}-b.jsonl")),
        ];
        let full = root.0.join(format!("{n}-full.jsonl"));
        let sliced = root.0.join(format!("{n}-sliced.jsonl"));
        let reference = root.0.join(format!("{n}-reference.jsonl"));
        let start = sample.frames[1].0;
        let end = sample.frames[sample.frames.len() - 2].0;
        for (i, (ts, mut markets)) in sample.frames.into_iter().enumerate() {
            append_frame(&inputs[usize::from(i >= 6)], ts, &markets)?;
            if (start..=end).contains(&ts) {
                markets.retain(|coin, _| coin == "BTC");
                append_frame(&reference, ts, &markets)?;
            }
        }
        let full_summary = pack_snapshots(&cfg, &inputs, &full, None, None, None)?;
        let slice_summary = pack_snapshots(
            &cfg,
            &inputs,
            &sliced,
            Some(start),
            Some(end),
            Some(&["BTC".into()]),
        )?;
        assert_eq!(full_summary.frames_written, 12, "{seed:#x}");
        assert_eq!(slice_summary.frames_written, 10, "{seed:#x}");
        let audit = inspect_snapshots(&cfg, &[full, sliced.clone()])?;
        assert!(
            audit.ok && audit.sessions.iter().all(|s| s.valid),
            "{seed:#x}"
        );
        assert_eq!(fs::read(&sliced)?, fs::read(&reference)?, "{seed:#x}");
        let run = |path: &PathBuf| -> Result<String> {
            let mut report = serde_json::to_value(replay::replay(cfg.clone(), path, &root.0)?)?;
            for key in ["input_path", "input_paths", "report_dir"] {
                report.as_object_mut().unwrap().remove(key);
            }
            Ok(serde_json::to_string(&report)?)
        };
        assert_eq!(run(&sliced)?, run(&reference)?, "{seed:#x}");
    }
    Ok(())
}

#[test]
fn cross_sim_slippage_and_cost_invariants() -> Result<()> {
    use hl_okx_core::venues::{
        costs::pair_cost,
        cross_sim::{cfg_for, run_cross_backtest_from_archive},
        registry::get_venue,
    };
    let cfg = load_config(None)?;
    let root = Temp(hl_okx_core::download::report_directory(
        &std::env::temp_dir(),
    )?);
    let start = 8 * HOUR_MS;
    let strategy = "cross_venue_basis";
    for quote in ["usdtusd", "usdcusd"] {
        let candles: Vec<_> = (0..24)
            .map(|i| json!({"ts":start+i*HOUR_MS,"close":1.}))
            .collect();
        fs::write(
            root.0.join(format!("fx_{quote}.json")),
            serde_json::to_vec(
                &json!({"pair":quote.to_uppercase(),"coverage_status":"COMPLETE","candles":candles}),
            )?,
        )?;
    }
    let mut traded = 0;
    for left in ["okx", "hl"] {
        let cost = pair_cost(get_venue(left)?, get_venue("bitget")?, None, None)?;
        let hurdle = cost["entry_hurdle_bps"].as_f64().unwrap();
        for n in 0..16 {
            let seed = SEED + 8000 + n;
            let mut rng = SplitMix64(seed);
            let mid = rng.range(90., 130.);
            let quiet = n % 2 == 0;
            let sign = if n % 4 < 2 { 1. } else { -1. };
            let spike = sign
                * if quiet {
                    rng.range(0.1, hurdle - 1.)
                } else {
                    rng.range(hurdle + 12., hurdle + 45.)
                };
            for venue in [left, "bitget"] {
                let cadence = if venue == "hl" { 1 } else { 8 };
                let candles:Vec<_>=(0..24).map(|i|{
                    let shift=if venue==left && (4..8).contains(&i) {spike}else{0.};
                    json!({"ts":start+i*HOUR_MS,"close":mid*(1.+shift/10000.),"quote_volume":1000000.})
                }).collect();
                let funding: Vec<_> = (0..24)
                    .step_by(cadence)
                    .map(|i| json!({"ts":start+i*HOUR_MS,"rate":0.}))
                    .collect();
                fs::write(
                    root.0.join(format!("btc_{venue}.json")),
                    serde_json::to_vec(
                        &json!({"venue":venue,"symbol":"BTC","coin":"BTC","window_start_ms":start,"window_end_ms":start+24*HOUR_MS,
                    "published_interval_hours":cadence,"coverage_status":"COMPLETE","candles":candles,"funding":funding}),
                    )?,
                )?;
            }
            let run = |slip: f64| -> Result<serde_json::Value> {
                let mut tuned = cfg_for(&cfg, strategy, "BTC", left, "bitget");
                tuned
                    .params_mut(strategy)
                    .insert("slip_bps_per_leg".into(), json!(slip));
                run_cross_backtest_from_archive(
                    &tuned,
                    strategy,
                    Some("BTC"),
                    Some(left),
                    Some("bitget"),
                    false,
                    None,
                    Some(&root.0),
                )
            };
            let (base, stress) = (run(1.)?, run(2.)?);
            for report in [&base, &stress] {
                let perf = &report["performance"];
                assert!(
                    perf["end_equity"].as_f64().is_some_and(f64::is_finite),
                    "{left} {seed:#x}: {report}"
                );
                assert!(
                    perf["max_drawdown_pct"]
                        .as_f64()
                        .is_some_and(|dd| dd.is_finite() && dd >= 0.),
                    "{left} {seed:#x}"
                );
                let trades = perf["trades"].as_u64().unwrap();
                if quiet {
                    assert_eq!(trades, 0, "{left} {seed:#x}");
                } else {
                    traded += trades;
                }
            }
            assert_eq!(
                base["performance"]["trades"], stress["performance"]["trades"],
                "{left} {seed:#x}"
            );
            assert!(
                stress["performance"]["pnl"].as_f64().unwrap()
                    <= base["performance"]["pnl"].as_f64().unwrap() + 1e-9,
                "{left} {seed:#x}"
            );
        }
    }
    assert!(traded > 0);
    Ok(())
}
