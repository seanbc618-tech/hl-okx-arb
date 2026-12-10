//! Public hourly candle endpoints and bounded pagination.

use super::CandlePoint;
use crate::{
    global::{
        carry::{backpack_time, FundingClient, FundingPoint},
        model::is_spot_venue,
    },
    http::PublicClient,
    timeutil::HOUR_MS,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::time::Duration;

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

pub(super) fn parse_candles(venue: &str, doc: &Value) -> Result<Vec<CandlePoint>> {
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
                let open = backpack_time(&r["start"])?;
                let point = close_point(&json!(open), &r["close"], false)?;
                ensure!(
                    point.ts_ms == backpack_time(&r["end"])?,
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

pub(super) fn fetch_candle_pages(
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

pub(super) fn validate_htx_spot_span(start: i64, end: i64) -> Result<()> {
    ensure!(
        end.saturating_sub(start) <= 83 * crate::timeutil::DAY_MS,
        "HTX spot hourly candles support at most 83 days (2,000 recent bars)"
    );
    Ok(())
}

pub(super) fn htx_spot_candles(
    doc: &Value,
    start: i64,
    end: i64,
    now: i64,
) -> Result<Vec<CandlePoint>> {
    let mut candles = parse_candles("htx_spot", doc)?;
    candles.retain(|p| (start..end).contains(&p.ts_ms) && p.ts_ms <= now);
    candles.sort_by_key(|p| p.ts_ms);
    candles.dedup_by_key(|p| p.ts_ms);
    Ok(candles)
}

pub(super) fn xt_candle_url(symbol: &str, from: i64, to: i64) -> String {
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

pub(super) fn retry_bingx_candles(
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
        is_spot_venue(venue) || !settlements.is_empty(),
        "no settled funding returned for {venue} {symbol}"
    );
    Ok((candles, settlements))
}
