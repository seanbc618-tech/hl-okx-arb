//! Unit-matched historical price-basis and settled-funding simulation.

use super::carry::{
    evaluate_carry, points, CarryArchive, CarryEvalConfig, CarryRequest, FundingClient,
    FundingPoint,
};
use crate::{
    download::report_directory,
    http::PublicClient,
    paper::runtime::csv_row,
    timeutil::{DAY_MS, HOUR_MS},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub const SUPPORTED_BASIS_CARRY_VENUES: &[&str] = &[
    "hl_hip3",
    "hl_perp",
    "aster",
    "binance_perp",
    "coinbase_spot",
    "mexc_spot",
    "bingx_spot",
    "woo_perp",
    "poloniex_spot",
    "xt_spot",
    "cryptocom_spot",
    "cryptocom_perp",
    "htx_spot",
    "htx_perp",
    "bitfinex_spot",
    "binance_spot",
    "okx_spot",
    "bybit_spot",
    "gate_spot",
    "bitget_spot",
    "kucoin_spot",
    "kucoin_perp",
    "mexc_perp",
    "bingx_perp",
    "extended_perp",
    "kraken_perp",
    "dydx_perp",
    "backpack_perp",
    "bitget_perp",
    "bybit_perp",
    "okx_perp",
    "gate_perp",
    "lighter",
    "deribit_perp",
];

/// Timestamp of the completed candle's close, in Unix milliseconds.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct CandlePoint {
    pub ts_ms: i64,
    pub close: f64,
}

#[derive(Serialize, Deserialize)]
pub struct BasisCarryArchive {
    pub carry: CarryArchive,
    pub long_candles: Vec<CandlePoint>,
    pub short_candles: Vec<CandlePoint>,
}

#[derive(Serialize, Deserialize)]
pub struct BasisCarryHourlyRow {
    pub ts_ms: i64,
    pub utc_time: String,
    pub long_close: f64,
    pub short_close: f64,
    pub basis_bps: f64,
    pub cum_funding_usd: f64,
    pub unrealized_basis_usd: f64,
    pub combined_net_usd: f64,
    pub combined_net_pct: f64,
}

#[derive(Default)]
pub struct BasisCarryConfig {
    pub eval: CarryEvalConfig,
    pub min_entry_basis_bps: Option<f64>,
}

pub(super) fn validate_entry_basis(minimum: Option<f64>) -> Result<()> {
    ensure!(
        minimum.is_none_or(f64::is_finite),
        "min-entry-basis-bps must be finite"
    );
    Ok(())
}

fn basis_bps(long: f64, short: f64) -> f64 {
    (short - long) / (long / 2. + short / 2.) * 10_000.
}

#[derive(Serialize)]
pub struct EntryTiming {
    pub entered: bool,
    pub entry_ts_ms: Option<i64>,
    pub entry_wait_hours: usize,
}

#[derive(Serialize)]
pub struct BasisCarryReport {
    pub report_dir: Option<PathBuf>,
    pub archive_path: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub held_start_ms: i64,
    pub held_end_ms: i64,
    pub actual_span_days: f64,
    pub notional_usd: f64,
    pub unit_qty: f64,
    pub extra_slip_bps: f64,
    pub long_taker_bps: f64,
    pub short_taker_bps: f64,
    pub round_trip_cost_bps: f64,
    pub round_trip_cost_usd: f64,
    pub aligned_bars: usize,
    pub long_candle_count: usize,
    pub short_candle_count: usize,
    pub coverage_pct: f64,
    pub entry_long_price: f64,
    pub entry_short_price: f64,
    pub exit_long_price: f64,
    pub exit_short_price: f64,
    pub entry_basis_bps: Option<f64>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub entry_timing: Option<EntryTiming>,
    pub exit_basis_bps: f64,
    pub min_basis_bps: f64,
    pub max_basis_bps: f64,
    pub basis_std_bps: f64,
    pub long_settlements: usize,
    pub short_settlements: usize,
    pub funding_gross_usd: f64,
    pub funding_net_usd: f64,
    pub funding_net_apr_pct: f64,
    pub funding_max_dd_bps: f64,
    pub basis_pnl_usd: f64,
    pub combined_net_usd: f64,
    pub combined_net_return_pct: f64,
    pub combined_net_apr_pct: f64,
    pub combined_max_dd_usd: f64,
    pub combined_max_dd_bps: f64,
    pub hourly_curve: Vec<BasisCarryHourlyRow>,
    pub return_scope: &'static str,
}

pub(crate) fn candles(points: &[CandlePoint], start: i64, end: i64) -> Result<BTreeMap<i64, f64>> {
    let mut out = BTreeMap::new();
    for p in points {
        ensure!(
            p.close.is_finite() && p.close > 0.,
            "invalid close at {}",
            p.ts_ms
        );
        ensure!(
            p.ts_ms.rem_euclid(HOUR_MS) == 0,
            "unaligned hourly close timestamp {}",
            p.ts_ms
        );
        ensure!(
            out.insert(p.ts_ms, p.close).is_none(),
            "duplicate candle timestamp {}",
            p.ts_ms
        );
    }
    out.retain(|ts, _| (start..end).contains(ts));
    Ok(out)
}

pub fn evaluate_basis_carry(
    archive: &BasisCarryArchive,
    cfg: &CarryEvalConfig,
) -> Result<BasisCarryReport> {
    evaluate_basis_carry_with_entry(archive, cfg, None)
}

/// Evaluate an optional entry threshold against completed closes in chronological order.
pub fn evaluate_basis_carry_with_entry(
    archive: &BasisCarryArchive,
    cfg: &CarryEvalConfig,
    minimum: Option<f64>,
) -> Result<BasisCarryReport> {
    validate_entry_basis(minimum)?;
    let a = &archive.carry;
    let carry = evaluate_carry(a, cfg)?;
    let long = candles(&archive.long_candles, a.start_ms, a.end_ms)?;
    let short = candles(&archive.short_candles, a.start_ms, a.end_ms)?;
    let bars: Vec<_> = long
        .iter()
        .filter_map(|(&ts, &l)| Some((ts, l, *short.get(&ts)?)))
        .collect();
    ensure!(
        bars.len() >= 2,
        "at least two aligned hourly closes are required"
    );
    let entry = match minimum {
        None => Some(0),
        Some(threshold) => bars[..bars.len() - 1]
            .iter()
            .position(|&(_, l, s)| basis_bps(l, s) >= threshold),
    };
    let first_ts = bars[0].0;
    let (start, l0, s0) = entry.map_or((first_ts, 0., 0.), |i| bars[i]);
    let &(end, lf, sf) = bars.last().context("missing exit close")?;
    let span = if entry.is_some() {
        (end - start) as f64 / DAY_MS as f64
    } else {
        0.
    };
    let (unit_qty, cost) = if entry.is_some() {
        (
            cfg.notional_usd / (l0 / 2. + s0 / 2.),
            carry.round_trip_cost_usd,
        )
    } else {
        (0., 0.)
    };
    let bps = |usd: f64| usd / cfg.notional_usd * 10_000.;
    let mut events = BTreeMap::<i64, f64>::new();
    let mut counts = [0; 2];
    for ((stream, sign), count) in [(&a.long_funding, -1.), (&a.short_funding, 1.)]
        .into_iter()
        .zip(&mut counts)
    {
        if entry.is_none() {
            break;
        }
        let settled = points(stream, start + i64::from(minimum.is_some()), end + 1)?;
        *count = settled.len();
        for (ts, rate) in settled {
            *events.entry(ts).or_default() += rate * cfg.notional_usd * sign;
        }
    }
    let mut events = events.into_iter().peekable();
    let mut funding = 0.;
    let (mut funding_peak, mut peak) = (-cost, -cost);
    let (mut funding_dd, mut dd) = (0_f64, 0_f64);
    let mut curve = Vec::with_capacity(bars.len());
    for (ts, l, s) in bars {
        while let Some((_, payment)) = events.next_if(|(time, _)| *time <= ts) {
            funding += payment;
            funding_peak = funding_peak.max(funding - cost);
            funding_dd = funding_dd.max(funding_peak - (funding - cost));
        }
        let basis = basis_bps(l, s);
        let (mtm, net) = if entry.is_some() && ts >= start {
            let mtm = unit_qty * ((l - l0) - (s - s0));
            (mtm, funding + mtm - cost)
        } else {
            (0., 0.)
        };
        if entry.is_some() && ts >= start {
            peak = peak.max(net);
            dd = dd.max(peak - net);
        }
        ensure!(
            [basis, mtm, net, bps(net)].into_iter().all(f64::is_finite),
            "non-finite hourly accounting"
        );
        curve.push(BasisCarryHourlyRow {
            ts_ms: ts,
            utc_time: DateTime::<Utc>::from_timestamp_millis(ts)
                .context("invalid UTC close")?
                .to_rfc3339(),
            long_close: l,
            short_close: s,
            basis_bps: basis,
            cum_funding_usd: funding,
            unrealized_basis_usd: mtm,
            combined_net_usd: net,
            combined_net_pct: bps(net) / 100.,
        });
    }
    let held = &curve[entry.unwrap_or_default()..];
    let last = curve.last().context("empty curve")?;
    let mean = held.iter().map(|r| r.basis_bps).sum::<f64>() / held.len() as f64;
    let std = (held
        .iter()
        .map(|r| (r.basis_bps - mean).powi(2))
        .sum::<f64>()
        / curve.len() as f64)
        .sqrt();
    let funding_net = funding - cost;
    let annualize = |usd| {
        if span > 0. {
            bps(usd) / 100. * (365. / span)
        } else {
            0.
        }
    };
    let funding_apr = annualize(funding_net);
    let combined_apr = annualize(last.combined_net_usd);
    ensure!(
        [
            unit_qty,
            std,
            funding_apr,
            combined_apr,
            bps(dd),
            bps(funding_dd)
        ]
        .into_iter()
        .all(f64::is_finite)
            && (entry.is_none() || unit_qty > 0.),
        "non-finite basis carry summary"
    );
    let expected = (a.end_ms - 1).div_euclid(HOUR_MS) - (a.start_ms - 1).div_euclid(HOUR_MS);
    Ok(BasisCarryReport {
        report_dir:None,archive_path:None,csv_path:None,orders_submitted:false,
        canonical_asset:a.canonical_asset.clone(),long_venue:a.long_venue.clone(),short_venue:a.short_venue.clone(),
        long_symbol:a.long_symbol.clone(),short_symbol:a.short_symbol.clone(),
        start_ms:a.start_ms,end_ms:a.end_ms,held_start_ms:start,held_end_ms:end,actual_span_days:span,
        notional_usd:cfg.notional_usd,unit_qty,extra_slip_bps:cfg.extra_slip_bps,long_taker_bps:a.long_taker_bps,short_taker_bps:a.short_taker_bps,
        round_trip_cost_bps:carry.round_trip_cost_bps,round_trip_cost_usd:cost,
        aligned_bars:curve.len(),long_candle_count:long.len(),short_candle_count:short.len(),coverage_pct:curve.len() as f64 / expected as f64 *100.,
        entry_long_price:l0,entry_short_price:s0,exit_long_price:lf,exit_short_price:sf,
        entry_basis_bps:entry.map(|i| curve[i].basis_bps),exit_basis_bps:last.basis_bps,
        entry_timing:minimum.map(|_| EntryTiming {
            entered:entry.is_some(), entry_ts_ms:entry.map(|_| start),
            entry_wait_hours:entry.map_or(curve.len(), |_| ((start - first_ts) / HOUR_MS) as usize),
        }),
        min_basis_bps:held.iter().map(|r|r.basis_bps).fold(f64::INFINITY,f64::min),
        max_basis_bps:held.iter().map(|r|r.basis_bps).fold(f64::NEG_INFINITY,f64::max),basis_std_bps:std,
        long_settlements:counts[0],short_settlements:counts[1],funding_gross_usd:funding,funding_net_usd:funding_net,
        funding_net_apr_pct:funding_apr,funding_max_dd_bps:bps(funding_dd),
        basis_pnl_usd:last.unrealized_basis_usd,combined_net_usd:last.combined_net_usd,
        combined_net_return_pct:last.combined_net_pct,combined_net_apr_pct:combined_apr,
        combined_max_dd_usd:dd,combined_max_dd_bps:bps(dd),hourly_curve:curve,
        return_scope:"Combined settled funding and hourly close price-basis mark-to-market, unit-matched and net of fees and slippage. Excludes intrabar liquidation, margin dynamics and borrow costs.",
    })
}

fn array(value: &Value) -> Result<&Vec<Value>> {
    value.as_array().context("expected candle array")
}

fn close_point(time: &Value, price: &Value, seconds: bool) -> Result<CandlePoint> {
    let open = time
        .as_i64()
        .or_else(|| time.as_str()?.parse().ok())
        .context("invalid candle timestamp")?;
    let open = if seconds {
        open.checked_mul(1000)
            .context("candle timestamp overflow")?
    } else {
        open
    };
    let ts_ms = open
        .checked_add(HOUR_MS)
        .context("candle close timestamp overflow")?;
    let close = price
        .as_f64()
        .or_else(|| price.as_str()?.parse().ok())
        .filter(|v| v.is_finite() && *v > 0.)
        .context("invalid candle close price")?;
    Ok(CandlePoint { ts_ms, close })
}

fn parse_candles(venue: &str, doc: &Value) -> Result<Vec<CandlePoint>> {
    let rows = match venue {
        "cryptocom_perp" | "cryptocom_spot" => {
            ensure!(doc["code"] == 0, "Crypto.com candle request failed");
            &doc["result"]["data"]
        }
        "htx_perp" | "htx_spot" => {
            ensure!(doc["status"] == "ok", "HTX candle request failed");
            &doc["data"]
        }
        "dydx_perp" => &doc["candles"],
        "extended_perp" => {
            ensure!(doc["status"] == "OK", "Extended candle request failed");
            &doc["data"]
        }
        "kraken_perp" => {
            ensure!(
                doc["more_candles"] == false,
                "Kraken truncated requested candle window"
            );
            &doc["candles"]
        }
        "poloniex_spot" => doc,
        "xt_spot" => {
            ensure!(doc["rc"] == 0, "XT candle request failed");
            &doc["result"]
        }
        "woo_perp" => {
            ensure!(doc["success"] == true, "WOO X candle request failed");
            &doc["data"]["rows"]
        }
        "bingx_perp" | "bingx_spot" => {
            ensure!(
                doc["code"] == 0,
                "BingX candle request failed: {}",
                doc["msg"]
            );
            &doc["data"]
        }
        "bitget_perp" | "bitget_spot" => {
            ensure!(
                doc["code"] == "00000",
                "Bitget candle request failed: {}",
                doc["msg"]
            );
            &doc["data"]
        }
        "bybit_perp" | "bybit_spot" => {
            ensure!(
                doc["retCode"] == 0,
                "Bybit candle request failed: {}",
                doc["retMsg"]
            );
            &doc["result"]["list"]
        }
        "okx_perp" | "okx_spot" => {
            ensure!(
                doc["code"] == "0",
                "OKX candle request failed: {}",
                doc["msg"]
            );
            &doc["data"]
        }
        "lighter" => {
            ensure!(doc["code"] == 200, "Lighter candle request failed");
            &doc["c"]
        }
        "kucoin_perp" | "kucoin_spot" => {
            ensure!(doc["code"] == "200000", "KuCoin candle request failed");
            &doc["data"]
        }
        "mexc_perp" => {
            ensure!(
                doc["success"] == true && doc["code"] == 0,
                "MEXC candle request failed"
            );
            let times = array(&doc["data"]["time"])?;
            let closes = array(&doc["data"]["close"])?;
            ensure!(
                times.len() == closes.len(),
                "MEXC candle columns have unequal lengths"
            );
            return times
                .iter()
                .zip(closes)
                .map(|(t, c)| close_point(t, c, true))
                .collect();
        }
        "deribit_perp" => {
            let r = &doc["result"];
            if r["status"] == "no_data" {
                return Ok(Vec::new());
            }
            ensure!(r["status"] == "ok", "Deribit candle request failed");
            let ticks = array(&r["ticks"])?;
            let closes = array(&r["close"])?;
            ensure!(
                ticks.len() == closes.len(),
                "Deribit candle columns have unequal lengths"
            );
            return ticks
                .iter()
                .zip(closes)
                .map(|(t, c)| close_point(t, c, false))
                .collect();
        }
        _ => doc,
    };
    array(rows)?
        .iter()
        .filter(|r| match venue {
            "okx_perp" | "okx_spot" => r[8] == "1",
            "gate_spot" => r[7] == "true",
            _ => true,
        })
        .map(|r| match venue {
            "hl_hip3" | "hl_perp" | "lighter" | "gate_perp" => {
                close_point(&r["t"], &r["c"], venue == "gate_perp")
            }
            "dydx_perp" => {
                let open = DateTime::parse_from_rfc3339(
                    r["startedAt"]
                        .as_str()
                        .context("missing dYdX candle start")?,
                )?;
                close_point(&json!(open.timestamp_millis()), &r["close"], false)
            }
            "backpack_perp" => {
                let open = super::carry::backpack_time(&r["start"])?;
                let point = close_point(&json!(open), &r["close"], false)?;
                ensure!(
                    point.ts_ms == super::carry::backpack_time(&r["end"])?,
                    "unexpected Backpack candle duration"
                );
                Ok(point)
            }
            "bitfinex_spot" => close_point(&r[0], &r[2], false),
            "coinbase_spot" => close_point(&r[0], &r[4], true),
            "gate_spot" | "kucoin_spot" => close_point(&r[0], &r[2], true),
            "extended_perp" => close_point(&r["T"], &r["c"], false),
            "cryptocom_perp" | "cryptocom_spot" => close_point(&r["t"], &r["c"], false),
            "htx_perp" | "htx_spot" => close_point(&r["id"], &r["close"], true),
            "kraken_perp" => close_point(&r["time"], &r["close"], false),
            "poloniex_spot" => close_point(&r[12], &r[3], false),
            "xt_spot" => close_point(&r["t"], &r["c"], false),
            "woo_perp" => close_point(&r["start_timestamp"], &r["close"], false),
            "bingx_perp" => close_point(&r["time"], &r["close"], false),
            _ => close_point(&r[0], &r[4], false),
        })
        .collect()
}

fn fetch_candle_pages(
    venue: &str,
    start: i64,
    end: i64,
    mut request: impl FnMut(i64, i64) -> Result<Value>,
) -> Result<Vec<CandlePoint>> {
    // Request by open time, then filter and join by close time.
    let mut cursor = (start.div_euclid(HOUR_MS) - 1) * HOUR_MS;
    let page_hours = if venue == "coinbase_spot" { 288 } else { 96 };
    let end_open = (end - 1).div_euclid(HOUR_MS) * HOUR_MS;
    let mut result: Vec<CandlePoint> = Vec::new();
    for _ in 0..32 {
        if cursor >= end_open {
            result.sort_by_key(|p| p.ts_ms);
            result.dedup_by_key(|p| p.ts_ms);
            return Ok(result);
        }
        let next = (cursor + page_hours * HOUR_MS).min(end_open);
        ensure!(next > cursor, "candle cursor did not advance");
        // Bitget rounds the end down and can return a trailing window that
        // excludes the start. Pad the start and trim the overlapping end.
        let request_start = if venue == "bitget_perp" {
            cursor - HOUR_MS
        } else {
            cursor
        };
        let candles = parse_candles(venue, &request(request_start, next)?)
            .with_context(|| format!("parse {venue} candles at {cursor}"))?;
        result.extend(candles.into_iter().filter(|p| {
            (cursor..next).contains(&(p.ts_ms - HOUR_MS)) && (start..end).contains(&p.ts_ms)
        }));
        cursor = next;
    }
    anyhow::bail!("candle pagination exceeded 32 pages")
}

fn validate_htx_spot_span(start: i64, end: i64) -> Result<()> {
    ensure!(
        end.saturating_sub(start) <= 83 * crate::timeutil::DAY_MS,
        "HTX spot hourly candles support at most 83 days (2,000 recent bars)"
    );
    Ok(())
}

fn htx_spot_candles(doc: &Value, start: i64, end: i64, now: i64) -> Result<Vec<CandlePoint>> {
    let mut candles = parse_candles("htx_spot", doc)?;
    candles.retain(|p| (start..end).contains(&p.ts_ms) && p.ts_ms <= now);
    candles.sort_by_key(|p| p.ts_ms);
    candles.dedup_by_key(|p| p.ts_ms);
    Ok(candles)
}

fn xt_candle_url(symbol: &str, from: i64, to: i64) -> String {
    // XT floors endTime to the hour and excludes that hour.
    format!("https://sapi.xt.com/v4/public/kline?symbol={symbol}&interval=1h&startTime={from}&endTime={to}&limit=100")
}

fn fetch_candles(
    client: &PublicClient,
    funding: &FundingClient<'_>,
    venue: &str,
    symbol: &str,
    start: i64,
    end: i64,
) -> Result<Vec<CandlePoint>> {
    const TIMEOUT: Duration = Duration::from_secs(15);
    if venue == "htx_spot" {
        validate_htx_spot_span(start, end)?;
        let url = format!(
            "https://api.huobi.pro/market/history/kline?symbol={symbol}&period=60min&size=2000"
        );
        return htx_spot_candles(
            &client.get_json(&url, TIMEOUT)?,
            start,
            end,
            Utc::now().timestamp_millis(),
        );
    }
    let id = if venue == "lighter" {
        Some(funding.lighter_market_id(symbol)?)
    } else {
        None
    };
    fetch_candle_pages(venue, start, end, |from, to| {
        let last = to - 1;
        let url=match venue {
            "hl_hip3"|"hl_perp"=>return client.post_json("https://api.hyperliquid.xyz/info",&json!({
                "type":"candleSnapshot","req":{"coin":symbol,"interval":"1h","startTime":from,"endTime":last}
            }),TIMEOUT),
            "kucoin_perp"=>format!("https://api-futures.kucoin.com/api/v1/kline/query?symbol={symbol}&granularity=60&from={from}&to={last}"),
            "dydx_perp"=>{
                let iso = |t| DateTime::<Utc>::from_timestamp_millis(t).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).context("invalid dYdX candle timestamp");
                format!("https://indexer.dydx.trade/v4/candles/perpetualMarkets/{symbol}?resolution=1HOUR&fromISO={}&toISO={}&limit=100", iso(from)?, iso(to)?)
            }
            "backpack_perp"=>format!("https://api.backpack.exchange/api/v1/klines?symbol={symbol}&interval=1h&startTime={}&endTime={}",from/1000,to/1000),
            "extended_perp"=>format!("https://api.starknet.extended.exchange/api/v1/info/candles/{symbol}/trades?interval=1h&limit={}&endTime={to}", (to-from)/HOUR_MS),
            "kraken_perp"=>format!("https://futures.kraken.com/api/charts/v1/trade/{symbol}/1h?from={}&to={}", from/1000,last/1000),
            "poloniex_spot" => format!("https://api.poloniex.com/markets/{symbol}/candles?interval=HOUR_1&startTime={from}&endTime={last}&limit=100"),
            "xt_spot" => xt_candle_url(symbol, from, to),
            "woo_perp" => format!("https://api-pub.woo.org/v1/hist/kline?symbol={symbol}&type=1h&start_time={from}&end_time={last}&limit=100"),
            "bingx_spot" => format!("https://open-api.bingx.com/openApi/spot/v2/market/kline?symbol={symbol}&interval=1h&startTime={from}&endTime={last}&limit=100"),
            "bingx_perp"=>format!("https://open-api.bingx.com/openApi/swap/v3/quote/klines?symbol={symbol}&interval=1h&startTime={from}&endTime={to}&limit=100"),
            "cryptocom_perp" | "cryptocom_spot" => format!("https://api.crypto.com/exchange/v1/public/get-candlestick?instrument_name={symbol}&timeframe=1h&start_ts={from}&end_ts={last}&count=100"),
            "htx_perp"=>format!("https://api.hbdm.com/linear-swap-ex/market/history/kline?contract_code={symbol}&period=60min&from={}&to={}",from/1000,last/1000),
            "mexc_perp"=>format!("https://contract.mexc.com/api/v1/contract/kline/{symbol}?interval=Min60&start={}&end={}",from/1000,last/1000),
            "coinbase_spot"=>{
                let iso = |t| DateTime::<Utc>::from_timestamp_millis(t)
                    .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).context("invalid Coinbase candle timestamp");
                format!("https://api.exchange.coinbase.com/products/{symbol}/candles?granularity=3600&start={}&end={}",iso(from)?,iso(to)?)
            }
            "mexc_spot"=>format!("https://api.mexc.com/api/v3/klines?symbol={symbol}&interval=60m&startTime={from}&endTime={last}&limit=1000"),
            "bitfinex_spot"=>format!("https://api-pub.bitfinex.com/v2/candles/trade:1h:{symbol}/hist?start={from}&end={last}&limit=1000&sort=1"),
            "binance_spot"=>format!("https://api.binance.com/api/v3/klines?symbol={symbol}&interval=1h&startTime={from}&endTime={last}&limit=1000"),
            "binance_perp"=>format!("https://fapi.binance.com/fapi/v1/klines?symbol={symbol}&interval=1h&startTime={from}&endTime={last}&limit=100"),
            "aster"=>format!("https://fapi.asterdex.com/fapi/v1/klines?symbol={symbol}&interval=1h&startTime={from}&endTime={last}&limit=100"),
            "bitget_perp"=>format!("https://api.bitget.com/api/v2/mix/market/history-candles?symbol={symbol}&productType=USDT-FUTURES&granularity=1H&startTime={from}&endTime={to}&limit=100"),
            "bitget_spot"=>format!("https://api.bitget.com/api/v2/spot/market/history-candles?symbol={symbol}&granularity=1h&endTime={to}&limit=200"),
            "kucoin_spot"=>format!("https://api.kucoin.com/api/v1/market/candles?type=1hour&symbol={symbol}&startAt={}&endAt={}",from/1000,to/1000),
            "bybit_spot"=>format!("https://api.bybit.com/v5/market/kline?category=spot&symbol={symbol}&interval=60&start={from}&end={last}&limit=200"),
            "gate_spot"=>format!("https://api.gateio.ws/api/v4/spot/candlesticks?currency_pair={symbol}&interval=1h&from={}&to={}",from/1000,last/1000),
            "bybit_perp"=>format!("https://api.bybit.com/v5/market/kline?category=linear&symbol={symbol}&interval=60&start={from}&end={last}&limit=100"),
            "okx_perp"|"okx_spot"=>format!("https://www.okx.com/api/v5/market/history-candles?instId={symbol}&bar=1H&after={to}&before={}&limit=100",from-1),
            "gate_perp"=>format!("https://api.gateio.ws/api/v4/futures/usdt/candlesticks?contract={symbol}&interval=1h&from={}&to={}",from/1000,last/1000),
            "lighter"=>format!("https://mainnet.zklighter.elliot.ai/api/v1/candles?market_id={}&resolution=1h&start_timestamp={}&end_timestamp={}&count_back={}",id.context("missing Lighter market ID")?,from/1000,last/1000,(to-from)/HOUR_MS),
            "deribit_perp"=>format!("https://www.deribit.com/api/v2/public/get_tradingview_chart_data?instrument_name={symbol}&start_timestamp={from}&end_timestamp={last}&resolution=60"),
            _=>anyhow::bail!("unsupported public hourly candle venue {venue}"),
        };
        if venue == "bingx_perp" {
            return retry_bingx_candles(
                || client.get_json(&url, TIMEOUT),
                || {
                    std::thread::sleep(Duration::from_millis(500));
                },
            );
        }
        client.get_json(&url, TIMEOUT)
    })
}

fn retry_bingx_candles(
    mut request: impl FnMut() -> Result<Value>,
    mut pause: impl FnMut(),
) -> Result<Value> {
    for _ in 0..2 {
        let response = request()?;
        if response["code"] == 0 || response["msg"] != "请稍后重试" {
            return Ok(response);
        }
        pause();
    }
    request()
}

pub(crate) fn fetch_leg_history(
    client: &PublicClient,
    funding: &FundingClient<'_>,
    venue: &str,
    symbol: &str,
    start: i64,
    end: i64,
) -> Result<(Vec<CandlePoint>, Vec<FundingPoint>)> {
    let candles = fetch_candles(client, funding, venue, symbol, start, end)?;
    ensure!(
        !candles.is_empty(),
        "no hourly candles returned for {venue} {symbol}"
    );
    let settlements = funding.fetch(venue, symbol, start, end)?;
    ensure!(
        super::model::is_spot_venue(venue) || !settlements.is_empty(),
        "no settled funding returned for {venue} {symbol}"
    );
    Ok((candles, settlements))
}

pub enum BasisCarrySource<'a> {
    Live(&'a CarryRequest),
    Archive(&'a Path),
}

pub fn run_basis_carry(
    config: &Config,
    source: BasisCarrySource<'_>,
    cfg: &BasisCarryConfig,
    reports_dir: Option<&Path>,
    export_csv: bool,
) -> Result<BasisCarryReport> {
    cfg.eval.validate()?;
    validate_entry_basis(cfg.min_entry_basis_bps)?;
    ensure!(
        !export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let archive = match source {
        BasisCarrySource::Archive(path) => serde_json::from_slice(
            &fs::read(path).with_context(|| format!("read {}", path.display()))?,
        )?,
        BasisCarrySource::Live(request) => {
            let mut carry = request.prepare(config, Utc::now().timestamp_millis())?;
            for venue in [&carry.long_venue, &carry.short_venue] {
                if venue == "htx_spot" {
                    validate_htx_spot_span(carry.start_ms, carry.end_ms)?;
                }
                ensure!(
                    SUPPORTED_BASIS_CARRY_VENUES.contains(&venue.as_str()),
                    "unsupported public hourly candle venue {venue}"
                );
            }
            let client = PublicClient::new()?;
            let funding = FundingClient::new(&client);
            let mut legs = Vec::new();
            for (venue, symbol, settlements) in [
                (
                    &carry.long_venue,
                    &carry.long_symbol,
                    &mut carry.long_funding,
                ),
                (
                    &carry.short_venue,
                    &carry.short_symbol,
                    &mut carry.short_funding,
                ),
            ] {
                let (candles, history) = fetch_leg_history(
                    &client,
                    &funding,
                    venue,
                    symbol,
                    carry.start_ms,
                    carry.end_ms,
                )?;
                legs.push(candles);
                *settlements = history;
            }
            let short_candles = legs.pop().context("missing short candles")?;
            let long_candles = legs.pop().context("missing long candles")?;
            BasisCarryArchive {
                carry,
                long_candles,
                short_candles,
            }
        }
    };
    archive.carry.validate_blacklist(config)?;
    let mut report = evaluate_basis_carry_with_entry(&archive, &cfg.eval, cfg.min_entry_basis_bps)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        let path = dir.join("global_basis_carry_archive.json");
        fs::write(&path, serde_json::to_vec_pretty(&archive)?)?;
        report.archive_path = Some(path);
        report.report_dir = Some(dir.clone());
        if export_csv {
            let path = dir.join("global_basis_carry_hourly.csv");
            fs::write(&path, report.csv())?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_basis_carry.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_basis_carry.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl BasisCarryReport {
    fn csv(&self) -> String {
        let mut out=String::from("ts_ms,utc_time,long_close,short_close,basis_bps,cum_funding_usd,unrealized_basis_usd,combined_net_usd,combined_net_pct\r\n");
        for r in &self.hourly_curve {
            out.push_str(&csv_row([
                r.ts_ms.to_string(),
                r.utc_time.clone(),
                r.long_close.to_string(),
                r.short_close.to_string(),
                r.basis_bps.to_string(),
                r.cum_funding_usd.to_string(),
                r.unrealized_basis_usd.to_string(),
                r.combined_net_usd.to_string(),
                r.combined_net_pct.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    fn markdown(&self) -> Result<String> {
        let mut out=format!("# Global basis and funding carry\n\n{} · {} → {}\n\n{}\n\nHeld window (UTC milliseconds, inclusive) {} to {}. Aligned closes {} ({:.2}% coverage).\n\n| Metric | Value |\n|---|---:|\n",self.canonical_asset,self.long_venue,self.short_venue,self.return_scope,self.held_start_ms,self.held_end_ms,self.aligned_bars,self.coverage_pct);
        if let Some(timing) = &self.entry_timing {
            writeln!(out, "| Entry triggered | {} |", timing.entered)?;
            writeln!(out, "| Entry wait hours | {} |", timing.entry_wait_hours)?;
        }
        for (label, value) in [
            ("Matched base units", self.unit_qty),
            ("Round-trip costs USD", self.round_trip_cost_usd),
            ("Gross funding USD", self.funding_gross_usd),
            ("Basis PnL USD", self.basis_pnl_usd),
            ("Combined net USD", self.combined_net_usd),
            ("Combined net APR %", self.combined_net_apr_pct),
            ("Combined max drawdown USD", self.combined_max_dd_usd),
            ("Combined max drawdown bps", self.combined_max_dd_bps),
            ("Funding-only net APR %", self.funding_net_apr_pct),
            ("Funding-only max drawdown bps", self.funding_max_dd_bps),
        ] {
            writeln!(out, "| {label} | {value:.6} |")?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::carry::FundingPoint;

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
}
