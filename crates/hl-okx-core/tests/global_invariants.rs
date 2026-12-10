//! Seeded offline invariants for the public global market engine.
use anyhow::Result;
use hl_okx_core::{
    config::load_config,
    global::{
        canonical_asset_from_cfg, classify_asset,
        risk::assess_opportunity,
        scoring::{score_snapshots, verify_books, Opportunity, OpportunityKind},
        venues::{build_adapter, util::vwap_fill_price, VENUES},
        watch::{summarize_global_watch_logs, GlobalWatchObservation, GlobalWatchSample},
        GlobalScanConfig, GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot,
    },
    types::{Book, Level},
    universe::is_banned_from_cfg,
    Config,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
};

const SEED: u64 = 0x87e5_33c2_48ab_a91f;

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

    fn choice(&mut self, count: u64) -> u64 {
        self.next() % count
    }
}

fn book(rng: &mut SplitMix64, mid: f64, size: f64) -> Book {
    let count = 3 + rng.choice(12);
    let mut bid = mid * 0.999;
    let mut ask = mid * 1.001;
    let mut bids = Vec::new();
    let mut asks = Vec::new();
    for _ in 0..count {
        bids.push(Level {
            px: bid,
            sz_base: rng.range(0.1, 3.) * size,
        });
        asks.push(Level {
            px: ask,
            sz_base: rng.range(0.1, 3.) * size,
        });
        bid *= rng.range(0.995, 0.9999);
        ask *= rng.range(1.0001, 1.005);
    }
    Book {
        bids,
        asks,
        ts_ms: None,
        request_sent_ms: None,
    }
}

#[test]
fn vwap_monotonicity_and_conservation() {
    for path in 0..256 {
        let seed = SEED + path;
        let mut rng = SplitMix64(seed);
        let mid = rng.range(0.02, 60_000.);
        let size = rng.range(0.0001, 100.);
        let b = book(&mut rng, mid, size);
        for (levels, buy) in [(&b.asks, true), (&b.bids, false)] {
            let depth: f64 = levels.iter().map(|l| l.px * l.sz_base).sum();
            let small = depth * rng.range(0.05, 0.45);
            let large = depth * rng.range(0.55, 0.98);
            let a = vwap_fill_price(levels, small).unwrap();
            let b = vwap_fill_price(levels, large).unwrap();
            let tolerance = a.average_price * 1e-12;
            assert!(
                if buy {
                    b.average_price + tolerance >= a.average_price
                } else {
                    b.average_price <= a.average_price + tolerance
                },
                "seed {seed:#x}, buy {buy}"
            );
            for (fill, notional) in [(a, small), (b, large)] {
                assert!(
                    (fill.average_price * fill.base_quantity - notional).abs() <= 1e-9 * notional,
                    "seed {seed:#x}"
                );
            }
            assert!(
                vwap_fill_price(levels, depth).is_some(),
                "exact depth, seed {seed:#x}, buy {buy}"
            );
            let above = f64::from_bits(depth.to_bits() + 1);
            assert!(
                vwap_fill_price(levels, above).is_none(),
                "above depth, seed {seed:#x}, buy {buy}"
            );
        }
    }
}

fn raw_symbol(id: GlobalVenueId, asset: &str) -> String {
    use GlobalVenueId::*;
    match id {
        OndoPerp => format!("{asset}-USD.P"),
        OndoSpot => format!("{asset}-USDC"),
        HlHip3 => format!("xyz:{asset}"),
        Aster | BybitPerp | BitgetPerp => format!("{asset}USDT"),
        Paradex => format!("{asset}-USD-PERP"),
        Ostium => format!("{asset}/USD"),
        OkxPerp => format!("{asset}-USDT-SWAP"),
        GatePerp | MexcPerp => format!("{asset}_USDT"),
        BybitSpot | BitgetSpot => format!("{asset}USDT"),
        MexcSpot => format!("{asset}USDT"),
        BingxSpot => format!("{asset}-USDT"),
        WooPerp => format!("PERP_{asset}_USDT"),
        CryptocomSpot => format!("{asset}_USD"),
        CryptocomPerp => format!("{asset}USD-PERP"),
        HtxSpot => format!("{}usdt", asset.to_ascii_lowercase()),
        BitfinexSpot => format!("t{asset}:USD"),
        CoinbaseSpot => format!("{asset}-USD"),
        KrakenSpot => format!("{asset}USD"),
        GateSpot | PoloniexSpot => format!("{asset}_USDT"),
        XtSpot => format!("{}_usdt", asset.to_ascii_lowercase()),
        BinanceSpot => format!("{asset}USDT"),
        OkxSpot | KucoinSpot => format!("{asset}-USDT"),
        WhitebitPerp => format!("{asset}_PERP"),
        WeexPerp => format!("{asset}USDT"),
        BingxPerp | HtxPerp => format!("{asset}-USDT"),
        ExtendedPerp => format!("{asset}-USD"),
        BitfinexPerp => format!("t{asset}F0:USTF0"),
        DydxPerp => format!("{asset}-USD"),
        BackpackPerp => format!("{asset}_USDC_PERP"),
        KrakenPerp => format!("PF_{asset}USD"),
        DeribitPerp => format!("{asset}_USDC-PERPETUAL"),
        BinancePerp => format!("{asset}USDT"),
        KucoinPerp => format!("{asset}USDTM"),
        HlPerp | Lighter => asset.into(),
    }
}

fn quote(id: GlobalVenueId, asset: &str, mid: f64) -> MarketQuote {
    use GlobalVenueId::*;
    let kind = match id {
        OndoSpot => InstrumentKind::Spot,
        Ostium => InstrumentKind::Oracle,
        _ => InstrumentKind::Perpetual,
    };
    let currency = match id {
        OndoSpot | HlPerp | Lighter | DydxPerp | BackpackPerp | DeribitPerp => "USDC",
        Aster | OkxPerp | BybitPerp | BitgetPerp | GatePerp => "USDT",
        _ => "USD",
    };
    MarketQuote {
        venue_id: id,
        venue: build_adapter(id, "xyz").venue_name(),
        raw_symbol: raw_symbol(id, asset),
        canonical_asset: asset.into(),
        quote_currency: currency.into(),
        asset_class: classify_asset(asset),
        instrument_kind: kind,
        bid: mid * 0.999,
        ask: mid * 1.001,
        executable_top: !matches!(id, Ostium | HlHip3 | DydxPerp | BackpackPerp),
        mark_price: Some(mid),
        index_price: Some(mid),
        funding_rate_period: Some(0.0001),
        funding_interval_hours: Some(1.),
        maker_bps: Some(1.),
        taker_bps: Some(5.),
        market_id: None,
        market_open: Some(true),
        has_l2_book: kind != InstrumentKind::Oracle,
        ts_ms: None,
        quote_volume_24h: None,
        open_interest: None,
    }
}

fn snapshot(quotes: Vec<MarketQuote>) -> Vec<VenueSnapshot> {
    let mut venues = BTreeMap::<String, Vec<MarketQuote>>::new();
    for q in quotes {
        venues.entry(q.venue.clone()).or_default().push(q);
    }
    venues
        .into_iter()
        .map(|(venue, quotes)| VenueSnapshot { venue, quotes })
        .collect()
}

fn one_opportunity(cfg: &Config) -> Opportunity {
    let quotes = vec![
        quote(GlobalVenueId::OndoPerp, "BTC", 100.),
        quote(GlobalVenueId::HlHip3, "BTC", 101.),
    ];
    score_snapshots(cfg, &snapshot(quotes), &GlobalScanConfig::default(), 0)
        .spread_opportunities
        .remove(0)
}

#[test]
fn scoring_directionality_fees_and_clean_only_invariants() -> Result<()> {
    let cfg = load_config(None)?;
    let mut cash_count = 0;
    let mut clean_count = 0;
    let mut warnings_count = 0;
    let mut fee_cases = [0; 4];
    for i in 0..128 {
        let seed = SEED + 0x1000 + i;
        let mut rng = SplitMix64(seed);
        let mut quotes = Vec::new();
        for id in VENUES {
            for asset in ["BTC", "NVDA", "NATGAS", "OPENAI", "SKHYNIX", "SKHX", "SKHY"] {
                let mut q = quote(id, asset, rng.range(90., 110.));
                q.index_price = (rng.choice(7) != 0).then(|| {
                    if asset == "BTC" {
                        rng.range(99.9, 100.1)
                    } else {
                        rng.range(99., 105.)
                    }
                });
                q.funding_rate_period = (rng.choice(6) != 0).then(|| rng.range(-0.001, 0.001));
                q.funding_interval_hours = Some(if rng.choice(2) == 0 { 1. } else { 8. });
                q.taker_bps = (rng.choice(5) != 0).then(|| rng.range(0., 8.));
                match rng.choice(12) {
                    0 => q.ask = q.bid / 2.,
                    1 => q.bid = f64::NAN,
                    2 => q.ask = f64::INFINITY,
                    3 => q.bid = 0.,
                    _ => {}
                }
                quotes.push(q);
            }
        }
        let snapshots = snapshot(quotes);
        let opts = GlobalScanConfig::default();
        let ts = if rng.choice(2) == 0 {
            0
        } else {
            2 * hl_okx_core::timeutil::DAY_MS
        };
        let all = score_snapshots(&cfg, &snapshots, &opts, ts);
        let clean = score_snapshots(
            &cfg,
            &snapshots,
            &GlobalScanConfig {
                clean_only: true,
                ..opts
            },
            ts,
        );
        cash_count += all.cash_and_carry_opportunities.len();
        clean_count += clean.spread_opportunities.len();
        for (stage, clean_only) in [(all, false), (clean, true)] {
            for (list, expected_kind) in [
                (&stage.spread_opportunities, None),
                (
                    &stage.cash_and_carry_opportunities,
                    Some(OpportunityKind::CashAndCarry),
                ),
                (
                    &stage.funding_opportunities,
                    Some(OpportunityKind::PerpPerp),
                ),
            ] {
                for o in list {
                    assert!(
                        expected_kind.is_none_or(|kind| o.kind == kind),
                        "seed {seed:#x}"
                    );
                    for symbol in [
                        &o.canonical_asset,
                        &o.long_leg.raw_symbol,
                        &o.short_leg.raw_symbol,
                    ] {
                        assert!(
                            !is_banned_from_cfg(symbol, &cfg),
                            "seed {seed:#x}: {symbol}"
                        );
                    }
                    assert_ne!(o.long_venue, o.short_venue, "seed {seed:#x}");
                    assert_ne!(
                        o.short_leg.instrument_kind,
                        InstrumentKind::Spot,
                        "seed {seed:#x}"
                    );
                    if o.kind == OpportunityKind::CashAndCarry {
                        assert_eq!(
                            (o.long_leg.instrument_kind, o.short_leg.instrument_kind),
                            (InstrumentKind::Spot, InstrumentKind::Perpetual)
                        );
                    }
                    let hazard = o.comparability_warnings.iter().any(|w| {
                        matches!(
                            w.as_str(),
                            "index_oracle_diverged"
                                | "pre_ipo_contract"
                                | "commodity_roll_risk"
                                | "missing_reference_price"
                                | "reference_price_diverged"
                                | "rwa_market_hours"
                        )
                    });
                    warnings_count += usize::from(hazard);
                    assert!(!clean_only || !hazard, "seed {seed:#x}");
                    let fee = o
                        .long_leg
                        .taker_bps
                        .zip(o.short_leg.taker_bps)
                        .map(|(a, b)| 2. * (a + b));
                    assert_eq!(o.round_trip_fee_bps, fee);
                    assert_eq!(o.net_spread_bps, fee.map(|fee| o.raw_spread_bps - fee));
                    let expected = match (o.net_spread_bps, o.funding_edge_per_hour_bps) {
                        (Some(net), Some(funding)) if net >= 0. && funding > 0. => {
                            fee_cases[0] += 1;
                            Some(0.)
                        }
                        (Some(net), Some(funding)) if funding > 0. => {
                            fee_cases[1] += 1;
                            Some(-net / funding)
                        }
                        (_, Some(funding)) if funding <= 0. => {
                            fee_cases[2] += 1;
                            None
                        }
                        _ => {
                            fee_cases[3] += 1;
                            None
                        }
                    };
                    assert_eq!(o.fee_breakeven_hours, expected, "seed {seed:#x}");
                }
            }
        }
    }
    assert!(
        cash_count > 0
            && clean_count > 0
            && warnings_count > 0
            && fee_cases.into_iter().all(|n| n > 0)
    );
    Ok(())
}

#[test]
fn l2_verification_monotonicity_across_notionals() -> Result<()> {
    let cfg = load_config(None)?;
    let opportunity = one_opportunity(&cfg);
    let rates = BTreeMap::from([("USD".into(), 1.)]);
    let mut verified = 0;
    let mut insufficient = 0;
    for i in 0..64 {
        let seed = SEED + 0x2000 + i;
        let mut rng = SplitMix64(seed);
        let long_mid = rng.range(90., 110.);
        let short_mid = rng.range(90., 110.);
        let size = if i % 2 == 0 {
            rng.range(30., 50.)
        } else {
            rng.range(0.1, 2.)
        };
        let long = book(&mut rng, long_mid, size);
        let short = book(&mut rng, short_mid, size);
        let small = verify_books(opportunity.clone(), Ok(&long), Ok(&short), &rates, 1000.);
        let large = verify_books(opportunity.clone(), Ok(&long), Ok(&short), &rates, 10000.);
        if large.l2_verified {
            verified += 1;
            assert!(small.l2_verified, "seed {seed:#x}");
            assert!(
                large.l2_exec_spread_bps.unwrap() <= small.l2_exec_spread_bps.unwrap() + 1e-9,
                "seed {seed:#x}"
            );
            assert!(
                large.l2_net_spread_bps.unwrap() <= small.l2_net_spread_bps.unwrap() + 1e-9,
                "seed {seed:#x}"
            );
        } else {
            insufficient += 1;
            assert!(large.l2_issue.is_some(), "seed {seed:#x}");
        }
    }
    assert!(verified > 0 && insufficient > 0);
    Ok(())
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove invariant fixture");
    }
}

fn observation(verified: bool, spread: f64) -> GlobalWatchObservation {
    GlobalWatchObservation {
        canonical_asset: "NVDA".into(),
        asset_class: classify_asset("NVDA"),
        kind: OpportunityKind::CashAndCarry,
        long_venue: "ondo_spot".into(),
        short_venue: "lighter".into(),
        l2_verified: verified,
        l2_exec_spread_bps: verified.then_some(spread + 10.),
        round_trip_fee_bps: Some(10.),
        l2_net_spread_bps: verified.then_some(spread),
        l2_long_depth_usd: Some(1200.),
        l2_short_depth_usd: Some(1200.),
        funding_edge_per_hour_bps: None,
        indicative_funding_apr_pct: None,
        market_hours_warning: false,
        comparability_warnings: vec![],
        index_divergence_bps: None,
        fee_breakeven_hours: None,
        l2_fee_breakeven_hours: None,
    }
}

#[test]
fn global_watch_persistence_and_session_boundary_invariants() -> Result<()> {
    let cfg = load_config(None)?;
    let root = Temp(hl_okx_core::download::report_directory(
        &std::env::temp_dir(),
    )?);
    let mut boundary_cases = 0;
    let mut failure_cases = 0;
    for i in 0..64 {
        let seed = SEED + 0x3000 + i;
        let mut rng = SplitMix64(seed);
        let sessions = 2 + rng.choice(2);
        let mut paths = Vec::new();
        let (
            mut total,
            mut successful,
            mut seen,
            mut verified,
            mut positive,
            mut episodes,
            mut longest,
        ) = (0, 0, 0, 0, 0, 0, 0);
        let mut ts = 1000;
        let mut previous_session_ended_positive = false;
        let none_positive = i % 8 == 0;
        for session in 0..sessions {
            let path = root.0.join(format!("{i}-{session}.jsonl"));
            let mut file = BufWriter::new(File::create(&path)?);
            let count = 8 + rng.choice(12);
            let mut streak = 0;
            for poll in 0..count {
                ts += 500 + rng.choice(5000) as i64;
                let event = if !none_positive && matches!(poll, 0 | 1) {
                    3
                } else if !none_positive && poll == 2 {
                    0
                } else if !none_positive && (poll == 3 || poll + 1 == count) {
                    3
                } else {
                    rng.choice(if none_positive { 3 } else { 6 })
                };
                let ok = event != 0;
                let has_candidate = event >= 2;
                let l2 = event >= 3 || event == 2 && none_positive;
                let is_positive = l2 && !none_positive && matches!(event, 3 | 4);
                let spread = if is_positive {
                    rng.range(0.1, 100.)
                } else {
                    rng.range(-100., 0.)
                };
                let sample = GlobalWatchSample {
                    ts_ms: ts,
                    ok,
                    error: (!ok).then(|| "synthetic failure".into()),
                    venues_ok: if ok { 2 } else { 0 },
                    venues_total: 2,
                    verified: has_candidate
                        .then(|| observation(l2, spread))
                        .into_iter()
                        .collect(),
                };
                serde_json::to_writer(&mut file, &sample)?;
                writeln!(file)?;
                total += 1;
                successful += usize::from(ok);
                seen += usize::from(has_candidate);
                verified += usize::from(l2);
                positive += usize::from(is_positive);
                if is_positive {
                    boundary_cases += usize::from(poll == 0 && previous_session_ended_positive);
                    episodes += usize::from(streak == 0);
                    streak += 1;
                    longest = longest.max(streak);
                } else {
                    failure_cases += usize::from(!ok && streak > 0);
                    streak = 0;
                }
            }
            previous_session_ended_positive = streak > 0;
            file.flush()?;
            paths.push(path);
        }
        let report = summarize_global_watch_logs(&cfg, &paths, &root.0)?;
        assert_eq!(
            (report.samples_total, report.samples_ok),
            (total, successful),
            "seed {seed:#x}"
        );
        let doc = serde_json::to_value(&report)?;
        let session_total: u64 = doc["sessions_summary"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["samples_total"].as_u64().unwrap())
            .sum();
        assert_eq!(session_total, total as u64);
        if seen == 0 {
            assert!(report.opportunities.is_empty());
            continue;
        }
        let [row] = report.opportunities.as_slice() else {
            panic!("seed {seed:#x}: expected one pair");
        };
        assert_eq!(
            (
                row.samples_seen,
                row.l2_verified_samples,
                row.positive_net_spread_samples,
                row.episodes,
                row.longest_positive_streak_samples
            ),
            (seen, verified, positive, episodes, longest),
            "seed {seed:#x}"
        );
        assert!(
            positive <= verified && verified <= seen && longest <= positive && episodes <= positive
        );
        assert_eq!(episodes == 0, positive == 0);
    }
    assert!(boundary_cases > 0 && failure_cases > 0);
    Ok(())
}

#[test]
fn leveraged_wrappers_check_blacklisted_underlyings_across_venues() -> Result<()> {
    let cfg = load_config(None)?;
    for id in VENUES {
        for underlying in ["CSOPSKHYNIX2L", "CSOPSKHX2S"] {
            assert!(
                canonical_asset_from_cfg(&raw_symbol(id, underlying), id.as_str(), &cfg).is_none()
            );
        }
    }
    assert_eq!(
        canonical_asset_from_cfg("CSOPSAMSUNG2L_USDT", "mexc_perp", &cfg).as_deref(),
        Some("CSOPSAMSUNG2L")
    );
    assert_eq!(
        canonical_asset_from_cfg("NCSKHYUNDAI2USD-USDT", "bingx_perp", &cfg).as_deref(),
        Some("NCSKHYUNDAI2USD")
    );
    Ok(())
}

#[test]
fn all_venues_registered_and_blacklist_proof() -> Result<()> {
    let cfg = load_config(None)?;
    assert_eq!(VENUES.len(), 42);
    assert_eq!(GlobalScanConfig::default().venues, VENUES);
    let mut names = BTreeSet::new();
    for id in VENUES {
        assert!(names.insert(id.as_str()));
        let adapter = build_adapter(id, "xyz");
        assert_eq!(adapter.id(), id);
        assert_eq!(
            adapter.venue_name(),
            if id == GlobalVenueId::HlHip3 {
                "hl_hip3_xyz"
            } else {
                id.as_str()
            }
        );
        for asset in ["SKHYNIX", "SKHYNIXTEST", "SKHX", "SKHY", "skhynix"] {
            for raw in [asset.into(), raw_symbol(id, asset)] {
                for name in [id.as_str(), &adapter.venue_name()] {
                    assert!(
                        canonical_asset_from_cfg(&raw, name, &cfg).is_none(),
                        "{name}: {raw}"
                    );
                }
            }
        }
        assert_eq!(
            canonical_asset_from_cfg(&raw_symbol(id, "BTC"), &adapter.venue_name(), &cfg)
                .as_deref(),
            Some("BTC")
        );
    }
    Ok(())
}

#[test]
fn index_divergence_symmetry_and_threshold() -> Result<()> {
    let cfg = load_config(None)?;
    let mut opportunity = one_opportunity(&cfg);
    let (mut flagged, mut clear) = (0, 0);
    for i in 0..128 {
        let seed = SEED + 0x4000 + i;
        let mut rng = SplitMix64(seed);
        let a = rng.range(0.01, 100_000.);
        let b = a * rng.range(0.2, 3.0);
        let threshold = rng.range(0., 15_000.);
        opportunity.long_leg.index_price = Some(a);
        opportunity.short_leg.index_price = Some(b);
        let forward = assess_opportunity(&opportunity, threshold);
        std::mem::swap(&mut opportunity.long_leg, &mut opportunity.short_leg);
        let reverse = assess_opportunity(&opportunity, threshold);
        let divergence = forward.index_divergence_bps.unwrap();
        assert!(divergence >= 0. && divergence.is_finite(), "seed {seed:#x}");
        assert_eq!(
            reverse.index_divergence_bps,
            Some(divergence),
            "seed {seed:#x}"
        );
        assert_eq!(divergence, (a - b).abs() / (a / 2. + b / 2.) * 10_000.);
        let warning = |risk: &hl_okx_core::global::risk::RiskAssessment| {
            risk.warnings.iter().any(|w| w == "index_oracle_diverged")
        };
        assert_eq!(warning(&forward), divergence > threshold, "seed {seed:#x}");
        assert_eq!(warning(&reverse), warning(&forward));
        assert!(
            !warning(&assess_opportunity(&opportunity, divergence)),
            "seed {seed:#x}"
        );
        flagged += usize::from(warning(&forward));
        clear += usize::from(!warning(&forward));
    }
    assert!(flagged > 0 && clear > 0);
    Ok(())
}

#[test]
fn portfolio_allocation_conservation_and_cap_invariants() -> Result<()> {
    use hl_okx_core::{
        global::{
            carry::{CarryArchive, FundingPoint},
            portfolio::{allocate_portfolio, PortfolioConfig},
        },
        timeutil::{DAY_MS, HOUR_MS},
    };
    let assets = ["BTC", "ETH", "SOL", "NVDA", "MU"];
    let venues = ["aster", "lighter", "okx_perp", "ondo_perp", "hl_perp"];
    for scenario in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(scenario));
        let mut archives = Vec::new();
        let mut keys = BTreeSet::new();
        let count = 1 + rng.choice(12) as usize;
        while archives.len() < count {
            let asset = assets[rng.choice(assets.len() as u64) as usize];
            let long = venues[rng.choice(venues.len() as u64) as usize];
            let short = venues[rng.choice(venues.len() as u64) as usize];
            if long == short || !keys.insert((asset, long, short)) {
                continue;
            }
            let mut funding = || {
                let bias = rng.range(-0.0015, 0.0015);
                (0..12)
                    .map(|i| FundingPoint {
                        ts_ms: i * 4 * HOUR_MS + rng.choice(1000) as i64,
                        rate: bias + rng.range(-0.001, 0.001),
                    })
                    .collect()
            };
            archives.push(CarryArchive {
                canonical_asset: asset.into(),
                long_venue: long.into(),
                short_venue: short.into(),
                long_symbol: asset.into(),
                short_symbol: asset.into(),
                start_ms: 0,
                end_ms: 2 * DAY_MS,
                days: 2,
                long_funding: funding(),
                short_funding: funding(),
                long_taker_bps: rng.range(0., 8.),
                short_taker_bps: rng.range(0., 8.),
            });
        }
        let cfg = PortfolioConfig {
            capital_usd: rng.range(1000., 200_000.),
            extra_slip_bps: rng.range(0., 10.),
            max_per_asset_pct: rng.range(10., 100.),
            max_per_venue_pct: rng.range(15., 100.),
            max_long_venue_pct: (scenario & 1 != 0).then(|| rng.range(10., 100.)),
            max_short_venue_pct: (scenario & 2 != 0).then(|| rng.range(10., 100.)),
            max_pairs: 1 + rng.choice(12) as usize,
            min_net_apr_pct: rng.range(-10., 20.),
            max_carry_dd_bps: rng.range(5., 100.),
            export_csv: false,
        };
        let r = allocate_portfolio(&archives, &cfg)?;
        let close =
            |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "scenario {scenario}: {a} != {b}");
        close(r.allocated_capital_usd + r.idle_capital_usd, r.capital_usd);
        assert!((0. ..=cfg.capital_usd + 1e-6).contains(&r.allocated_capital_usd));
        assert!(r.allocations.len() <= cfg.max_pairs);
        assert!(r
            .asset_exposure
            .values()
            .all(|e| e.pct_of_capital <= cfg.max_per_asset_pct + 1e-6));
        if cfg.max_long_venue_pct.is_none() && cfg.max_short_venue_pct.is_none() {
            assert!(r
                .venue_exposure
                .values()
                .all(|e| e.pct_of_capital <= cfg.max_per_venue_pct + 1e-6));
        } else {
            for (exposure, cap) in [
                (&r.long_venue_exposure, cfg.max_long_venue_pct),
                (&r.short_venue_exposure, cfg.max_short_venue_pct),
            ] {
                assert!(exposure
                    .values()
                    .all(|e| e.pct_of_capital <= cap.unwrap_or(cfg.max_per_venue_pct) + 1e-6));
            }
        }
        for a in &r.allocations {
            assert!(a.net_apr_pct >= cfg.min_net_apr_pct - 1e-9);
            assert!(a.max_carry_drawdown_bps <= cfg.max_carry_dd_bps + 1e-9);
        }
        close(
            r.allocations.iter().map(|a| a.notional_usd).sum(),
            r.allocated_capital_usd,
        );
        close(
            r.long_venue_exposure.values().map(|e| e.usd).sum(),
            r.allocated_capital_usd,
        );
        close(
            r.short_venue_exposure.values().map(|e| e.usd).sum(),
            r.allocated_capital_usd,
        );
        close(
            r.venue_exposure.values().map(|e| e.usd).sum(),
            2. * r.allocated_capital_usd,
        );
        close(
            r.allocations.iter().map(|a| a.net_carry_usd).sum(),
            r.total_net_carry_usd,
        );
        close(
            r.allocations.iter().map(|a| a.gross_funding_usd).sum(),
            r.total_gross_funding_usd,
        );
        close(
            r.allocations.iter().map(|a| a.round_trip_cost_usd).sum(),
            r.total_round_trip_cost_usd,
        );
        close(
            r.total_gross_funding_usd - r.total_round_trip_cost_usd,
            r.total_net_carry_usd,
        );
        close(
            r.daily_curve.last().unwrap().cumulative_net_usd,
            r.total_net_carry_usd,
        );
        close(
            r.daily_curve.iter().map(|d| d.daily_gross_usd).sum(),
            r.total_gross_funding_usd,
        );
        for i in (1..archives.len()).rev() {
            archives.swap(i, rng.choice((i + 1) as u64) as usize);
        }
        let shuffled = allocate_portfolio(&archives, &cfg)?;
        assert_eq!(
            serde_json::to_vec(&r)?,
            serde_json::to_vec(&shuffled)?,
            "scenario {scenario}"
        );
        archives[0].canonical_asset = "SKHYNIX".into();
        assert!(allocate_portfolio(&archives, &cfg).is_err());
    }
    Ok(())
}

#[test]
fn basis_carry_conservation_and_delta_neutrality_invariants() -> Result<()> {
    use hl_okx_core::{
        global::{
            basis_carry::{
                evaluate_basis_carry, evaluate_basis_carry_with_entry, BasisCarryArchive,
                CandlePoint,
            },
            carry::{CarryArchive, CarryEvalConfig, FundingPoint},
        },
        timeutil::{DAY_MS, HOUR_MS},
    };
    for path in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(path));
        let mut long = Vec::new();
        let mut short = Vec::new();
        let mut long_funding = Vec::new();
        let mut short_funding = Vec::new();
        for i in 1..=15 {
            let price = rng.range(0.05, 100_000.);
            let ts = i * HOUR_MS;
            long.push(CandlePoint {
                ts_ms: ts,
                close: price,
            });
            short.push(CandlePoint {
                ts_ms: ts,
                close: price * rng.range(0.98, 1.02),
            });
            long_funding.push(FundingPoint {
                ts_ms: ts - 1,
                rate: rng.range(-0.001, 0.001),
            });
            short_funding.push(FundingPoint {
                ts_ms: ts,
                rate: rng.range(-0.001, 0.001),
            });
        }
        let mut a = BasisCarryArchive {
            carry: CarryArchive {
                canonical_asset: "BTC".into(),
                long_venue: "hl_perp".into(),
                short_venue: "binance_perp".into(),
                long_symbol: "BTC".into(),
                short_symbol: "BTCUSDT".into(),
                start_ms: 0,
                end_ms: DAY_MS,
                days: 1,
                long_taker_bps: rng.range(0., 10.),
                short_taker_bps: rng.range(0., 10.),
                long_funding,
                short_funding,
            },
            long_candles: long,
            short_candles: short,
        };
        let cfg = CarryEvalConfig {
            notional_usd: rng.range(100., 100_000.),
            extra_slip_bps: rng.range(0., 12.),
        };
        let r = evaluate_basis_carry(&a, &cfg)?;
        assert!(
            (r.combined_net_usd - (r.funding_gross_usd + r.basis_pnl_usd - r.round_trip_cost_usd))
                .abs()
                < 1e-6,
            "path {path}"
        );
        assert!(r.combined_max_dd_usd >= 0. && r.funding_max_dd_bps >= 0.);
        let threshold = rng.range(-250., 250.);
        let gated = evaluate_basis_carry_with_entry(&a, &cfg, Some(threshold))?;
        assert_eq!(
            gated.combined_net_usd,
            gated.funding_gross_usd + gated.basis_pnl_usd - gated.round_trip_cost_usd
        );
        let timing = gated.entry_timing.expect("entry metadata");
        if let Some(entry) = timing.entry_ts_ms {
            for candle in &mut a.short_candles {
                if candle.ts_ms > entry {
                    candle.close *= rng.range(0.5, 2.);
                }
            }
            let changed = evaluate_basis_carry_with_entry(&a, &cfg, Some(threshold))?;
            assert_eq!(
                changed.entry_timing.expect("entry metadata").entry_ts_ms,
                Some(entry)
            );
        } else {
            assert_eq!(
                [
                    gated.combined_net_usd,
                    gated.funding_gross_usd,
                    gated.basis_pnl_usd,
                    gated.round_trip_cost_usd,
                    gated.combined_max_dd_bps
                ],
                [0.; 5]
            );
        }
        a.short_candles.clone_from(&a.long_candles);
        assert_eq!(evaluate_basis_carry(&a, &cfg)?.basis_pnl_usd, 0.);
        a.carry.canonical_asset = "SKHYNIX".into();
        assert!(evaluate_basis_carry(&a, &cfg).is_err());
    }
    Ok(())
}

#[test]
fn shadow_replay_conservation_cap_and_circuit_invariants() -> Result<()> {
    use hl_okx_core::{
        global::shadow::{simulate_global_shadow, ShadowConfig},
        timeutil::HOUR_MS,
    };
    let assets = ["BTC", "ETH", "SOL", "NVDA"];
    let venues = ["lighter", "aster", "binance_perp", "hl_perp"];
    let mut tripped = 0;
    let mut entries = 0;
    let mut skipped_gaps = 0;
    for path in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(128 + path));
        let cfg = ShadowConfig {
            capital_usd: rng.range(1000., 200_000.),
            max_per_asset_pct: rng.range(15., 90.),
            max_per_venue_pct: rng.range(15., 90.),
            max_long_venue_pct: (path & 1 != 0).then(|| rng.range(15., 100.)),
            max_short_venue_pct: (path & 2 != 0).then(|| rng.range(15., 100.)),
            max_positions: 1 + rng.choice(8) as usize,
            max_drawdown_pct: rng.range(0.001, 0.1),
            ..ShadowConfig::default()
        };
        let mut samples = Vec::new();
        let mut ts = 0;
        for _ in 0..4 + rng.choice(17) {
            let mut verified = Vec::new();
            for (i, asset) in assets.iter().enumerate() {
                if rng.choice(5) == 0 {
                    continue;
                }
                let mut o = observation(rng.choice(8) != 0, rng.range(-150., 150.));
                o.canonical_asset = (*asset).into();
                o.long_venue = venues[i].into();
                o.short_venue = venues[(i + 1) % venues.len()].into();
                o.l2_long_depth_usd = Some(rng.range(0., cfg.capital_usd));
                o.l2_short_depth_usd = Some(rng.range(0., cfg.capital_usd));
                o.indicative_funding_apr_pct = Some(rng.range(-5., 40.));
                o.funding_edge_per_hour_bps = Some(rng.range(-0.5, 4.));
                o.l2_fee_breakeven_hours = Some(rng.range(0., 190.));
                o.market_hours_warning = rng.choice(8) == 0;
                if rng.choice(8) == 0 {
                    o.comparability_warnings
                        .push("missing_reference_price".into());
                }
                verified.push(o);
            }
            samples.push(GlobalWatchSample {
                ts_ms: ts,
                ok: rng.choice(7) != 0,
                error: None,
                venues_ok: 4,
                venues_total: 4,
                verified,
            });
            ts += if rng.choice(4) == 0 {
                2 * HOUR_MS
            } else {
                HOUR_MS / 4
            };
        }
        for end in 1..=samples.len() {
            let r = simulate_global_shadow(&samples[..end], &cfg)?;
            assert!(
                (r.final_equity_usd
                    - (cfg.capital_usd + r.total_accrued_funding_usd + r.total_spread_pnl_usd
                        - r.total_fees_slip_usd))
                    .abs()
                    < 1e-6
            );
            assert!(r.open_positions.len() <= cfg.max_positions);
            let mut asset_used = BTreeMap::<&str, f64>::new();
            let mut long_used = BTreeMap::<&str, f64>::new();
            let mut short_used = BTreeMap::<&str, f64>::new();
            let mut combined = BTreeMap::<&str, f64>::new();
            for pos in &r.open_positions {
                let key = &pos.key;
                let obs = samples
                    .iter()
                    .find(|s| s.ts_ms == pos.entry_ts_ms)
                    .unwrap()
                    .verified
                    .iter()
                    .find(|o| {
                        o.canonical_asset == key.canonical_asset
                            && o.long_venue == key.long_venue
                            && o.short_venue == key.short_venue
                    })
                    .unwrap();
                assert!(
                    pos.notional_usd
                        <= obs
                            .l2_long_depth_usd
                            .unwrap()
                            .min(obs.l2_short_depth_usd.unwrap())
                            + 1e-6
                );
                *asset_used.entry(&key.canonical_asset).or_default() += pos.notional_usd;
                *long_used.entry(&key.long_venue).or_default() += pos.notional_usd;
                *short_used.entry(&key.short_venue).or_default() += pos.notional_usd;
                *combined.entry(&key.long_venue).or_default() += pos.notional_usd;
                *combined.entry(&key.short_venue).or_default() += pos.notional_usd;
            }
            assert!(asset_used.values().sum::<f64>() <= cfg.capital_usd + 1e-6);
            let within = |used: &BTreeMap<&str, f64>, pct: f64| {
                used.values()
                    .all(|v| *v <= cfg.capital_usd * (pct / 100.) + 1e-6)
            };
            assert!(within(&asset_used, cfg.max_per_asset_pct));
            if cfg.max_long_venue_pct.is_none() && cfg.max_short_venue_pct.is_none() {
                assert!(within(&combined, cfg.max_per_venue_pct));
            } else {
                assert!(within(
                    &long_used,
                    cfg.max_long_venue_pct.unwrap_or(cfg.max_per_venue_pct)
                ));
                assert!(within(
                    &short_used,
                    cfg.max_short_venue_pct.unwrap_or(cfg.max_per_venue_pct)
                ));
            }
            if let Some(i) = r
                .events
                .iter()
                .position(|e| e.event_type == "circuit_tripped")
            {
                assert!(r.events[i + 1..].iter().all(|e| e.event_type != "entry"));
            }
            if end == samples.len() {
                tripped += usize::from(r.circuit_tripped);
                entries += r.events.iter().filter(|e| e.event_type == "entry").count();
                skipped_gaps += usize::from(r.skipped_gap_hours > 0.);
            }
        }
        let mut banned = observation(true, 100.);
        banned.canonical_asset = "SKHYNIX".into();
        samples[0].verified.push(banned);
        assert!(simulate_global_shadow(&samples, &cfg).is_err());
    }
    assert!(tripped > 0 && entries > 0 && skipped_gaps > 0);
    Ok(())
}

#[test]
fn basis_portfolio_conservation_cap_and_diversification_invariants() -> Result<()> {
    use hl_okx_core::{
        global::{
            basis_carry::{BasisCarryArchive, CandlePoint},
            basis_portfolio::{allocate_basis_portfolio, BasisPortfolioConfig, RankBy},
            carry::{CarryArchive, FundingPoint},
        },
        timeutil::{DAY_MS, HOUR_MS},
    };
    let assets = ["BTC", "ETH", "SOL", "NVDA"];
    let venues = ["hl_perp", "binance_perp", "lighter", "aster"];
    for path in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(512 + path));
        let mut pairs = BTreeSet::new();
        let mut archives = Vec::new();
        let count = 2 + rng.choice(10) as usize;
        while archives.len() < count {
            let a = assets[rng.choice(4) as usize];
            let l = venues[rng.choice(4) as usize];
            let s = venues[rng.choice(4) as usize];
            if l == s || !pairs.insert((a, l, s)) {
                continue;
            }
            let mut long = Vec::new();
            let mut short = Vec::new();
            let mut funding = Vec::new();
            let mid = rng.range(10., 2000.);
            for i in 1..=12 {
                let ts = i * 3 * HOUR_MS;
                let price = mid * rng.range(0.95, 1.05);
                if i <= 2 || rng.choice(5) != 0 {
                    long.push(CandlePoint {
                        ts_ms: ts,
                        close: price,
                    });
                    short.push(CandlePoint {
                        ts_ms: ts,
                        close: price * rng.range(0.99, 1.01),
                    });
                }
                funding.push(FundingPoint {
                    ts_ms: ts,
                    rate: rng.range(-0.001, 0.001),
                });
            }
            archives.push(BasisCarryArchive {
                carry: CarryArchive {
                    canonical_asset: a.into(),
                    long_venue: l.into(),
                    short_venue: s.into(),
                    long_symbol: a.into(),
                    short_symbol: a.into(),
                    start_ms: rng.choice(1000) as i64,
                    end_ms: 2 * DAY_MS,
                    days: 2,
                    long_taker_bps: rng.range(0., 10.),
                    short_taker_bps: rng.range(0., 10.),
                    long_funding: vec![],
                    short_funding: funding,
                },
                long_candles: long,
                short_candles: short,
            });
        }
        let cfg = BasisPortfolioConfig {
            capital_usd: rng.range(10_000., 250_000.),
            extra_slip_bps: rng.range(0., 12.),
            max_pairs: 1 + rng.choice(8) as usize,
            max_per_asset_pct: rng.range(10., 90.),
            max_per_venue_pct: rng.range(10., 90.),
            max_long_venue_pct: (path & 1 != 0).then(|| rng.range(15., 100.)),
            max_short_venue_pct: (path & 2 != 0).then(|| rng.range(15., 100.)),
            min_combined_apr_pct: rng.range(-50., 10.),
            max_combined_dd_bps: rng.range(30., 300.),
            weight_mode: Default::default(),
            max_per_pair_pct: None,
            max_pair_corr: None,
            max_quote_mismatch_pct: None,
            min_regime: None,
            min_persistence_pct: None,
            rank_by: if path % 3 == 0 {
                RankBy::Calmar
            } else {
                RankBy::Apr
            },
            export_csv: false,
        };
        let weighted_cfg = BasisPortfolioConfig {
            weight_mode: hl_okx_core::global::basis_portfolio::WeightMode::InvVol,
            max_per_pair_pct: Some(rng.range(5., 70.)),
            ..cfg.clone()
        };
        let weighted = allocate_basis_portfolio(&archives, &weighted_cfg)?;
        let cap = |pct: f64| cfg.capital_usd * (pct / 100.) + 1e-9;
        assert_eq!(
            weighted
                .allocations
                .iter()
                .map(|a| a.notional_usd)
                .sum::<f64>(),
            weighted.allocated_capital_usd
        );
        assert!(weighted.allocated_capital_usd <= cap(100.));
        assert!(weighted
            .allocations
            .iter()
            .all(|a| a.notional_usd <= cap(weighted_cfg.max_per_pair_pct.unwrap())));
        assert!(weighted
            .asset_exposure
            .values()
            .all(|e| e.usd <= cap(cfg.max_per_asset_pct)));
        if cfg.max_long_venue_pct.is_some() || cfg.max_short_venue_pct.is_some() {
            assert!(weighted
                .long_venue_exposure
                .values()
                .all(|e| e.usd <= cap(cfg.max_long_venue_pct.unwrap_or(cfg.max_per_venue_pct))));
            assert!(weighted
                .short_venue_exposure
                .values()
                .all(|e| e.usd <= cap(cfg.max_short_venue_pct.unwrap_or(cfg.max_per_venue_pct))));
        } else {
            assert!(weighted
                .venue_exposure
                .values()
                .all(|e| e.usd <= cap(cfg.max_per_venue_pct)));
        }
        let treasury_pct = if path % 8 == 0 {
            0.
        } else {
            rng.range(0., 100.)
        };
        for base in [&cfg, &weighted_cfg] {
            let treasury_cfg = BasisPortfolioConfig {
                max_quote_mismatch_pct: Some(treasury_pct),
                ..base.clone()
            };
            let treasury = allocate_basis_portfolio(&archives, &treasury_cfg)?;
            let is_usdc = |venue: &str| matches!(venue, "hl_perp" | "lighter");
            let mismatch: f64 = treasury
                .allocations
                .iter()
                .filter(|a| is_usdc(&a.long_venue) != is_usdc(&a.short_venue))
                .map(|a| a.notional_usd)
                .sum();
            assert_eq!(treasury.quote_mismatch_notional_usd, Some(mismatch));
            assert!(mismatch <= cap(treasury_pct), "path {path}");
            assert_eq!(
                treasury.allocated_capital_usd,
                treasury
                    .allocations
                    .iter()
                    .map(|a| a.notional_usd)
                    .sum::<f64>()
            );
            assert!(treasury.allocated_capital_usd <= cap(100.));
            assert!(treasury
                .asset_exposure
                .values()
                .all(|e| e.usd <= cap(cfg.max_per_asset_pct)));
            if cfg.max_long_venue_pct.is_some() || cfg.max_short_venue_pct.is_some() {
                assert!(
                    treasury
                        .long_venue_exposure
                        .values()
                        .all(|e| e.usd
                            <= cap(cfg.max_long_venue_pct.unwrap_or(cfg.max_per_venue_pct)))
                );
                assert!(treasury.short_venue_exposure.values().all(
                    |e| e.usd <= cap(cfg.max_short_venue_pct.unwrap_or(cfg.max_per_venue_pct))
                ));
            } else {
                assert!(treasury
                    .venue_exposure
                    .values()
                    .all(|e| e.usd <= cap(cfg.max_per_venue_pct)));
            }
        }
        let symmetric = allocate_basis_portfolio(
            &archives,
            &BasisPortfolioConfig {
                max_per_asset_pct: 100.,
                max_per_venue_pct: 100.,
                max_long_venue_pct: None,
                max_short_venue_pct: None,
                max_per_pair_pct: None,
                ..weighted_cfg
            },
        )?;
        for a in &symmetric.allocations {
            for b in &symmetric.allocations {
                if a.hourly_vol_bps < b.hourly_vol_bps {
                    assert!(a.notional_usd + 1e-9 >= b.notional_usd);
                }
            }
        }
        let r = allocate_basis_portfolio(&archives, &cfg)?;
        let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "path {path}: {a} != {b}");
        close(
            r.allocated_capital_usd + r.idle_capital_usd,
            cfg.capital_usd,
        );
        assert!((0. ..=cfg.capital_usd + 1e-6).contains(&r.allocated_capital_usd));
        assert!(r.allocations.len() <= cfg.max_pairs);
        assert!(r
            .asset_exposure
            .values()
            .all(|e| e.pct_of_capital <= cfg.max_per_asset_pct + 1e-6));
        close(
            r.asset_exposure.values().map(|e| e.usd).sum(),
            r.allocated_capital_usd,
        );
        close(
            r.venue_exposure.values().map(|e| e.usd).sum(),
            2. * r.allocated_capital_usd,
        );
        if cfg.max_long_venue_pct.is_none() && cfg.max_short_venue_pct.is_none() {
            assert!(r
                .venue_exposure
                .values()
                .all(|e| e.pct_of_capital <= cfg.max_per_venue_pct + 1e-6));
        } else {
            for (rows, cap) in [
                (&r.long_venue_exposure, cfg.max_long_venue_pct),
                (&r.short_venue_exposure, cfg.max_short_venue_pct),
            ] {
                assert!(rows
                    .values()
                    .all(|e| e.pct_of_capital <= cap.unwrap_or(cfg.max_per_venue_pct) + 1e-6));
                close(rows.values().map(|e| e.usd).sum(), r.allocated_capital_usd);
            }
        }
        assert!(
            r.portfolio_combined_max_dd_bps <= r.weighted_pair_dd_bps + 1e-6,
            "path {path}"
        );
        close(
            r.total_combined_net_usd,
            r.total_funding_gross_usd + r.total_basis_pnl_usd - r.total_round_trip_cost_usd,
        );
        close(
            r.allocations.iter().map(|a| a.combined_net_usd).sum(),
            r.total_combined_net_usd,
        );
        close(
            r.daily_curve.iter().map(|d| d.daily_net_change_usd).sum(),
            r.total_combined_net_usd,
        );
        close(
            r.daily_curve.last().map_or(0., |d| d.cumulative_net_usd),
            r.total_combined_net_usd,
        );
        for i in (1..archives.len()).rev() {
            archives.swap(i, rng.choice((i + 1) as u64) as usize);
        }
        assert_eq!(
            serde_json::to_vec(&r)?,
            serde_json::to_vec(&allocate_basis_portfolio(&archives, &cfg)?)?
        );
        archives[0].carry.canonical_asset = "SKHYNIX".into();
        assert!(allocate_basis_portfolio(&archives, &cfg).is_err());
    }
    Ok(())
}

#[test]
fn scorecard_bounds_tier_gates_and_determinism_invariants() -> Result<()> {
    use hl_okx_core::{
        global::{
            basis_carry::{BasisCarryArchive, CandlePoint},
            carry::{CarryArchive, FundingPoint},
            scorecard::{score_basis_archives, DeployTier, ScorecardConfig},
        },
        timeutil::{DAY_MS, HOUR_MS},
    };
    for scenario in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(1024 + scenario));
        let mut archives = Vec::new();
        for asset in ["BTC", "ETH", "SOL"] {
            let mut short_candles = Vec::new();
            let mut long_candles = Vec::new();
            let mut short_funding = Vec::new();
            for hour in 0..48 {
                let ts_ms = hour * HOUR_MS;
                let close = rng.range(99., 101.);
                if hour < 2 || rng.choice(20) != 0 {
                    long_candles.push(CandlePoint { ts_ms, close });
                    short_candles.push(CandlePoint {
                        ts_ms,
                        close: close * rng.range(0.999, 1.001),
                    });
                }
                short_funding.push(FundingPoint {
                    ts_ms,
                    rate: rng.range(-0.0005, 0.001),
                });
            }
            archives.push(BasisCarryArchive {
                carry: CarryArchive {
                    canonical_asset: asset.into(),
                    long_venue: "hl_perp".into(),
                    short_venue: "lighter".into(),
                    long_symbol: asset.into(),
                    short_symbol: asset.into(),
                    start_ms: 0,
                    end_ms: 2 * DAY_MS,
                    days: 2,
                    long_taker_bps: rng.range(0., 10.),
                    short_taker_bps: 0.,
                    long_funding: vec![],
                    short_funding,
                },
                long_candles,
                short_candles,
            });
        }
        let cfg = ScorecardConfig {
            window_days: 1 + rng.choice(3) as u32,
            extra_slip_bps: rng.range(0., 20.),
            min_apr_pct: rng.range(-2., 50.),
            max_dd_bps: rng.range(1., 100.),
            min_persistence_pct: rng.range(0., 100.),
            export_csv: false,
        };
        let report = score_basis_archives(&archives, &cfg)?;
        assert_eq!(
            report.tier_a_count + report.tier_b_count + report.tier_c_count,
            report.total_pairs
        );
        for row in &report.rows {
            let scores = [
                row.persistence_score,
                row.basis_risk_score,
                row.cost_efficiency_score,
                row.return_quality_score,
            ];
            assert!(scores.iter().all(|v| (0. ..=25.).contains(v)));
            assert!((0. ..=100.).contains(&row.total_score));
            assert!((scores.iter().sum::<f64>() - row.total_score).abs() < 1e-9);
            let passes = row.total_score >= 70.
                && row.combined_net_apr_pct >= cfg.min_apr_pct
                && row.funding_net_apr_pct > 0.
                && row.combined_max_dd_bps <= cfg.max_dd_bps
                && row.funding_persistence_pct >= cfg.min_persistence_pct
                && row.coverage_pct >= 95.;
            assert_eq!(row.tier == DeployTier::TierA, passes);
            assert_eq!(row.blocking_gates.is_empty(), passes);
        }
        for i in (1..archives.len()).rev() {
            archives.swap(i, rng.choice((i + 1) as u64) as usize);
        }
        assert_eq!(
            serde_json::to_vec(&report)?,
            serde_json::to_vec(&score_basis_archives(&archives, &cfg)?)?
        );
        archives[0].carry.canonical_asset = "SKHYNIX".into();
        assert!(score_basis_archives(&archives, &cfg).is_err());
    }
    Ok(())
}

#[test]
fn rebalance_conservation_turnover_and_risk_reduction_invariants() -> Result<()> {
    use hl_okx_core::global::rebalance::{
        plan_rebalance, LiveGate, PositionSpec, RebalanceAction, RebalanceConfig,
    };
    use std::collections::BTreeMap;
    for scenario in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(2048 + scenario));
        let mut current = Vec::new();
        let mut target = Vec::new();
        let mut gates = BTreeMap::new();
        for asset in ["BTC", "ETH", "SOL", "NVDA", "MU", "GOOGL"] {
            let mut position = || PositionSpec {
                canonical_asset: asset.into(),
                long_venue: "okx_perp".into(),
                short_venue: "lighter".into(),
                notional_usd: if rng.choice(4) == 0 {
                    0.
                } else {
                    rng.range(1., 20_000.)
                },
            };
            current.push(position());
            target.push(position());
            gates.insert(
                (asset.into(), "okx_perp".into(), "lighter".into()),
                LiveGate {
                    l2_verified: false,
                    min_depth_usd: None,
                    has_hard_hazard: true,
                    market_hours_warning: true,
                    round_trip_fee_bps: None,
                    indicative_funding_apr_pct: None,
                    l2_fee_breakeven_hours: None,
                    l2_exec_spread_bps: Some(rng.range(-50., 50.)),
                },
            );
        }
        let cfg = RebalanceConfig {
            max_turnover_usd: (scenario % 2 == 0).then(|| rng.range(1., 40_000.)),
            min_trade_usd: rng.range(0., 1000.),
            ..Default::default()
        };
        let mut clean = gates.clone();
        for gate in clean.values_mut() {
            gate.l2_verified = true;
            gate.min_depth_usd = Some(25_000.);
            gate.has_hard_hazard = false;
            gate.market_hours_warning = false;
        }
        let gated = |minimum| {
            plan_rebalance(
                &current,
                &target,
                Some(&clean),
                &RebalanceConfig {
                    min_live_exec_spread_bps: Some(minimum),
                    ..cfg.clone()
                },
            )
        };
        let low = gated(-10.)?;
        let high = gated(10.)?;
        for (a, b) in low.instructions.iter().zip(&high.instructions) {
            if a.raw_delta_usd < 0. {
                assert_eq!(a.planned_delta_usd, b.planned_delta_usd);
                assert_ne!(b.action, RebalanceAction::Blocked);
            }
            if a.reasons.contains(&"live_exec_spread_below_min") {
                assert!(b.reasons.contains(&"live_exec_spread_below_min"));
            }
        }
        let live = (scenario % 3 != 0).then_some(&gates);
        let report = plan_rebalance(&current, &target, live, &cfg)?;
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-6);
        for row in &report.instructions {
            near(
                row.post_notional_usd,
                row.current_usd + row.planned_delta_usd,
            );
            assert!(row.post_notional_usd >= 0.);
            if row.raw_delta_usd < 0. {
                assert_ne!(row.action, RebalanceAction::Blocked);
            }
        }
        near(
            report.total_turnover_usd,
            report
                .instructions
                .iter()
                .map(|r| r.planned_delta_usd.abs())
                .sum(),
        );
        near(
            report.planned_post_notional_usd,
            report
                .instructions
                .iter()
                .map(|r| r.post_notional_usd)
                .sum(),
        );
        near(
            report.total_estimated_cost_usd,
            report
                .instructions
                .iter()
                .map(|r| r.estimated_cost_usd)
                .sum(),
        );
        assert!(cfg
            .max_turnover_usd
            .is_none_or(|cap| report.total_turnover_usd <= cap + 1e-6));
        for rows in [&mut current, &mut target] {
            for i in (1..rows.len()).rev() {
                rows.swap(i, rng.choice((i + 1) as u64) as usize);
            }
        }
        assert_eq!(
            serde_json::to_vec(&report)?,
            serde_json::to_vec(&plan_rebalance(&current, &target, live, &cfg)?)?
        );
        target[0].canonical_asset = "SKHYNIX".into();
        assert!(plan_rebalance(&current, &target, live, &cfg).is_err());
    }
    Ok(())
}

#[test]
fn portfolio_stress_monotonicity_invariants() -> Result<()> {
    use hl_okx_core::{
        global::stress::{
            evaluate_stress, Exposure, HourlyMark, StressAllocation, StressConfig, StressPortfolio,
        },
        timeutil::HOUR_MS,
    };
    use std::collections::BTreeMap;
    for i in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(4096 + i));
        let capital = rng.range(100., 100_000.);
        let amount = rng.range(0., capital);
        let funding = rng.range(-1000., 1000.);
        let basis = rng.range(-1000., 1000.);
        let cost = rng.range(0., 1000.);
        let short = if i % 2 == 0 {
            "binance_perp"
        } else {
            "lighter"
        };
        let p = StressPortfolio {
            capital_usd: capital,
            allocated_capital_usd: amount,
            actual_span_days: 7.,
            total_funding_gross_usd: funding,
            total_basis_pnl_usd: basis,
            total_round_trip_cost_usd: cost,
            total_combined_net_usd: funding + basis - cost,
            allocations: vec![StressAllocation {
                long_symbol: String::new(),
                short_symbol: String::new(),
                long_venue: "binance_spot".into(),
                short_venue: short.into(),
                notional_usd: amount,
            }],
            venue_exposure: BTreeMap::from([
                ("binance_spot".into(), Exposure { usd: amount }),
                (short.into(), Exposure { usd: amount }),
            ]),
            asset_exposure: BTreeMap::from([("BTC".into(), Exposure { usd: amount })]),
            hourly_curve: (0..=175)
                .map(|h| HourlyMark {
                    ts_ms: h * HOUR_MS,
                    cumulative_net_usd: rng.range(-2000., 2000.),
                })
                .collect(),
        };
        let r = evaluate_stress(
            &p,
            StressConfig {
                assumed_leverage: rng.range(0.01, 20.),
                max_tolerable_loss_pct: rng.range(0., 100.),
            },
        )?;
        let s: Vec<_> = r.scenarios.iter().map(|r| r.pnl_usd).collect();
        assert!(s[4] <= s[3] && s[3] <= s[2]);
        assert!(s[6] <= s[5] && s[5] <= r.baseline_net_usd);
        assert!(s[9] <= s[8] && s[8] <= s[7] && s[7] <= 0.);
        let mismatch = if i % 2 == 0 { 0. } else { amount };
        assert_eq!(r.quote_mismatch_notional_usd, mismatch);
        assert!((s[10] + mismatch * 0.005).abs() < 1e-9);
        assert_eq!(s[11], s[10] * 2.);
        assert_eq!(s[12], s[10] * 4.);
        if mismatch == 0. {
            assert_eq!(s[10].to_bits(), 0);
        }
        assert!(s.into_iter().all(f64::is_finite));
        assert!(r.historical_tails.worst_168h.unwrap().pnl_usd <= 0.);
        assert!(r.scenarios.iter().all(|s| s.pnl_pct_of_capital.is_finite()));
    }
    Ok(())
}

#[test]
fn correlation_matrix_invariants() -> Result<()> {
    use hl_okx_core::{
        global::{
            basis_carry::BasisCarryArchive,
            correlation::{evaluate_correlation, CorrelationConfig},
        },
        timeutil::HOUR_MS,
    };
    for path in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(path));
        let marks: Vec<_> = (0..12)
            .map(|i| serde_json::json!({"ts_ms":i*HOUR_MS,"close":rng.range(99.,101.)}))
            .collect();
        let base: BasisCarryArchive = serde_json::from_value(serde_json::json!({
            "carry":{"canonical_asset":"BTC","long_venue":"hl_perp","short_venue":"lighter",
            "long_symbol":"BTC","short_symbol":"BTC","start_ms":0,"end_ms":24*HOUR_MS,"days":1,
            "long_taker_bps":0,"short_taker_bps":0,"long_funding":[],"short_funding":[]},
            "long_candles":(0..12).map(|i|serde_json::json!({"ts_ms":i*HOUR_MS,"close":100})).collect::<Vec<_>>(),
            "short_candles":marks
        }))?;
        let mut copy: BasisCarryArchive = serde_json::from_value(serde_json::to_value(&base)?)?;
        copy.carry.short_venue = "aster".into();
        let mut other: BasisCarryArchive = serde_json::from_value(serde_json::to_value(&base)?)?;
        other.carry.canonical_asset = "ETH".into();
        other.carry.long_symbol = "ETH".into();
        other.carry.short_symbol = "ETH".into();
        for c in &mut other.short_candles {
            c.close = rng.range(99., 101.);
        }
        let archives = [base, copy, other];
        let r = evaluate_correlation(&archives, None, &CorrelationConfig::default())?;
        assert!(r.effective_independent_bets.is_finite() && r.effective_independent_bets > 0.);
        for (i, row) in r.matrix.iter().enumerate() {
            assert_eq!(row[i], 1.);
            for (j, c) in row.iter().enumerate() {
                assert!((-1. ..=1.).contains(c));
                assert!((c - r.matrix[j][i]).abs() < 1e-12);
            }
        }
        assert!(r.redundant_pairs.iter().any(|c| c.corr == 1.
            && r.pairs[c.left].canonical_asset == "BTC"
            && r.pairs[c.right].canonical_asset == "BTC"));
        let positions = [
            hl_okx_core::global::rebalance::PositionSpec {
                canonical_asset: "BTC".into(),
                long_venue: "hl_perp".into(),
                short_venue: "lighter".into(),
                notional_usd: 7500.,
            },
            hl_okx_core::global::rebalance::PositionSpec {
                canonical_asset: "ETH".into(),
                long_venue: "hl_perp".into(),
                short_venue: "lighter".into(),
                notional_usd: 2500.,
            },
        ];
        let weighted =
            evaluate_correlation(&archives, Some(&positions), &CorrelationConfig::default())?;
        assert_eq!(weighted.pairs.len(), 2);
        assert_eq!(weighted.pairs[0].weight, 0.75);
        assert_eq!(weighted.pairs[1].weight, 0.25);
        assert_eq!(weighted.herfindahl_n, 1.6);
        use hl_okx_core::global::basis_portfolio::{
            allocate_basis_portfolio, BasisPortfolioConfig,
        };
        let cap = rng.range(0.3, 0.9);
        let selected = allocate_basis_portfolio(
            &archives,
            &BasisPortfolioConfig {
                min_combined_apr_pct: -1e6,
                max_combined_dd_bps: 1000.,
                max_per_venue_pct: 100.,
                max_pair_corr: Some(cap),
                max_per_asset_pct: 90.,
                max_long_venue_pct: Some(100.),
                max_short_venue_pct: Some(30.),
                ..Default::default()
            },
        )?;
        let selected: Vec<hl_okx_core::global::rebalance::PositionSpec> =
            serde_json::from_value(serde_json::to_value(selected.allocations)?)?;
        let report =
            evaluate_correlation(&archives, Some(&selected), &CorrelationConfig::default())?;
        for (i, row) in report.matrix.iter().enumerate() {
            assert!(row.iter().skip(i + 1).all(|r| *r <= cap + 1e-9));
        }
    }
    Ok(())
}

#[test]
fn alerts_escalation_and_counts_invariants() -> Result<()> {
    use hl_okx_core::global::alerts::{evaluate_alerts, AlertMetrics, AlertThresholds, Severity};
    for i in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(i));
        let mut m = AlertMetrics {
            oos_apr_pct: Some(rng.range(-10., 10.)),
            oos_dd_bps: Some(rng.range(0., 200.)),
            neff: Some(rng.range(1., 5.)),
            active_pairs: Some(2),
            custody_venue_pct: Some(rng.range(0., 100.)),
            quote_mismatch_pct: Some(rng.range(0., 100.)),
            preflight: Some((rng.choice(11) as usize, 10)),
            stress_within_limit: Some(i % 2 == 0),
        };
        let r = evaluate_alerts(&m, AlertThresholds::default())?;
        assert_eq!(r.counts.checks_evaluated, 7);
        assert_eq!(r.counts.ok + r.counts.warn + r.counts.critical, 7);
        assert_eq!(r.alerts.len(), r.counts.warn + r.counts.critical);
        assert_eq!(
            serde_json::to_vec(&r)?,
            serde_json::to_vec(&evaluate_alerts(&m, AlertThresholds::default())?)?
        );
        m.oos_dd_bps = Some(201.);
        let stressed = evaluate_alerts(&m, AlertThresholds::default())?;
        assert_eq!(stressed.overall_status, Severity::Critical);
        assert!(stressed.counts.critical >= r.counts.critical);
        assert!(!r.orders_submitted);
    }
    Ok(())
}

#[test]
fn funding_regime_invariants() -> Result<()> {
    use hl_okx_core::{
        global::{
            basis_carry::BasisCarryArchive,
            carry::{CarryArchive, FundingPoint},
            regime::{evaluate_regime, RegimeConfig},
        },
        timeutil::DAY_MS,
    };
    for trial in 0..128 {
        let mut rng = SplitMix64(SEED.wrapping_add(trial + 2026));
        let mut archives = Vec::new();
        for asset in ["BTC", "ETH", "SOL"] {
            let mut x = rng.range(-2., 2.) * 0.001;
            let funding = (0..30)
                .map(|i| {
                    x = x * rng.range(0.35, 0.90) + rng.range(-0.0002, 0.0002);
                    FundingPoint {
                        ts_ms: i * DAY_MS,
                        rate: x,
                    }
                })
                .collect();
            archives.push(BasisCarryArchive {
                carry: CarryArchive {
                    canonical_asset: asset.into(),
                    long_venue: "hl_perp".into(),
                    short_venue: "lighter".into(),
                    long_symbol: asset.into(),
                    short_symbol: asset.into(),
                    start_ms: 0,
                    end_ms: 30 * DAY_MS,
                    days: 30,
                    long_taker_bps: 5.,
                    short_taker_bps: 0.,
                    long_funding: vec![],
                    short_funding: funding,
                },
                long_candles: vec![],
                short_candles: vec![],
            });
        }
        let r = evaluate_regime(&archives, RegimeConfig::default())?;
        assert_eq!(
            r.total_pairs,
            r.structural_count
                + r.persistent_count
                + r.mean_reverting_count
                + r.spiky_count
                + r.negative_count
        );
        for row in &r.rows {
            let m = &row.metrics;
            assert!((0. ..=100.).contains(&m.positive_day_pct.unwrap()));
            assert!((0. ..=100.).contains(&m.sign_flip_rate_pct.unwrap()));
            assert!([
                m.mean_daily_funding_apr_pct,
                m.std_daily_funding_apr_pct,
                m.ar1_phi,
                m.half_life_days,
                m.breakeven_days,
                m.safety_ratio
            ]
            .into_iter()
            .flatten()
            .all(f64::is_finite));
            if m.ar1_phi.is_some_and(|p| p > 0. && p < 1.) {
                assert!(m.half_life_days.is_some_and(|h| h > 0.));
            }
        }
        archives.reverse();
        assert_eq!(
            serde_json::to_vec(&r)?,
            serde_json::to_vec(&evaluate_regime(&archives, RegimeConfig::default())?)?
        );
    }
    Ok(())
}

#[test]
fn global_paper_randomized_ledger_and_caps() -> anyhow::Result<()> {
    use hl_okx_core::global::{model::venue_settlement_quote, paper::*};
    let mut random = SplitMix64(121);
    let cfg = GlobalPaperConfig {
        max_quote_mismatch_pct: 20.,
        ..GlobalPaperConfig::default()
    };
    let routes = [
        ("BTC", "binance_spot", "hl_perp"),
        ("ETH", "binance_spot", "binance_perp"),
        ("BTC", "okx_spot", "binance_perp"),
        ("SOL", "okx_spot", "hl_perp"),
    ];
    for _ in 0..128 {
        let mut engine = GlobalPaperEngine::new(cfg.clone())?;
        for step in 0..32_i64 {
            let mut targets = Vec::new();
            let mut observations = Vec::new();
            for (asset, long, short) in routes {
                targets.push(PaperTarget {
                    canonical_asset: asset.into(),
                    long_venue: long.into(),
                    short_venue: short.into(),
                    target_notional_usd: random.range(0., 70_000.),
                });
                observations.push(PaperLegObservation {
                    canonical_asset: asset.into(),
                    long_venue: long.into(),
                    short_venue: short.into(),
                    ready: true,
                    l2_verified: true,
                    long_entry_vwap: Some(100.),
                    short_entry_vwap: Some(100.),
                    long_exit_vwap: Some(random.range(70., 103.)),
                    short_exit_vwap: Some(100.),
                    live_exec_spread_bps: Some(0.),
                    live_funding_apr_pct: Some(random.range(-4., 15.)),
                    long_fee_bps: Some(10.),
                    short_fee_bps: Some(5.),
                    warnings: vec![],
                    issues: vec![],
                });
            }
            let was_hard = engine.state().hard_circuit;
            let events = engine.step(step * 60_000, &targets, &observations)?;
            let s = engine.state();
            let equity = s.initial_capital_usd + s.realized_spread_pnl_usd + s.realized_funding_usd
                - s.total_fees_usd
                + s.unrealized_spread_pnl_usd;
            assert!((s.equity_usd - equity).abs() < 1e-6);
            assert!(!s.orders_submitted && events.iter().all(|e| !e.orders_submitted));
            if was_hard {
                assert!(s.hard_circuit && events.iter().all(|e| e.notional_delta_usd <= 0.));
            }
            let exposure = |filter: fn(&GlobalPaperPosition) -> bool| {
                s.positions
                    .values()
                    .filter(|p| filter(p))
                    .map(|p| p.notional_usd)
                    .sum::<f64>()
            };
            assert!(exposure(|_| true) <= 100_000. + 1e-9);
            assert!(
                exposure(|p| venue_settlement_quote(&p.long_venue)
                    != venue_settlement_quote(&p.short_venue))
                    <= 20_000. + 1e-9
            );
            for p in s.positions.values() {
                let total = |filter: &dyn Fn(&GlobalPaperPosition) -> bool| {
                    s.positions
                        .values()
                        .filter(|p| filter(p))
                        .map(|p| p.notional_usd)
                        .sum::<f64>()
                };
                assert!(total(&|q| q.long_venue == p.long_venue) <= 35_000. + 1e-9);
                assert!(total(&|q| q.short_venue == p.short_venue) <= 25_000. + 1e-9);
                assert!(total(&|q| q.canonical_asset == p.canonical_asset) <= 25_000. + 1e-9);
            }
        }
    }
    Ok(())
}
