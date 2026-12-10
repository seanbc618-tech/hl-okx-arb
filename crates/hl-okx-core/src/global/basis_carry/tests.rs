use super::{candles::*, *};
use crate::global::carry::FundingPoint;
use serde_json::{json, Value};

fn archive(long: &[f64], short: &[f64]) -> BasisCarryArchive {
    let candles = |closes: &[f64]| {
        closes
            .iter()
            .enumerate()
            .map(|(i, &close)| CandlePoint {
                ts_ms: (i as i64 + 1) * HOUR_MS,
                close,
            })
            .collect()
    };
    BasisCarryArchive {
        carry: CarryArchive {
            canonical_asset: "BTC".into(),
            long_venue: "hl_perp".into(),
            short_venue: "aster".into(),
            long_symbol: "BTC".into(),
            short_symbol: "BTCUSDT".into(),
            start_ms: 0,
            end_ms: DAY_MS,
            days: 1,
            long_taker_bps: 5.,
            short_taker_bps: 5.,
            long_funding: vec![],
            short_funding: vec![],
        },
        long_candles: candles(long),
        short_candles: candles(short),
    }
}

#[test]
fn basis_and_funding_reconcile_at_completed_closes() -> Result<()> {
    let opts = CarryEvalConfig {
        notional_usd: 10_100.,
        extra_slip_bps: 0.,
    };
    let mut a = archive(&[100., 150., 150.], &[102., 160., 150.]);
    a.carry.short_funding = vec![
        FundingPoint { ts_ms: 0, rate: 1. },
        FundingPoint {
            ts_ms: HOUR_MS,
            rate: 0.001,
        },
        FundingPoint {
            ts_ms: 2 * HOUR_MS,
            rate: -0.001,
        },
        FundingPoint {
            ts_ms: 3 * HOUR_MS,
            rate: 0.002,
        },
        FundingPoint {
            ts_ms: 3 * HOUR_MS + 1,
            rate: 1.,
        },
    ];
    let r = evaluate_basis_carry(&a, &opts)?;
    assert_eq!(r.unit_qty, 100.);
    assert_eq!(r.short_settlements, 3);
    assert_eq!(r.basis_pnl_usd, 200.);
    assert!((r.combined_max_dd_usd - 810.1).abs() < 1e-10);
    assert!((r.funding_max_dd_bps - 10.).abs() < 1e-10);
    assert_eq!(
        r.combined_net_usd,
        r.funding_gross_usd + r.basis_pnl_usd - r.round_trip_cost_usd
    );
    let equal = archive(&[100., 150.], &[100., 150.]);
    assert_eq!(evaluate_basis_carry(&equal, &opts)?.basis_pnl_usd, 0.);
    a.long_candles.push(a.long_candles[0]);
    assert!(evaluate_basis_carry(&a, &opts).is_err());
    a.long_candles.pop();
    a.carry.canonical_asset = "SKHYNIX".into();
    assert!(evaluate_basis_carry(&a, &opts).is_err());
    Ok(())
}

#[test]
fn entry_gate_waits_and_excludes_the_entry_settlement() -> Result<()> {
    let mut a = archive(&[100., 100., 100.], &[98., 101., 100.]);
    a.carry.short_funding = (1..=3)
        .map(|h| FundingPoint {
            ts_ms: h * HOUR_MS,
            rate: 0.001,
        })
        .collect();
    let cfg = CarryEvalConfig {
        notional_usd: 10_050.,
        extra_slip_bps: 0.,
    };
    assert_eq!(
        serde_json::to_vec(&evaluate_basis_carry(&a, &cfg)?)?,
        serde_json::to_vec(&evaluate_basis_carry_with_entry(&a, &cfg, None)?)?
    );
    let r = evaluate_basis_carry_with_entry(&a, &cfg, Some(0.))?;
    let timing = r.entry_timing.context("entry metadata")?;
    assert!(timing.entered);
    assert_eq!(timing.entry_ts_ms, Some(2 * HOUR_MS));
    assert_eq!(timing.entry_wait_hours, 1);
    assert_eq!(r.hourly_curve[0].combined_net_usd, 0.);
    assert_eq!(r.hourly_curve[1].cum_funding_usd, 0.);
    assert_eq!(r.short_settlements, 1);
    assert_eq!(r.basis_pnl_usd, 100.);
    assert_eq!(
        r.combined_net_usd,
        r.funding_gross_usd + r.basis_pnl_usd - r.round_trip_cost_usd
    );

    for last in [100., 104.] {
        a.short_candles[2].close = last;
        let flat = evaluate_basis_carry_with_entry(&a, &cfg, Some(200.))?;
        let timing = flat.entry_timing.context("entry metadata")?;
        assert!(!timing.entered);
        assert_eq!(timing.entry_ts_ms, None);
        assert_eq!(timing.entry_wait_hours, 3);
        assert_eq!(flat.entry_basis_bps, None);
        assert_eq!(
            [
                flat.funding_gross_usd,
                flat.basis_pnl_usd,
                flat.round_trip_cost_usd,
                flat.combined_net_usd,
                flat.combined_max_dd_bps
            ],
            [0.; 5]
        );
    }
    Ok(())
}

fn page(venue: &str, times: Vec<i64>) -> Value {
    let positional: Vec<_> = times
        .iter()
        .map(|t| json!([t, "99", "102", "98", "101", 0, 0, 0, "1"]))
        .collect();
    let closes = vec![101; times.len()];
    match venue {
        "dydx_perp" => json!({"candles":times.iter().rev().map(|t| json!({
            "startedAt":DateTime::<Utc>::from_timestamp_millis(*t).expect("fixture").to_rfc3339(),"close":"101"
        })).collect::<Vec<_>>()}),
        "backpack_perp" => {
            let time = |t| {
                DateTime::<Utc>::from_timestamp_millis(t)
                    .expect("fixture")
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            };
            json!(times
                .iter()
                .map(|t| json!({"start":time(*t),"end":time(*t+HOUR_MS),"close":"101"}))
                .collect::<Vec<_>>())
        }

        "extended_perp" => {
            json!({"status":"OK","data":times.iter().rev().map(|t| json!({"T":t,"c":"101"})).collect::<Vec<_>>()})
        }
        "kraken_perp" => {
            json!({"more_candles":false,"candles":times.iter().map(|t| json!({"time":t,"close":"101"})).collect::<Vec<_>>()})
        }
        "poloniex_spot" => json!(times
            .iter()
            .map(|t| json!([
                98,
                102,
                99,
                "101",
                0,
                0,
                0,
                0,
                0,
                t,
                0,
                "HOUR_1",
                t,
                t + HOUR_MS - 1
            ]))
            .collect::<Vec<_>>()),
        "xt_spot" => {
            json!({"rc":0,"result":times.iter().rev().map(|t|json!({"t":t,"c":"101"})).collect::<Vec<_>>()})
        }
        "bingx_spot" => json!({"code":0,"data":positional}),
        "woo_perp" => {
            json!({"success":true,"data":{"rows":times.iter().map(|t|json!({"start_timestamp":t,"close":101})).collect::<Vec<_>>()}})
        }
        "bingx_perp" => {
            json!({"code":0,"data":times.iter().map(|t| json!({"time":t,"close":"101"})).collect::<Vec<_>>()})
        }
        "kucoin_spot" => {
            json!({"code":"200000","data":times.iter().rev().map(|t| json!([(t/1000).to_string(),"99","101","102","98","1","101"])).collect::<Vec<_>>()})
        }
        "cryptocom_perp" | "cryptocom_spot" => {
            json!({"code":0,"result":{"data":times.iter().map(|t|json!({"t":t,"c":"101"})).collect::<Vec<_>>()}})
        }
        "htx_perp" | "htx_spot" => {
            json!({"status":"ok","data":times.iter().rev().map(|t|json!({"id":t/1000,"close":101})).collect::<Vec<_>>()})
        }
        "kucoin_perp" => json!({"code":"200000","data":positional}),
        "mexc_perp" => {
            json!({"success":true,"code":0,"data":{"time":times.iter().map(|t| t/1000).collect::<Vec<_>>(),"close":closes}})
        }
        "coinbase_spot" => json!(times
            .iter()
            .rev()
            .map(|t| json!([t / 1000, 98, 103, 100, 101, 2]))
            .collect::<Vec<_>>()),
        "bitfinex_spot" => json!(times
            .iter()
            .map(|t| json!([t, 99, 101, 104, 98, 1]))
            .collect::<Vec<_>>()),
        "aster" | "binance_perp" | "binance_spot" | "mexc_spot" => json!(positional),
        "okx_perp" | "okx_spot" => json!({"code":"0","data":positional}),
        "bitget_spot" | "bitget_perp" => json!({"code":"00000","data":positional}),
        "bybit_perp" | "bybit_spot" => json!({"retCode":0,"result":{"list":positional}}),
        "gate_spot" => json!(times
            .iter()
            .map(|t| json!([
                (t / 1000).to_string(),
                "1000",
                "101",
                "102",
                "98",
                "100",
                "9",
                "true"
            ]))
            .collect::<Vec<_>>()),
        "lighter" => {
            json!({"code":200,"c":times.iter().map(|t| json!({"t":t,"c":101})).collect::<Vec<_>>()})
        }
        "gate_perp" => json!(times
            .iter()
            .map(|t| json!({"t":t/1000,"c":"101"}))
            .collect::<Vec<_>>()),
        "deribit_perp" => json!({"result":{"status":"ok","ticks":times,"close":closes}}),
        _ => json!(times
            .iter()
            .map(|t| json!({"t":t,"c":"101"}))
            .collect::<Vec<_>>()),
    }
}

#[test]
fn bingx_retries_explicit_transient_response() -> Result<()> {
    let mut responses = [
        json!({"code":100001,"msg":"请稍后重试"}),
        page("bingx_perp", vec![0]),
    ]
    .into_iter();
    let doc = retry_bingx_candles(|| responses.next().context("unexpected retry"), || {})?;
    assert_eq!(parse_candles("bingx_perp", &doc)?[0].ts_ms, HOUR_MS);
    Ok(())
}

#[test]
fn xt_exclusive_rounded_page_ends_keep_all_90_day_closes() -> Result<()> {
    let bars = fetch_candle_pages("xt_spot", 1, 2160 * HOUR_MS + 1, |from, to| {
        let url = xt_candle_url("btc_usdt", from, to);
        let end: i64 = url
            .split_once("&endTime=")
            .context("missing endTime")?
            .1
            .split('&')
            .next()
            .context("missing timestamp")?
            .parse()?;
        let opens: Vec<_> = (from..end.div_euclid(HOUR_MS) * HOUR_MS)
            .step_by(HOUR_MS as usize)
            .collect();
        assert!(opens.len() <= 100);
        Ok(page("xt_spot", opens))
    })?;
    assert_eq!(
        bars.iter().map(|p| p.ts_ms).collect::<Vec<_>>(),
        (1..=2160).map(|i| i * HOUR_MS).collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn bitget_rounded_page_boundaries_keep_all_720_closes() -> Result<()> {
    let bars = fetch_candle_pages("bitget_perp", 1, 720 * HOUR_MS + 1, |from, to| {
        // Observed API behavior: hour-rounded exclusive start and inclusive end.
        let data: Vec<_> = (from + HOUR_MS..=to)
            .step_by(HOUR_MS as usize)
            .map(|ts| json!([ts, 100, 102, 99, 101]))
            .collect();
        assert!(data.len() <= 100);
        Ok(json!({"code":"00000","data":data}))
    })?;
    assert_eq!(
        bars.iter().map(|p| p.ts_ms).collect::<Vec<_>>(),
        (1..=720).map(|i| i * HOUR_MS).collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn gate_spot_uses_close_column_and_ignores_unclosed_rows() -> Result<()> {
    let points = parse_candles(
        "gate_spot",
        &json!([
            ["3600", "12345", "101", "105", "99", "100", "12", "true"],
            ["7200", "23456", "102", "105", "99", "101", "20", "false"]
        ]),
    )?;
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].ts_ms, 2 * HOUR_MS);
    assert_eq!(points[0].close, 101.);
    Ok(())
}

#[test]
fn htx_spot_trims_latest_page_and_rejects_ninety_days() -> Result<()> {
    let end = 2000 * HOUR_MS + 1;
    let start = end - 1440 * HOUR_MS;
    let now = end - 1;
    let doc = page("htx_spot", (1..=2000).map(|h| h * HOUR_MS).collect());
    assert_eq!(htx_spot_candles(&doc, start, end, now)?.len(), 1440);
    assert!(validate_htx_spot_span(end - 2160 * HOUR_MS, end).is_err());
    Ok(())
}

#[test]
fn each_verified_payload_supports_bounded_close_time_pagination() -> Result<()> {
    for &venue in SUPPORTED_BASIS_CARRY_VENUES {
        if venue == "htx_spot" {
            continue;
        }
        let mut calls = 0;
        let mut points = fetch_candle_pages(venue, 1, 2160 * HOUR_MS + 1, |from, to| {
            calls += 1;
            let times: Vec<_> = if venue == "bitget_perp" {
                (from + HOUR_MS..=to).step_by(HOUR_MS as usize).collect()
            } else if venue == "coinbase_spot" {
                (from - HOUR_MS..=to).step_by(HOUR_MS as usize).collect()
            } else if venue == "bitget_spot" {
                // The endpoint returns the trailing 200 opens before endTime.
                (to - 200 * HOUR_MS..to).step_by(HOUR_MS as usize).collect()
            } else {
                (from..to).step_by(HOUR_MS as usize).collect()
            };
            assert!(
                times.len()
                    <= match venue {
                        "coinbase_spot" => 300,
                        "bitget_spot" => 200,
                        _ => 100,
                    }
            );
            Ok(page(venue, times))
        })?;
        assert_eq!(
            calls,
            if venue == "coinbase_spot" { 8 } else { 23 },
            "{venue}"
        );
        points.sort_by_key(|point| point.ts_ms);
        assert_eq!(
            points.iter().map(|p| p.ts_ms).collect::<Vec<_>>(),
            (1..=2160).map(|i| i * HOUR_MS).collect::<Vec<_>>(),
            "{venue}"
        );
        assert!(points.iter().all(|p| p.close == 101.));
    }
    assert!(parse_candles(
        "okx_perp",
        &json!({"code":"0","data":[[0,1,1,1,1,0,0,0,"0"]]})
    )?
    .is_empty());
    assert!(parse_candles(
        "deribit_perp",
        &json!({"result":{"status":"ok","ticks":[0],"close":[]}})
    )
    .is_err());
    Ok(())
}
