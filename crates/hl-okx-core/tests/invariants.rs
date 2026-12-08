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
