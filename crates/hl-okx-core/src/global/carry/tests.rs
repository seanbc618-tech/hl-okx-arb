use super::{history::*, *};
use serde_json::{json, Value};

fn request() -> CarryRequest {
    CarryRequest {
        asset: "NVDA".into(),
        long_venue: "ondo_perp".into(),
        short_venue: "aster".into(),
        hip3_dex: "xyz".into(),
        long_symbol: None,
        short_symbol: None,
        days: 2,
    }
}

#[test]
fn kucoin_and_mexc_funding_page_with_native_signed_millisecond_events() -> Result<()> {
    let mut kucoin_calls = 0;
    let kucoin = fetch_additional("kucoin_perp", "XBTUSDTM", None, 0..30 * DAY_MS, |url| {
        let ts = kucoin_calls * 3 * DAY_MS;
        assert!(url.contains(&format!("from={ts}&to={}", ts + 3 * DAY_MS - 1)));
        kucoin_calls += 1;
        Ok(json!({"code":"200000","data":[{"timepoint":ts,"fundingRate":-0.00001}]}))
    })?;
    assert_eq!(
        (kucoin_calls, kucoin.len(), kucoin[0].rate),
        (10, 10, -0.00001)
    );
    let mut calls = 0;
    let mut response = |url: &str| {
        calls += 1;
        assert!(url.contains(&format!("page_num={calls}&")));
        Ok(json!({"success":true,"code":0,"data":{"resultList":[
            {"settleTime":if calls==1 {DAY_MS} else {0},"fundingRate":"0.0002"}]}}))
    };
    let mexc = fetch_additional("mexc_perp", "BTC_USDT", None, 0..30 * DAY_MS, &mut response)?;
    assert_eq!(calls, 2);
    assert_eq!(
        mexc.iter().map(|p| (p.ts_ms, p.rate)).collect::<Vec<_>>(),
        [(DAY_MS, 0.0002), (0, 0.0002)]
    );
    let repeated = json!({"success":true,"code":0,"data":{"resultList":[{"settleTime":DAY_MS,"fundingRate":0.1}]}});
    assert!(
        fetch_additional("mexc_perp", "BTC_USDT", None, 0..30 * DAY_MS, |_| Ok(
            repeated.clone()
        ))
        .is_err()
    );
    Ok(())
}

#[test]
fn binance_funding_preserves_timestamp_and_signed_decimal() -> Result<()> {
    let points = parse_page(
        "binance_perp",
        &json!([{"symbol":"BTCUSDT","fundingTime":1796716800000_i64,"fundingRate":"-0.00002549"}]),
    )?;
    assert_eq!(points[0].ts_ms, 1796716800000);
    assert_eq!(points[0].rate, -0.00002549);
    Ok(())
}

#[test]
fn carry_accounts_for_signed_settlements_once_in_utc_order() -> Result<()> {
    use crate::timeutil::HOUR_MS;
    let cfg = crate::config::load_config(None)?;
    let mut archive = request().prepare(&cfg, 2 * DAY_MS)?;
    let first = FundingPoint {
        ts_ms: HOUR_MS,
        rate: 0.004,
    };
    archive.long_funding = vec![FundingPoint {
        ts_ms: HOUR_MS,
        rate: 0.001,
    }];
    archive.short_funding = vec![
        FundingPoint {
            ts_ms: DAY_MS,
            rate: -0.001,
        },
        first,
        first,
        FundingPoint {
            ts_ms: 2 * DAY_MS,
            rate: 1.0,
        },
    ];
    let report = evaluate_carry(&archive, &CarryEvalConfig::default())?;
    assert_eq!(report.long_funding_usd, -10.0);
    assert_eq!(report.short_funding_usd, 30.0);
    assert_eq!(report.net_carry_usd, 2.0);
    assert_eq!(report.first_breakeven_hours, Some(1.0));
    assert_eq!(report.max_carry_drawdown_bps, 10.0);
    assert_eq!((report.positive_days, report.total_days), (1, 2));
    assert_eq!(report.daily_breakdown[0].short_settlements, 1);
    assert_eq!(report.daily_breakdown[1].utc_date, "1970-01-02");
    assert!((report.net_apr_pct - 3.65).abs() < 1e-12);
    assert!((report.gross_apr_pct - 36.5).abs() < 1e-12);

    archive.long_venue = "ondo_spot".into();
    assert!(evaluate_carry(&archive, &CarryEvalConfig::default()).is_err());
    archive.long_funding.clear();
    let report = evaluate_carry(&archive, &CarryEvalConfig::default())?;
    assert_eq!(report.long_funding_usd, 0.0);
    assert_eq!(report.net_carry_usd, 12.0);
    archive.short_funding.push(FundingPoint {
        rate: f64::NAN,
        ..first
    });
    assert!(evaluate_carry(&archive, &CarryEvalConfig::default()).is_err());
    Ok(())
}

#[test]
fn historical_payloads_preserve_timestamp_and_rate() -> Result<()> {
    let hl = json!([{"time":1000,"fundingRate":"-0.001"}]);
    for (venue, doc) in [
        (
            "ondo_perp",
            json!({"success":true,"result":[{"time":"1970-01-01T00:00:01Z","fundingRate":"-0.001"}],"pageInfo":{"nextCursor":"next"}}),
        ),
        ("hl_hip3", hl.clone()),
        ("hl_perp", hl),
        (
            "aster",
            json!([{"fundingTime":1000,"fundingRate":"-0.001"}]),
        ),
        (
            "bitget_perp",
            json!({"code":"00000","data":[{"fundingTime":"1000","fundingRate":"-0.001"}]}),
        ),
        ("gate_perp", json!([{"t":1,"r":"-0.001"}])),
    ] {
        let points = parse_page(venue, &doc)?;
        assert_eq!(points.len(), 1, "{venue}");
        assert_eq!(points[0].ts_ms, 1000, "{venue}");
        assert_eq!(points[0].rate, -0.001, "{venue}");
    }
    assert!(parse_page("aster", &json!([{"fundingTime":1000,"fundingRate":"NaN"}])).is_err());
    Ok(())
}

#[test]
fn new_venue_rates_use_settlement_units_and_direction() -> Result<()> {
    let lighter = json!({"code":200,"fundings":[
        {"timestamp":1,"rate":"-0.0037","direction":"long"},
        {"timestamp":2,"rate":"0.0037","direction":"short"},
        {"timestamp":3,"rate":0}
    ]});
    let points = parse_page("lighter", &lighter)?;
    assert_eq!(
        points.iter().map(|p| p.ts_ms).collect::<Vec<_>>(),
        [1000, 2000, 3000]
    );
    assert_eq!(
        points.iter().map(|p| p.rate).collect::<Vec<_>>(),
        [0.0037 / 100., -0.0037 / 100., 0.]
    );
    assert!(parse_page(
        "lighter",
        &json!({"code":200,"fundings":[{"timestamp":1,"rate":"1","direction":"unknown"}]})
    )
    .is_err());
    assert_eq!(venue_fee("lighter")?, 0.);
    let markets = lighter_markets(&json!({"code":200,"order_book_details":[
        {"symbol":"Nvda","market_id":110,"market_type":"perp","status":"active"},
        {"symbol":"BTC","market_id":9,"market_type":"spot","status":"active"}
    ]}))?;
    assert_eq!(markets, BTreeMap::from([("NVDA".into(), 110)]));
    for (venue, doc, expected) in [
        (
            "bybit_perp",
            json!({"retCode":0,"result":{"list":[{"fundingRateTimestamp":"1000","fundingRate":"0.0000247"}]}}),
            0.0000247,
        ),
        (
            "okx_perp",
            json!({"code":"0","data":[{"fundingTime":"1000","realizedRate":"-0.0000067","fundingRate":"0.1"}]}),
            -0.0000067,
        ),
        (
            "okx_perp",
            json!({"code":"0","data":[{"fundingTime":"1000","realizedRate":"","fundingRate":"0.1"}]}),
            0.1,
        ),
        (
            "deribit_perp",
            json!({"result":[{"timestamp":1000,"interest_1h":-2.06978e-6,"interest_8h":-2.32228e-6}]}),
            -2.06978e-6,
        ),
    ] {
        let points = parse_page(venue, &doc)?;
        assert_eq!((points[0].ts_ms, points[0].rate), (1000, expected));
    }
    Ok(())
}

#[test]
fn new_venue_pagination_covers_long_windows_and_rejects_repeated_cursors() -> Result<()> {
    let hour = crate::timeutil::HOUR_MS;
    for (venue, hours, id, pages) in [
        ("lighter", 499, Some(110), 2),
        ("deribit_perp", 168, None, 5),
    ] {
        let mut calls = 0;
        let result = fetch_additional(venue, "NVDA", id, 0..720 * hour, |url| {
            let start = calls * hours * hour;
            calls += 1;
            if venue == "lighter" {
                assert!(url.contains(&format!("start_timestamp={}&", start / 1000)));
                Ok(
                    json!({"code":200,"fundings":[{"timestamp":start/1000,"rate":"0","direction":null}]}),
                )
            } else {
                assert!(url.contains(&format!("start_timestamp={start}&")));
                Ok(json!({"result":[{"timestamp":start,"interest_1h":0}]}))
            }
        })?;
        assert_eq!(calls, pages);
        assert_eq!(result.len() as i64, pages);
    }
    for venue in ["bybit_perp", "okx_perp"] {
        let mut calls = 0;
        let response = |timestamp| {
            if venue == "bybit_perp" {
                json!({"retCode":0,"result":{"list":[{"fundingRateTimestamp":timestamp,"fundingRate":"0.1"}]}})
            } else {
                json!({"code":"0","data":[{"fundingTime":timestamp,"fundingRate":"0.1"}]})
            }
        };
        let points = fetch_additional(venue, "BTC", None, 0..100, |url| {
            calls += 1;
            if calls == 2 {
                assert!(url.contains(if venue == "bybit_perp" {
                    "endTime=49"
                } else {
                    "after=50"
                }));
            }
            Ok(response(if calls == 1 { 50 } else { 0 }))
        })?;
        assert_eq!(points.iter().map(|p| p.ts_ms).collect::<Vec<_>>(), [50, 0]);
        assert!(fetch_additional(venue, "BTC", None, 0..100, |_| Ok(response(50))).is_err());
    }
    Ok(())
}

#[test]
fn all_funding_paginators_cover_ninety_days() -> Result<()> {
    let hour = crate::timeutil::HOUR_MS;
    let end = 2160 * hour;
    let rate = "-0.000051";
    for &venue in SUPPORTED_CARRY_VENUES {
        let mut next = 0;
        let mut request = |url: &str, body: Option<Value>| -> Result<Value> {
            let url = reqwest::Url::parse(url)?;
            let query: BTreeMap<_, _> = url.query_pairs().collect();
            let param = |key: &str| -> Result<i64> {
                Ok(query
                    .get(key)
                    .with_context(|| format!("missing {key}"))?
                    .parse()?)
            };
            let times: Vec<i64> = match venue {
                "gate_perp" | "lighter" | "deribit_perp" | "kucoin_perp" | "bingx_perp"
                | "extended_perp" | "cryptocom_perp" | "woo_perp" => {
                    let (start, last) = match venue {
                        "gate_perp" => (1000 * param("from")?, 1000 * param("to")?),
                        "lighter" => (
                            1000 * param("start_timestamp")?,
                            1000 * param("end_timestamp")?,
                        ),
                        "kucoin_perp" => (param("from")?, param("to")?),
                        "woo_perp" => (param("start_t")?, param("end_t")?),
                        "cryptocom_perp" => (param("start_ts")?, param("end_ts")?),
                        "bingx_perp" | "extended_perp" => (param("startTime")?, param("endTime")?),
                        _ => (param("start_timestamp")?, param("end_timestamp")?),
                    };
                    (start / hour..=last / hour)
                        .rev()
                        .map(|i| i * hour)
                        .collect()
                }
                "kraken_perp" => (-1..=2160).map(|i| i * hour).collect(),
                "hl_perp" | "hl_hip3" | "aster" | "binance_perp" => {
                    let start = if let Some(body) = body {
                        integer(&body["startTime"])?
                    } else {
                        param("startTime")?
                    };
                    let first = ((start + hour - 1) / hour) * hour;
                    let limit = if venue.starts_with("hl_") { 500 } else { 1000 };
                    (first..end).step_by(hour as usize).take(limit).collect()
                }
                _ => {
                    let limit = match venue {
                        "bybit_perp" => 200,
                        "backpack_perp" => 1000,
                        "htx_perp" => 50,
                        _ => 100,
                    };
                    let upper = end - next * hour;
                    match venue {
                        "bybit_perp" => assert_eq!(param("endTime")?, upper - 1),
                        "dydx_perp" => {
                            let cutoff = DateTime::parse_from_rfc3339(
                                query.get("effectiveBeforeOrAt").context("missing cutoff")?,
                            )?;
                            assert_eq!(
                                cutoff.timestamp_millis(),
                                upper - 1 + if next == 0 { 0 } else { 430 }
                            );
                        }
                        "backpack_perp" => assert_eq!(param("offset")?, next),
                        "okx_perp" if next > 0 => assert_eq!(param("after")?, upper),
                        "bitget_perp" => assert_eq!(param("pageNo")?, next / limit + 1),
                        "htx_perp" => assert_eq!(param("page_index")?, next / limit + 1),
                        "mexc_perp" => assert_eq!(param("page_num")?, next / limit + 1),
                        "ondo_perp" if next > 0 => assert_eq!(param("cursor")?, next),
                        _ => {}
                    }
                    next += if venue == "dydx_perp" {
                        limit.min(upper / hour)
                    } else {
                        limit
                    };
                    (0..upper / hour)
                        .rev()
                        .map(|i| i * hour)
                        .take(limit as usize)
                        .collect()
                }
            };
            let rows: Vec<_> = times.into_iter().map(|t| match venue {
                "ondo_perp" => json!({"time":date(t).expect("fixture time").to_rfc3339(),"fundingRate":rate}),
                "gate_perp" => json!({"t":t/1000,"r":rate}),
                "lighter" => json!({"timestamp":t/1000,"rate":"0.0051","direction":"short"}),
                "deribit_perp" => json!({"timestamp":t,"interest_1h":rate,"interest_8h":0.5}),
                "kucoin_perp" => json!({"timepoint":t,"fundingRate":rate}),
                "extended_perp" => json!({"T":t+673,"f":rate}),
                "dydx_perp" => json!({"effectiveAt":date(t+430).expect("fixture time").to_rfc3339(),"rate":rate}),
                "backpack_perp" => json!({"intervalEndTimestamp":date(t).expect("fixture time").format("%Y-%m-%dT%H:%M:%S").to_string(),"fundingRate":rate}),
                "kraken_perp" => json!({"timestamp":date(t).expect("fixture time").to_rfc3339(),"fundingRate":17.0,"relativeFundingRate":rate}),
                "woo_perp" => json!({"funding_rate_timestamp":t,"funding_rate":rate}),
                "cryptocom_perp" => json!({"t":t,"v":rate}),
                "htx_perp" => json!({"funding_time":t.to_string(),"funding_rate":rate,"realized_rate":null}),
                "mexc_perp" => json!({"settleTime":t,"fundingRate":rate}),
                "bybit_perp" => json!({"fundingRateTimestamp":t,"fundingRate":rate}),
                "hl_perp" | "hl_hip3" => json!({"time":t,"fundingRate":rate}),
                _ => json!({"fundingTime":t,"fundingRate":rate}),
            }).collect();
            Ok(match venue {
                "ondo_perp" => {
                    json!({"success":true,"result":rows,"pageInfo":{"nextCursor":(next < 2160).then(|| next.to_string())}})
                }
                "bitget_perp" => json!({"code":"00000","data":rows}),
                "okx_perp" => json!({"code":"0","data":rows}),
                "bingx_perp" => json!({"code":0,"data":rows}),
                "extended_perp" => json!({"status":"OK","data":rows}),
                "dydx_perp" => json!({"historicalFunding":rows}),
                "kraken_perp" => json!({"result":"success","rates":rows}),
                "lighter" => json!({"code":200,"fundings":rows}),
                "deribit_perp" => json!({"result":rows}),
                "kucoin_perp" => json!({"code":"200000","data":rows}),
                "woo_perp" => json!({"success":true,"rows":rows}),
                "cryptocom_perp" => json!({"code":0,"result":{"data":rows}}),
                "htx_perp" => json!({"status":"ok","data":{"data":rows}}),
                "mexc_perp" => json!({"success":true,"code":0,"data":{"resultList":rows}}),
                "bybit_perp" => json!({"retCode":0,"result":{"list":rows}}),
                _ => json!(rows),
            })
        };
        let mut events = match venue {
            "lighter" | "deribit_perp" | "kucoin_perp" | "mexc_perp" | "bybit_perp"
            | "woo_perp" | "htx_perp" | "cryptocom_perp" | "okx_perp" | "bingx_perp"
            | "extended_perp" | "kraken_perp" | "dydx_perp" | "backpack_perp" => {
                fetch_additional(venue, "BTC", Some(1), 0..end, |url| request(url, None))?
            }
            _ => fetch_legacy_pages(venue, "BTC", 0, end, |url, body| {
                assert!(!is_spot_venue(venue), "spot must never request funding");
                request(url, body)
            })?,
        };
        if is_spot_venue(venue) {
            assert!(events.is_empty());
            continue;
        }
        events.sort_by_key(|point| point.ts_ms);
        assert_eq!(events.len(), 2160, "{venue}");
        for (i, point) in events.iter().enumerate() {
            assert_eq!(
                point.ts_ms,
                i as i64 * hour
                    + match venue {
                        "extended_perp" => 673,
                        "dydx_perp" => 430,
                        _ => 0,
                    },
                "{venue}"
            );
            assert!((point.rate - (-0.000051)).abs() < 1e-15, "{venue}");
        }
    }
    Ok(())
}

#[test]
fn invalid_requests_fail_validation() -> Result<()> {
    let cfg = crate::config::load_config(None)?;
    for request in [
        CarryRequest {
            short_venue: "ondo_perp".into(),
            ..request()
        },
        CarryRequest {
            short_venue: "ondo_spot".into(),
            ..request()
        },
        CarryRequest {
            asset: "SKHYNIX".into(),
            ..request()
        },
        CarryRequest {
            days: 0,
            ..request()
        },
        CarryRequest {
            days: 91,
            ..request()
        },
    ] {
        assert!(request.prepare(&cfg, 2 * DAY_MS).is_err());
    }
    for (venue, symbol) in [("poloniex_spot", "BTC_USDT"), ("xt_spot", "btc_usdt")] {
        let cash_and_carry = CarryRequest {
            long_venue: venue.into(),
            short_venue: "hl_perp".into(),
            asset: "BTC".into(),
            ..request()
        };
        assert_eq!(
            cash_and_carry.prepare(&cfg, 2 * DAY_MS)?.long_symbol,
            symbol
        );
        let reversed = CarryRequest {
            short_venue: venue.into(),
            long_venue: "hl_perp".into(),
            ..cash_and_carry
        };
        assert!(reversed.prepare(&cfg, 2 * DAY_MS).is_err());
    }
    for notional_usd in [0.0, -1.0, f64::INFINITY] {
        assert!(CarryEvalConfig {
            notional_usd,
            ..CarryEvalConfig::default()
        }
        .validate()
        .is_err());
    }
    Ok(())
}
