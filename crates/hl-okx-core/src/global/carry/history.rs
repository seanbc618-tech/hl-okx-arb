//! Public settled funding endpoints and bounded pagination.

use super::{date, is_spot_venue, FundingPoint};
use crate::{http::PublicClient, timeutil::DAY_MS};
use anyhow::{ensure, Context, Result};
use chrono::DateTime;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

pub(in crate::global) fn backpack_time(value: &Value) -> Result<i64> {
    let time = value.as_str().context("missing Backpack UTC timestamp")?;
    Ok(
        chrono::NaiveDateTime::parse_from_str(&time.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")?
            .and_utc()
            .timestamp_millis(),
    )
}

pub(super) fn parse_page(venue: &str, doc: &Value) -> Result<Vec<FundingPoint>> {
    let rows = match venue {
        "ondo_perp" => {
            ensure!(doc["success"] == true, "Ondo funding request failed");
            doc["result"].get("fundingRates").unwrap_or(&doc["result"])
        }
        "bitget_perp" => {
            ensure!(doc["code"] == "00000", "Bitget funding request failed");
            &doc["data"]
        }
        "lighter" => {
            ensure!(doc["code"] == 200, "Lighter funding request failed");
            &doc["fundings"]
        }
        "bybit_perp" => {
            ensure!(
                doc["retCode"] == 0,
                "Bybit funding request failed: {}",
                doc["retMsg"]
            );
            &doc["result"]["list"]
        }
        "okx_perp" => {
            ensure!(
                doc["code"] == "0",
                "OKX funding request failed: {}",
                doc["msg"]
            );
            &doc["data"]
        }
        "kucoin_perp" => {
            ensure!(doc["code"] == "200000", "KuCoin funding request failed");
            &doc["data"]
        }
        "woo_perp" => {
            ensure!(
                doc["success"] == true,
                "WOO X funding history request failed"
            );
            &doc["rows"]
        }
        "cryptocom_perp" => {
            ensure!(
                doc["code"] == 0,
                "Crypto.com historical funding request failed"
            );
            &doc["result"]["data"]
        }
        "htx_perp" => {
            ensure!(
                doc["status"] == "ok",
                "HTX historical funding request failed"
            );
            &doc["data"]["data"]
        }
        "mexc_perp" => {
            ensure!(
                doc["success"] == true && doc["code"] == 0,
                "MEXC funding request failed"
            );
            &doc["data"]["resultList"]
        }
        "bingx_perp" => {
            ensure!(
                doc["code"] == 0,
                "BingX funding request failed: {}",
                doc["msg"]
            );
            &doc["data"]
        }
        "extended_perp" => {
            ensure!(doc["status"] == "OK", "Extended funding request failed");
            &doc["data"]
        }
        "kraken_perp" => {
            ensure!(doc["result"] == "success", "Kraken funding request failed");
            &doc["rates"]
        }
        "dydx_perp" => &doc["historicalFunding"],
        "deribit_perp" => &doc["result"],
        _ => doc,
    };
    rows.as_array()
        .context("expected funding records array")?
        .iter()
        .map(|row| {
            let ts_ms = match venue {
                "ondo_perp" => DateTime::parse_from_rfc3339(
                    row["time"].as_str().context("missing Ondo funding time")?,
                )?
                .timestamp_millis(),
                "gate_perp" => integer(&row["t"])?
                    .checked_mul(1000)
                    .context("Gate timestamp overflow")?,
                "aster" | "bitget_perp" | "okx_perp" | "binance_perp" | "bingx_perp" => {
                    integer(&row["fundingTime"])?
                }
                "extended_perp" => integer(&row["T"])?,
                "dydx_perp" => DateTime::parse_from_rfc3339(
                    row["effectiveAt"]
                        .as_str()
                        .context("missing dYdX settlement time")?,
                )?
                .timestamp_millis(),
                "backpack_perp" => backpack_time(&row["intervalEndTimestamp"])?,

                "kraken_perp" => DateTime::parse_from_rfc3339(
                    row["timestamp"]
                        .as_str()
                        .context("missing Kraken funding time")?,
                )?
                .timestamp_millis(),
                "kucoin_perp" => integer(&row["timepoint"])?,

                "woo_perp" => integer(&row["funding_rate_timestamp"])?,
                "cryptocom_perp" => integer(&row["t"])?,
                "htx_perp" => integer(&row["funding_time"])?,
                "mexc_perp" => integer(&row["settleTime"])?,
                "bybit_perp" => integer(&row["fundingRateTimestamp"])?,
                "deribit_perp" => integer(&row["timestamp"])?,
                "lighter" => integer(&row["timestamp"])?
                    .checked_mul(1000)
                    .context("Lighter timestamp overflow")?,
                _ => integer(&row["time"])?,
            };
            let rate_value = match venue {
                "woo_perp" => &row["funding_rate"],
                "cryptocom_perp" => &row["v"],
                "htx_perp" => {
                    if row["realized_rate"].is_null() {
                        &row["funding_rate"]
                    } else {
                        &row["realized_rate"]
                    }
                }
                "gate_perp" => &row["r"],
                "extended_perp" => &row["f"],
                "dydx_perp" => &row["rate"],
                "kraken_perp" => &row["relativeFundingRate"],
                "lighter" => &row["rate"],
                "deribit_perp" => &row["interest_1h"],
                "okx_perp"
                    if !row["realizedRate"].is_null()
                        && row["realizedRate"].as_str() != Some("") =>
                {
                    &row["realizedRate"]
                }
                _ => &row["fundingRate"],
            };
            let mut rate = number(rate_value).context("missing or non-finite funding rate")?;
            if venue == "lighter" && rate != 0.0 {
                rate = match row["direction"].as_str() {
                    Some("long") => rate.abs() / 100.0,
                    Some("short") => -rate.abs() / 100.0,
                    _ => anyhow::bail!("unknown Lighter funding direction at {ts_ms}"),
                };
            }
            Ok(FundingPoint { ts_ms, rate })
        })
        .collect()
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

pub(super) fn integer(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .context("invalid funding timestamp")
}

fn fetch_legacy_leg(
    client: &PublicClient,
    venue: &str,
    symbol: &str,
    start: i64,
    end: i64,
) -> Result<Vec<FundingPoint>> {
    fetch_legacy_pages(venue, symbol, start, end, |url, body| {
        let timeout = Duration::from_secs(15);
        match body {
            Some(body) => client.post_json(url, &body, timeout),
            None => client.get_json(url, timeout),
        }
    })
}

pub(super) fn fetch_legacy_pages(
    venue: &str,
    symbol: &str,
    start: i64,
    end: i64,
    mut request: impl FnMut(&str, Option<Value>) -> Result<Value>,
) -> Result<Vec<FundingPoint>> {
    if is_spot_venue(venue) {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    let mut cursor = start;
    let mut next_cursor = String::new();
    let mut seen_cursors = BTreeSet::new();
    let mut previous_oldest = None;
    for page in 1..=500 {
        let gate_end = (cursor + 7 * DAY_MS).min(end);
        let doc = match venue {
            "hl_perp" | "hl_hip3" => request("https://api.hyperliquid.xyz/info", Some(json!({
                "type": "fundingHistory", "coin": symbol, "startTime": cursor, "endTime": end - 1,
            })))?,
            "binance_perp" => request(&format!("https://fapi.binance.com/fapi/v1/fundingRate?symbol={symbol}&startTime={cursor}&endTime={}&limit=1000", end - 1), None)?,
            "aster" => request(&format!("https://fapi.asterdex.com/fapi/v1/fundingRate?symbol={symbol}&startTime={cursor}&endTime={}&limit=1000", end - 1), None)?,
            "bitget_perp" => request(&format!("https://api.bitget.com/api/v2/mix/market/history-fund-rate?symbol={symbol}&productType=USDT-FUTURES&pageSize=100&pageNo={page}"), None)?,
            "gate_perp" => request(&format!("https://api.gateio.ws/api/v4/futures/usdt/funding_rate?contract={symbol}&from={}&to={}&limit=1000", cursor.div_euclid(1000), (gate_end - 1).div_euclid(1000)), None)?,
            "ondo_perp" => {
                let mut url = reqwest::Url::parse("https://api.ondoperps.xyz/v1/perps/funding_rate_history")?;
                let mut query = url.query_pairs_mut();
                query.append_pair("market", symbol).append_pair("limit", "1000");
                if !next_cursor.is_empty() {
                    query.append_pair("cursor", &next_cursor);
                }
                drop(query);
                request(url.as_str(), None)?
            }
            _ => anyhow::bail!("unsupported funding venue {venue}"),
        };
        let items =
            parse_page(venue, &doc).with_context(|| format!("{venue} funding page {page}"))?;
        let oldest = items.iter().map(|p| p.ts_ms).min();
        let latest = items.iter().map(|p| p.ts_ms).max();
        let count = items.len();
        result.extend(
            items
                .into_iter()
                .filter(|p| (start..end).contains(&p.ts_ms)),
        );
        match venue {
            "gate_perp" => {
                ensure!(count < 1000, "Gate funding page reached its limit");
                cursor = gate_end;
                if cursor >= end {
                    return Ok(result);
                }
            }
            "ondo_perp" | "bitget_perp" => {
                let Some(oldest) = oldest.filter(|ts| *ts >= start) else {
                    return Ok(result);
                };
                if venue == "ondo_perp" {
                    let page_info = doc
                        .get("pageInfo")
                        .or_else(|| doc["result"].get("pageInfo"));
                    let next = page_info.and_then(|info| info.get("nextCursor"));
                    match next {
                        None | Some(Value::Null) => return Ok(result),
                        Some(Value::String(s)) if s.is_empty() => return Ok(result),
                        Some(Value::String(s)) => {
                            ensure!(
                                seen_cursors.insert(s.clone()),
                                "Ondo funding cursor repeated"
                            );
                            next_cursor.clone_from(s);
                        }
                        _ => anyhow::bail!("invalid Ondo funding cursor"),
                    }
                } else {
                    ensure!(
                        previous_oldest.is_none_or(|prev| oldest < prev),
                        "Bitget funding pagination did not advance"
                    );
                    previous_oldest = Some(oldest);
                }
            }
            _ => {
                let Some(latest) = latest else {
                    return Ok(result);
                };
                ensure!(
                    (cursor..end).contains(&latest),
                    "{venue} funding pagination returned an out-of-window cursor"
                );
                cursor = latest + 1;
                if cursor >= end {
                    return Ok(result);
                }
            }
        }
    }
    anyhow::bail!("{venue} funding pagination exceeded 500 pages")
}

const LIGHTER_ROOT: &str = "https://mainnet.zklighter.elliot.ai/api/v1";

pub(super) fn lighter_markets(doc: &Value) -> Result<BTreeMap<String, u64>> {
    ensure!(doc["code"] == 200, "Lighter market discovery failed");
    Ok(doc["order_book_details"]
        .as_array()
        .context("missing Lighter market list")?
        .iter()
        .filter(|row| row["market_type"] == "perp" && row["status"] == "active")
        .filter_map(|row| {
            Some((
                row["symbol"].as_str()?.to_ascii_uppercase(),
                row["market_id"].as_u64()?,
            ))
        })
        .collect())
}

pub(crate) struct FundingClient<'a> {
    client: &'a PublicClient,
    lighter: std::cell::OnceCell<Result<BTreeMap<String, u64>>>,
}

impl<'a> FundingClient<'a> {
    pub(crate) fn new(client: &'a PublicClient) -> Self {
        Self {
            client,
            lighter: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn lighter_market_id(&self, symbol: &str) -> Result<u64> {
        let markets = self.lighter.get_or_init(|| {
            self.client
                .get_json(
                    &format!("{LIGHTER_ROOT}/orderBookDetails"),
                    Duration::from_secs(15),
                )
                .and_then(|doc| lighter_markets(&doc))
        });
        markets
            .as_ref()
            .map_err(|err| anyhow::anyhow!("{err:#}"))?
            .get(&symbol.to_ascii_uppercase())
            .copied()
            .context("not listed on lighter")
    }

    pub(crate) fn fetch(
        &self,
        venue: &str,
        symbol: &str,
        start: i64,
        end: i64,
    ) -> Result<Vec<FundingPoint>> {
        let get = |url: &str| self.client.get_json(url, Duration::from_secs(15));
        let market_id = match venue {
            "lighter" => Some(self.lighter_market_id(symbol)?),
            "bybit_perp" | "okx_perp" | "deribit_perp" | "kucoin_perp" | "mexc_perp"
            | "bingx_perp" | "extended_perp" | "kraken_perp" | "dydx_perp" | "backpack_perp"
            | "woo_perp" | "cryptocom_perp" | "htx_perp" => None,
            _ => return fetch_legacy_leg(self.client, venue, symbol, start, end),
        };
        fetch_additional(venue, symbol, market_id, start..end, get)
    }
}

pub(super) fn fetch_additional(
    venue: &str,
    symbol: &str,
    market_id: Option<u64>,
    window: std::ops::Range<i64>,
    mut get: impl FnMut(&str) -> Result<Value>,
) -> Result<Vec<FundingPoint>> {
    if venue == "kraken_perp" {
        // The public endpoint returns the settlement history without a pagination cursor.
        let url = format!(
            "https://futures.kraken.com/derivatives/api/v4/historicalfundingrates?symbol={symbol}"
        );
        return Ok(parse_page(venue, &get(&url)?)?
            .into_iter()
            .filter(|point| window.contains(&point.ts_ms))
            .collect());
    }
    const HOUR: i64 = crate::timeutil::HOUR_MS;
    let mut result = Vec::new();
    let mut cursor = window.start;
    let mut before = window.end;
    let mut after = None;
    let mut offset = 0;
    for page in 1..=500 {
        // Leave room below the 500-row limit even for inclusive endpoints.
        let chunk_end = (cursor
            + if venue == "lighter" {
                499 * HOUR
            } else if matches!(venue, "kucoin_perp" | "woo_perp") {
                3 * DAY_MS
            } else {
                7 * DAY_MS
            })
        .min(window.end);
        let url = match venue {
            "lighter" => {
                let id = market_id.context("missing Lighter market ID")?;
                let start_s = cursor.div_euclid(1000);
                let end_s = (chunk_end - 1).div_euclid(1000);
                let count = (end_s - start_s) / 3600 + 1;
                format!("{LIGHTER_ROOT}/fundings?market_id={id}&resolution=1h&start_timestamp={start_s}&end_timestamp={end_s}&count_back={count}")
            }
                "kucoin_perp" => format!("https://api-futures.kucoin.com/api/v1/contract/funding-rates?symbol={symbol}&from={cursor}&to={}", chunk_end - 1),
            "woo_perp" => format!("https://api.woo.org/v1/public/funding_rate_history?symbol={symbol}&start_t={cursor}&end_t={}&size=100", chunk_end-1),
            "cryptocom_perp" => format!("https://api.crypto.com/exchange/v1/public/get-valuations?instrument_name={symbol}&valuation_type=funding_hist&start_ts={cursor}&end_ts={}&count=300",chunk_end-1),
            "htx_perp" => format!("https://api.hbdm.com/linear-swap-api/v1/swap_historical_funding_rate?contract_code={symbol}&page_index={page}&page_size=50"),
            "mexc_perp" => format!("https://contract.mexc.com/api/v1/contract/funding_rate/history?symbol={symbol}&page_num={page}&page_size=100"),
            "dydx_perp" => {
                let cutoff = date(before - 1)?.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                format!("https://indexer.dydx.trade/v4/historicalFunding/{symbol}?effectiveBeforeOrAt={cutoff}&limit=100")
            }
            "backpack_perp" => format!("https://api.backpack.exchange/api/v1/fundingRates?symbol={symbol}&limit=1000&offset={offset}"),
            "extended_perp" => format!("https://api.starknet.extended.exchange/api/v1/info/{symbol}/funding?startTime={cursor}&endTime={}", chunk_end - 1),
            "bingx_perp" => format!("https://open-api.bingx.com/openApi/swap/v2/quote/fundingRate?symbol={symbol}&startTime={cursor}&endTime={}&limit=1000", chunk_end - 1),
            "deribit_perp" => format!("https://www.deribit.com/api/v2/public/get_funding_rate_history?instrument_name={symbol}&start_timestamp={cursor}&end_timestamp={}", chunk_end - 1),
            "bybit_perp" => format!("https://api.bybit.com/v5/market/funding/history?category=linear&symbol={symbol}&startTime={}&endTime={}&limit=200",window.start,before - 1),
            "okx_perp" => {
                let suffix = after.map_or_else(String::new, |ts| format!("&after={ts}"));
                format!("https://www.okx.com/api/v5/public/funding-rate-history?instId={symbol}&limit=100{suffix}")
            }
            _ => anyhow::bail!("unsupported funding venue {venue}"),
        };
        let events = parse_page(venue, &get(&url)?)
            .with_context(|| format!("{venue} funding page {page}"))?;
        offset += events.len();
        let oldest = events.iter().map(|point| point.ts_ms).min();
        let chunked = matches!(
            venue,
            "lighter"
                | "deribit_perp"
                | "kucoin_perp"
                | "bingx_perp"
                | "extended_perp"
                | "woo_perp"
                | "cryptocom_perp"
        );
        result.extend(events.into_iter().filter(|point| {
            if chunked {
                (cursor..chunk_end).contains(&point.ts_ms)
            } else {
                window.contains(&point.ts_ms)
            }
        }));
        if chunked {
            cursor = chunk_end;
            if cursor == window.end {
                return Ok(result);
            }
        } else {
            let Some(oldest) = oldest else {
                return Ok(result);
            };
            if oldest <= window.start {
                return Ok(result);
            }
            let upper = if matches!(venue, "bybit_perp" | "dydx_perp") {
                Some(before)
            } else {
                after
            };
            ensure!(
                upper.is_none_or(|prev| oldest < prev),
                "{venue} funding pagination did not advance"
            );
            before = oldest;
            after = Some(oldest);
        }
    }
    anyhow::bail!("{venue} funding pagination exceeded 500 pages")
}
