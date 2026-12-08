use super::{adapters::*, *};
use crate::{config::load_config, types::Level};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[test]
fn canonical_assets_and_classes() -> Result<()> {
    for (raw, venue, expected) in [
        ("NVDA-USD.P", "ondo_perp", "NVDA"),
        ("NVDA-USDC", "ondo_spot", "NVDA"),
        ("NVDAon-USDC", "ondo_spot", "NVDA"),
        ("xyz:NVDA", "hl_hip3_xyz", "NVDA"),
        ("ETH", "lighter", "ETH"),
        ("NVDA-USD-PERP", "paradex", "NVDA"),
        ("NVDAUSD", "aster", "NVDA"),
        ("BTCUSDT", "aster", "BTC"),
        ("BTC-USDT-SWAP", "okx", "BTC"),
        ("EUR/USD", "ostium", "EURUSD"),
    ] {
        assert_eq!(canonical_asset(raw, venue).as_deref(), Some(expected));
    }
    for (asset, class) in [
        ("SPY", AssetClass::Etf),
        ("NVDA", AssetClass::Equity),
        ("XAU", AssetClass::Commodity),
        ("EURUSD", AssetClass::Fx),
        ("ETH", AssetClass::Crypto),
    ] {
        assert_eq!(classify_asset(asset), class);
        assert_eq!(is_rwa_class(class), asset != "ETH");
    }
    let mut cfg = load_config(None)?;
    cfg.blacklist.exact_tokens.push("NVDA".into());
    assert!(canonical_asset_from_cfg("NVDAon-USDC", "ondo_spot", &cfg).is_none());
    cfg.blacklist.exact_tokens.push("XYZ:ETH".into());
    assert!(canonical_asset_from_cfg("xyz:ETH", "hl_hip3_xyz", &cfg).is_none());
    Ok(())
}

#[test]
fn ondo_metadata_fees_status_and_funding() -> Result<()> {
    let cfg = load_config(None)?;
    for (perp, section, raw, quote, base, banned) in [
        (true, "perps", "NVDA-USD.P", "USD", "NVDA", "SKHYNIX-USD.P"),
        (false, "spot", "SPYon-USDC", "USDC", "SPYon", "SKHX-USDC"),
    ] {
        let meta = |market, base, disabled| json!({"market":market,"pair":{"base":base,"quote":quote},"makerFee":"0.0002","takerFee":"0.0006","disabled":disabled,"tags":[if perp {"Stock"} else {"ETF"}],"tradingState":"TRADING","fundingIntervalDivisions":8});
        let ticker = |market, base, bid| json!({"market":market,"baseCurrency":base,"quoteCurrency":quote,"bid":bid,"ask":"131.05","fundingRate":"0.0000125","indexPrice":"131.04","disabled":false});
        let metadata = json!({"success":true,"result":{section:{"tradingPairs":[meta(raw,base,false),meta(banned,"SKHX",false),meta("TSLA-USD.P","TSLA",true),meta("AMD-USD.P","AMD",false)]}}});
        let payload = json!({"success":true,"result":[ticker(raw,base,"131.04"),ticker(banned,"SKHX","130"),ticker("TSLA-USD.P","TSLA","130"),ticker("AMD-USD.P","AMD","131.06"),null]});
        let result = parse_ondo(&cfg, perp, &metadata, &payload);
        assert_eq!(result.quotes.len(), 1);
        let q = &result.quotes[0];
        assert_eq!(q.canonical_asset, if perp { "NVDA" } else { "SPY" });
        assert_eq!(q.taker_bps, Some(0.0006 * 10_000.0));
        assert_eq!(q.maker_bps, Some(2.0));
        assert_eq!(q.funding_interval_hours, perp.then_some(1.0));
        assert_eq!(q.funding_rate_period, perp.then_some(0.0000125));
        let depth = json!({"success":true,"result":{"market":raw,"time":"2026-12-08T19:07:33Z","asks":[["131.05","11.43"]],"bids":[["131.03","16"]]}});
        let book = parse_venue_l2_book(q.venue_id, raw, &depth)?;
        assert_eq!(book.bid(), Some(131.03));
        assert!(book.ts_ms.is_some());
    }
    Ok(())
}

#[test]
fn hip3_uses_aligned_contexts_and_exact_hourly_funding() -> Result<()> {
    let cfg = load_config(None)?;
    let response = json!([{"universe":[{"name":"xyz:NVDA"},{"name":"xyz:SKHYNIX"},{"name":"xyz:ETH"},{"name":"xyz:SOL"}]},[
        {"funding":"0.00000625","markPx":"130.0","oraclePx":"131.0","impactPxs":["129.0","131.0"]},
        {"midPx":"100"}, {"impactPxs":["2","1"]}, {"midPx":"42"}
    ]]);
    let snapshot = parse_hl_hip3(&cfg, "xyz", &response);
    assert_eq!(snapshot.venue, "hl_hip3_xyz");
    assert_eq!(snapshot.quotes.len(), 2);
    assert_eq!(snapshot.quotes[0].funding_rate_period, Some(0.00000625));
    assert_eq!(snapshot.quotes[0].funding_interval_hours, Some(1.0));
    assert_eq!(snapshot.quotes[1].bid, 42.0);
    assert!(!snapshot.quotes[1].executable_top);
    assert!(parse_hl_hip3(&cfg, "xyz", &json!([{"universe":[{}]},[]]))
        .quotes
        .is_empty());
    let book = parse_venue_l2_book(
        GlobalVenueId::HlHip3,
        "xyz:NVDA",
        &json!({"coin":"xyz:NVDA","time":1796756749946i64,"levels":[[{"px":"130","sz":"2"}],[{"px":"131","sz":"3"}]]}),
    )?;
    assert_eq!(book.ts_ms, Some(1796756749946));
    Ok(())
}

#[test]
fn lighter_aggregates_resting_orders_and_uses_own_funding() -> Result<()> {
    let cfg = load_config(None)?;
    let depth = json!({"code":200,"bids":[{"price":"99","remaining_base_amount":"1"},{"price":"100","remaining_base_amount":"2"},{"price":"100","remaining_base_amount":"3"}],"asks":[{"price":"102","remaining_base_amount":"4"},{"price":"101","remaining_base_amount":"5"}]});
    let book = parse_venue_l2_book(GlobalVenueId::Lighter, "ETH", &depth)?;
    assert_eq!(book.bid(), Some(100.0));
    assert_eq!(book.bids[0].sz_base, 5.0);
    assert_eq!(book.bids[1].px, 99.0);
    assert_eq!(book.ask(), Some(101.0));
    let market = |symbol, id| json!({"market_id":id,"symbol":symbol,"status":"active","market_type":"perp","taker_fee":"0.0000","maker_fee":"0.0000","last_trade_price":100});
    let details =
        json!({"code":200,"order_book_details":[market("ETH",0),market("SKHX",1),market("BTC",2)]});
    let funding = json!({"code":200,"funding_rates":[{"market_id":0,"exchange":"lighter","symbol":"ETH","rate":0.0001},
        {"market_id":0,"exchange":"other","symbol":"ETH","rate":0.123}]});
    let out = parse_lighter(
        &cfg,
        &details,
        &funding,
        &BTreeMap::from([(0, book.clone()), (1, book)]),
    );
    assert_eq!(out.quotes.len(), 2);
    assert_eq!(out.quotes[0].market_id, Some(0));
    assert_eq!(out.quotes[0].taker_bps, Some(0.0));
    assert_eq!(out.quotes[0].funding_rate_period, Some(0.0001));
    assert_eq!(out.quotes[0].funding_interval_hours, Some(1.0));
    Ok(())
}

#[test]
fn paradex_aster_and_ostium_filter_bad_quotes() -> Result<()> {
    let cfg = load_config(None)?;
    let para = |symbol, bid: Value| json!({"symbol":symbol,"bid":bid,"ask":"101","funding_rate":"0.0002","underlying_price":"100"});
    let out = parse_paradex(
        &cfg,
        &json!({"results":[para("NVDA-USD-PERP",json!("100")),para("SKHX-USD-PERP",json!(100)),para("BTC-USD-PERP",json!("NaN")),para("ETH-USD-PERP",json!(0)),para("SOL-USD-PERP",json!(-1))]}),
    );
    assert_eq!(out.quotes.len(), 1);
    assert_eq!(out.quotes[0].funding_rate_period, Some(0.0002));
    assert_eq!(out.quotes[0].funding_interval_hours, Some(8.0));
    assert_eq!(out.quotes[0].taker_bps, Some(0.0));
    let ticker = |symbol, ask| json!({"symbol":symbol,"bidPrice":"100","askPrice":ask,"time":1796756752750i64});
    let out = parse_aster(
        &cfg,
        &json!([{"symbol":"BTCUSDT","markPrice":"100.5","indexPrice":"100","lastFundingRate":"-0.0001"}]),
        &json!([
            ticker("BTCUSDT", "101"),
            ticker("SKHYUSDT", "101"),
            ticker("ETHUSDT", "99"),
            ticker("SOLUSDT", "inf")
        ]),
    );
    assert_eq!(out.quotes.len(), 1);
    assert_eq!(out.quotes[0].funding_rate_period, Some(-0.0001));
    assert_eq!(out.quotes[0].funding_interval_hours, None);
    assert_eq!(out.quotes[0].mark_price, Some(100.5));
    let ostium = |base, open, closed| json!({"from":base,"to":"USD","bid":1.086,"mid":1.0863,"ask":1.0864,"isMarketOpen":open,"isDayTradingClosed":closed,"timestampSeconds":1796756752});
    let out = parse_ostium(
        &cfg,
        &json!([
            ostium("EUR", true, false),
            ostium("GBP", true, true),
            ostium("AUD", false, false),
            ostium("SKHY", true, false),
            {}
        ]),
    );
    assert_eq!(out.quotes.len(), 3);
    assert_eq!(out.quotes[0].canonical_asset, "EURUSD");
    assert_eq!(out.quotes[0].market_open, Some(true));
    assert_eq!(out.quotes[1].market_open, Some(false));
    assert_eq!(out.quotes[2].market_open, Some(false));
    assert!(!out.quotes[0].has_l2_book);
    assert_eq!(out.quotes[0].ts_ms, Some(1796756752000));
    for (id, raw, payload) in [
        (
            GlobalVenueId::Paradex,
            "NVDA-USD-PERP",
            json!({"market":"NVDA-USD-PERP","last_updated_at":123,"bids":[["100","1"]],"asks":[["101","2"]]}),
        ),
        (
            GlobalVenueId::Aster,
            "BTCUSDT",
            json!({"T":123,"bids":[["100","1"]],"asks":[["101","2"]]}),
        ),
    ] {
        assert_eq!(parse_venue_l2_book(id, raw, &payload)?.ts_ms, Some(123));
        assert!(parse_venue_l2_book(id, raw, &Value::Null).is_err());
    }
    assert!(parse_venue_l2_book(
        GlobalVenueId::Aster,
        "BTCUSDT",
        &json!({"bids":[["102","1"]],"asks":[["101","2"]]})
    )
    .is_err());
    Ok(())
}

#[test]
fn vwap_requires_full_notional_and_valid_levels() {
    let levels = [
        Level {
            px: 10.,
            sz_base: 2.,
        },
        Level {
            px: 20.,
            sz_base: 3.,
        },
    ];
    let fill = vwap_fill_price(&levels, 40.0).unwrap();
    assert_eq!(fill.base_quantity, 3.0);
    assert_eq!(fill.average_price, 40.0 / 3.0);
    assert_eq!(vwap_fill_price(&levels, 80.0).unwrap().average_price, 16.0);
    for notional in [0., -1., 80.01, f64::NAN, f64::INFINITY] {
        assert!(vwap_fill_price(&levels, notional).is_none());
    }
    assert!(vwap_fill_price(&[], 1.0).is_none());
    assert!(vwap_fill_price(
        &[Level {
            px: 0.,
            sz_base: 2.
        }],
        1.0
    )
    .is_none());
}

#[test]
fn live_ticker_collisions_do_not_share_a_canonical_asset() {
    for (left, left_venue, right, right_venue) in [
        ("BBUSDT", "aster", "xyz:BB", "hl_hip3_xyz"),
        ("BBUSDT", "aster", "BB-USD.P", "ondo_perp"),
        ("QNTUSDT", "aster", "xyz:QNT", "hl_hip3_xyz"),
        ("SPXUSDT", "aster", "SPX/USD", "ostium"),
        ("SPX", "lighter", "SPX/USD", "ostium"),
        ("PRLUSDT", "aster", "PRL", "lighter"),
    ] {
        let left = canonical_asset(left, left_venue);
        let right = canonical_asset(right, right_venue);
        assert!(left.is_some() && right.is_some());
        assert_ne!(left, right);
    }
}

#[test]
fn live_mark_fallback_and_published_funding_minutes() -> Result<()> {
    let cfg = load_config(None)?;
    let details = json!({"code":200,"order_book_details":[{"symbol":"EURUSD","market_id":96,
        "market_type":"perp","status":"active","mark_price":"1.08706","index_price":"1.08651",
        "last_trade_price":1.08696,"taker_fee":"0.0000"}]});
    let out = parse_lighter(&cfg, &details, &Value::Null, &BTreeMap::new());
    let q = &out.quotes[0];
    assert_eq!((q.bid, q.ask), (1.08706, 1.08706));
    assert!(!q.executable_top);
    assert!(q.has_l2_book);
    let payload = json!({"results":[{"symbol":"AAPL-USD-PERP","bid":"174.3","ask":"1045.83",
        "funding_rate":"0.000049968759","funding_interval_minutes":480}]});
    let result = parse_paradex(&cfg, &payload);
    assert_eq!(result.quotes[0].funding_interval_hours, Some(8.));
    let mut payload = payload;
    payload["results"][0]["funding_interval_minutes"] = json!(240);
    assert_eq!(
        parse_paradex(&cfg, &payload).quotes[0].funding_interval_hours,
        Some(4.)
    );
    Ok(())
}

#[test]
fn live_aster_publishes_per_symbol_cadence() -> Result<()> {
    let cfg = load_config(None)?;
    let premium = json!([{"symbol":"TSLAUSDT","lastFundingRate":"0.0001"},
        {"symbol":"SLXUSDT","lastFundingRate":"0.0002"},{"symbol":"ARGUSUSDT","lastFundingRate":"-0.0003"}]);
    let ticker = json!([{"symbol":"TSLAUSDT","bidPrice":"100","askPrice":"101"},
        {"symbol":"SLXUSDT","bidPrice":"100","askPrice":"101"},{"symbol":"ARGUSUSDT","bidPrice":"100","askPrice":"101"}]);
    let funding = json!([{"symbol":"SLXUSDT","fundingIntervalHours":4},
        {"symbol":"TSLAUSDT","fundingIntervalHours":8},{"symbol":"ARGUSUSDT","fundingIntervalHours":1}]);
    let out = parse_aster_with_funding_info(&cfg, &premium, &ticker, &funding);
    for (quote, (rate, hours)) in out
        .quotes
        .iter()
        .zip([(0.0001, 8.), (0.0002, 4.), (-0.0003, 1.)])
    {
        assert_eq!(quote.funding_rate_period, Some(rate));
        assert_eq!(quote.funding_interval_hours, Some(hours));
    }
    assert_eq!(out.quotes.len(), 3);
    assert!(parse_aster(&cfg, &premium, &ticker)
        .quotes
        .iter()
        .all(|q| q.funding_interval_hours.is_none()));
    Ok(())
}
