use super::*;
use crate::global::report::{GlobalScanReport, VenueHealth};
use crate::{config::load_config, global::classify_asset};

pub(in crate::global) fn quote(
    id: GlobalVenueId,
    asset: &str,
    bid: f64,
    rate: f64,
    hours: f64,
    fee: Option<f64>,
) -> MarketQuote {
    let (venue, raw, currency, kind) = match id {
        GlobalVenueId::OndoPerp => (
            "ondo_perp",
            format!("{asset}-USD.P"),
            "USD",
            InstrumentKind::Perpetual,
        ),
        GlobalVenueId::OndoSpot => (
            "ondo_spot",
            format!("{asset}-USDC"),
            "USDC",
            InstrumentKind::Spot,
        ),
        GlobalVenueId::HlHip3 => (
            "hl_hip3_xyz",
            format!("xyz:{asset}"),
            "USD",
            InstrumentKind::Perpetual,
        ),
        GlobalVenueId::Aster => (
            "aster",
            format!("{asset}USDT"),
            "USDT",
            InstrumentKind::Perpetual,
        ),
        GlobalVenueId::Ostium => (
            "ostium",
            format!("{asset}/USD"),
            "USD",
            InstrumentKind::Oracle,
        ),
        _ => (
            id.as_str(),
            asset.to_owned(),
            "USDC",
            InstrumentKind::Perpetual,
        ),
    };
    MarketQuote {
        venue_id: id,
        venue: venue.into(),
        raw_symbol: raw,
        canonical_asset: asset.into(),
        quote_currency: currency.into(),
        asset_class: classify_asset(asset),
        instrument_kind: kind,
        bid,
        ask: bid + 1.,
        executable_top: !matches!(id, GlobalVenueId::Ostium | GlobalVenueId::HlHip3),
        mark_price: None,
        index_price: None,
        funding_rate_period: Some(rate),
        funding_interval_hours: Some(hours),
        maker_bps: None,
        taker_bps: fee,
        market_id: None,
        market_open: Some(true),
        has_l2_book: id != GlobalVenueId::Ostium,
        ts_ms: None,
        quote_volume_24h: None,
        open_interest: None,
    }
}

pub(in crate::global) fn score(
    cfg: &Config,
    quotes: Vec<MarketQuote>,
    options: &GlobalScanConfig,
    ts_ms: i64,
) -> GlobalScanStage1 {
    let snapshots = quotes
        .into_iter()
        .map(|q| VenueSnapshot {
            venue: q.venue.clone(),
            quotes: vec![q],
        })
        .collect::<Vec<_>>();
    score_snapshots(cfg, &snapshots, options, ts_ms)
}

#[test]
fn ranks_spreads_funding_and_spot_long_only() -> Result<()> {
    use GlobalVenueId::*;
    let cfg = load_config(None)?;
    let quotes = vec![
        quote(OndoPerp, "NVDA", 100., 0.0001, 1., Some(5.)),
        quote(HlHip3, "NVDA", 103., 0.0004, 1., Some(4.5)),
        quote(OndoSpot, "NVDA", 99., 0.01, 1., Some(6.)),
        quote(Lighter, "BTC", 100., 0.0001, 1., Some(0.)),
        quote(Aster, "BTC", 102., 0.004, 8., Some(4.)),
        quote(Paradex, "BTC", 105., 0., 1., None),
        quote(OndoPerp, "SKHYNIX", 10., 0., 1., Some(0.)),
        quote(HlHip3, "SKHYNIX", 20., 0., 1., Some(0.)),
    ];
    let options = GlobalScanConfig::default();
    let stage = score(&cfg, quotes.clone(), &options, 0);
    assert_eq!(
        stage.spread_opportunities[0].kind,
        OpportunityKind::CashAndCarry
    );
    assert!(stage
        .spread_opportunities
        .iter()
        .all(|o| o.canonical_asset != "SKHYNIX"));
    assert!(stage
        .spread_opportunities
        .iter()
        .skip_while(|o| o.net_spread_bps.is_some())
        .all(|o| o.net_spread_bps.is_none()));
    let btc = stage
        .funding_opportunities
        .iter()
        .find(|o| o.long_venue == "lighter" && o.short_venue == "aster")
        .unwrap();
    assert_eq!(btc.round_trip_fee_bps, Some(8.));
    assert_eq!(btc.funding_edge_per_hour_bps, Some(4.));
    assert!(btc.quote_currency_mismatch);
    assert_eq!(btc.short_leg.funding_rate_period, Some(0.004));
    assert_eq!(btc.short_leg.funding_interval_hours, Some(8.));
    assert!((btc.indicative_funding_apr_pct.unwrap() - 350.4).abs() < 1e-12);
    let nvda = stage
        .funding_opportunities
        .iter()
        .find(|o| o.long_venue == "ondo_perp" && o.short_venue == "hl_hip3_xyz")
        .unwrap();
    assert!((nvda.funding_edge_per_hour_bps.unwrap() - 3.).abs() < 1e-12);
    assert!(!nvda.executable_both_top);
    assert_eq!(nvda.round_trip_fee_bps, Some(19.));
    assert!(stage
        .spread_opportunities
        .iter()
        .any(|o| o.short_venue == "paradex" && o.net_spread_bps.is_none()));
    assert_eq!(stage.cash_and_carry_opportunities.len(), 2);
    assert_eq!(
        stage.cash_and_carry_opportunities[0].short_venue,
        "hl_hip3_xyz"
    );
    assert!(stage
        .spread_opportunities
        .iter()
        .all(|o| o.short_leg.instrument_kind != InstrumentKind::Spot));
    let selected = selected_candidates(&stage, 4);
    assert_eq!(selected.len(), 4);
    assert_eq!(
        selected
            .iter()
            .map(|o| (&o.long_venue, &o.short_venue, &o.canonical_asset))
            .collect::<BTreeSet<_>>()
            .len(),
        4
    );
    let filtered = GlobalScanConfig {
        assets: vec!["nvda".into()],
        asset_classes: vec![AssetClass::Equity],
        ..options
    };
    assert!(score(&cfg, quotes, &filtered, 0)
        .spread_opportunities
        .iter()
        .all(|o| o.canonical_asset == "NVDA"));
    Ok(())
}

#[test]
fn rwa_hours_and_oracle_are_indicative() -> Result<()> {
    use GlobalVenueId::*;
    let cfg = load_config(None)?;
    let options = GlobalScanConfig::default();
    let quotes = vec![
        quote(OndoPerp, "NVDA", 100., 0., 1., Some(5.)),
        quote(HlHip3, "NVDA", 101., 0., 1., Some(5.)),
        quote(Lighter, "BTC", 100., 0., 1., Some(0.)),
        quote(Aster, "BTC", 101., 0., 8., Some(4.)),
    ];
    let weekday = score(&cfg, quotes.clone(), &options, 0);
    assert!(weekday
        .spread_opportunities
        .iter()
        .all(|o| !o.market_hours_warning));
    let saturday = score(&cfg, quotes.clone(), &options, 2 * crate::timeutil::DAY_MS);
    assert!(saturday
        .spread_opportunities
        .iter()
        .all(|o| o.market_hours_warning == (o.canonical_asset == "NVDA")));
    let mut closed = quote(Ostium, "NVDA", 100., 0., 1., Some(4.));
    closed.market_open = Some(false);
    let stage = score(&cfg, [quotes, vec![closed]].concat(), &options, 0);
    assert!(stage
        .spread_opportunities
        .iter()
        .all(|o| o.market_hours_warning == (o.canonical_asset == "NVDA")));
    assert!(stage
        .spread_opportunities
        .iter()
        .any(|o| o.kind == OpportunityKind::PerpOracle));
    assert!(selected_candidates(&stage, usize::MAX)
        .iter()
        .all(|o| o.kind != OpportunityKind::PerpOracle));
    Ok(())
}

#[test]
fn verifies_vwap_depth_and_renders_escaped_tables() -> Result<()> {
    use GlobalVenueId::*;
    let cfg = load_config(None)?;
    let stage = score(
        &cfg,
        vec![
            quote(OndoPerp, "NVDA", 9., 0., 1., Some(5.)),
            quote(HlHip3, "NVDA", 20., 0., 1., Some(4.5)),
        ],
        &GlobalScanConfig::default(),
        0,
    );
    let opp = stage.spread_opportunities[0].clone();
    let make_book = |bid, ask, size| Book {
        bids: vec![Level {
            px: bid,
            sz_base: size,
        }],
        asks: vec![Level {
            px: ask,
            sz_base: size,
        }],
        ts_ms: None,
        request_sent_ms: None,
    };
    let mut long = make_book(9., 10., 2.);
    long.asks.push(Level {
        px: 20.,
        sz_base: 3.,
    });
    let short = make_book(18., 19., 4.);
    let rates = BTreeMap::from([("USD".into(), 1.)]);
    let verified = verify_books(opp.clone(), Ok(&long), Ok(&short), &rates, 40.);
    assert!(verified.l2_verified);
    assert_eq!(verified.l2_long_vwap, Some(40. / 3.));
    assert_eq!(verified.l2_short_vwap, Some(18.));
    assert_eq!(verified.l2_long_depth_usd, Some(80.));
    assert_eq!(verified.l2_short_depth_usd, Some(72.));
    let insufficient = verify_books(opp.clone(), Ok(&long), Ok(&short), &rates, 75.);
    assert!(!insufficient.l2_verified);
    assert!(insufficient
        .l2_issue
        .unwrap()
        .contains("short: insufficient depth"));
    let crossed = make_book(22., 21., 10.);
    let failed = verify_books(opp, Ok(&long), Ok(&crossed), &rates, 40.);
    assert!(!failed.l2_verified);
    assert!(failed.l2_issue.unwrap().contains("crossed"));
    let report = GlobalScanReport {
        orders_submitted: false,
        ts_ms: 0,
        notional_usd: 40.,
        report_dir: None,
        venue_health: vec![VenueHealth {
            venue: "bad|venue".into(),
            ok: false,
            quote_count: 0,
            canonical_assets: BTreeSet::new(),
            error: Some("bad\n|reply".into()),
        }],
        stage1: stage,
        l2_verified_opportunities: vec![verified],
    };
    let md = report.markdown();
    for heading in [
        "Venue Health",
        "L2-Verified Opportunities",
        "Top Cash & Carry (Spot-Perp)",
        "Top Funding Differentials",
        "Top Raw Spreads",
    ] {
        assert!(md.contains(&format!("## {heading}")));
    }
    assert!(md.contains("bad&#124;venue | false | 0 | bad &#124;reply"));
    Ok(())
}
