//! Public endpoint fetchers and deterministic response parsers.

use super::{
    canonical_asset_from_cfg, classify_asset, AssetClass, GlobalVenueId, InstrumentKind,
    MarketQuote, VenueSnapshot,
};
use crate::{
    http::PublicClient,
    types::{Book, Level},
    Config,
};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Duration};

const ONDO: &str = "https://api.ondoperps.xyz";
const HL: &str = "https://api.hyperliquid.xyz/info";
const LIGHTER: &str = "https://mainnet.zklighter.elliot.ai";
const PARADEX: &str = "https://api.prod.paradex.trade";
const ASTER: &str = "https://fapi.asterdex.com";
const OSTIUM: &str = "https://metadata-backend.ostium.io";
const TIMEOUT: Duration = Duration::from_secs(15);

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

// serde_json object keys return Null for missing fields. Array access uses get.
fn item(value: &Value, index: usize) -> &Value {
    value.get(index).unwrap_or(&Value::Null)
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|x| x.is_finite())
}

fn positive(value: &Value) -> Option<f64> {
    number(value).filter(|x| *x > 0.0)
}

fn decimal_bps(value: &Value) -> Option<f64> {
    number(value)
        .map(|x| x * 10_000.0)
        .filter(|x| x.is_finite())
}

fn safe_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

fn quote(
    cfg: &Config,
    id: GlobalVenueId,
    venue: &str,
    raw: &str,
    currency: &str,
    kind: InstrumentKind,
    bid: f64,
    ask: f64,
) -> Option<MarketQuote> {
    if !safe_symbol(currency) || !(bid.is_finite() && ask.is_finite() && bid > 0.0 && ask >= bid) {
        return None;
    }
    let asset = canonical_asset_from_cfg(raw, venue, cfg)?;
    Some(MarketQuote {
        venue_id: id,
        venue: venue.into(),
        raw_symbol: raw.into(),
        canonical_asset: asset.clone(),
        quote_currency: currency.to_ascii_uppercase(),
        asset_class: classify_asset(&asset),
        instrument_kind: kind,
        bid,
        ask,
        executable_top: kind != InstrumentKind::Oracle,
        mark_price: None,
        index_price: None,
        funding_rate_period: None,
        funding_interval_hours: None,
        maker_bps: None,
        taker_bps: None,
        market_id: None,
        market_open: None,
        has_l2_book: kind != InstrumentKind::Oracle,
        ts_ms: None,
        quote_volume_24h: None,
        open_interest: None,
    })
}

fn snapshot(venue: &str, quotes: impl Iterator<Item = MarketQuote>) -> VenueSnapshot {
    VenueSnapshot {
        venue: venue.into(),
        quotes: quotes.collect(),
    }
}

/// Parse Ondo market metadata and either the perp contracts or spot ticker response.
pub fn parse_ondo(cfg: &Config, perpetual: bool, markets: &Value, ticker: &Value) -> VenueSnapshot {
    let id = if perpetual {
        GlobalVenueId::OndoPerp
    } else {
        GlobalVenueId::OndoSpot
    };
    let venue = id.as_str();
    let quotes = (markets["success"] == true && ticker["success"] == true)
        .then_some(rows(&ticker["result"]))
        .into_iter()
        .flatten();
    let section = if perpetual { "perps" } else { "spot" };
    let metadata: BTreeMap<_, _> = rows(&markets["result"][section]["tradingPairs"])
        .iter()
        .filter_map(|row| Some((row["market"].as_str()?, row)))
        .collect();
    snapshot(
        venue,
        quotes.filter_map(|row| {
            let raw = row["market"].as_str()?;
            let meta = metadata.get(raw)?;
            if row["disabled"] == true
                || meta["disabled"] == true
                || meta["tradingState"]
                    .as_str()
                    .is_some_and(|s| s != "TRADING")
            {
                return None;
            }
            let base = row["baseCurrency"]
                .as_str()
                .or_else(|| meta["pair"]["base"].as_str())?;
            let base = canonical_asset_from_cfg(base, venue, cfg)?;
            let kind = if perpetual {
                InstrumentKind::Perpetual
            } else {
                InstrumentKind::Spot
            };
            let mut q = quote(
                cfg,
                id,
                venue,
                raw,
                row["quoteCurrency"]
                    .as_str()
                    .or_else(|| meta["pair"]["quote"].as_str())?,
                kind,
                positive(&row["bid"])?,
                positive(&row["ask"])?,
            )?;
            if base != q.canonical_asset {
                return None;
            }
            for tag in rows(&meta["tags"]).iter().filter_map(Value::as_str) {
                q.asset_class = match tag.to_ascii_lowercase().as_str() {
                    "etf" => AssetClass::Etf,
                    "stock" | "stocks" | "equity" => AssetClass::Equity,
                    "commodity" | "commodities" => AssetClass::Commodity,
                    "crypto" => AssetClass::Crypto,
                    _ => continue,
                };
                break;
            }
            q.maker_bps = decimal_bps(&meta["makerFee"]);
            q.taker_bps = decimal_bps(&meta["takerFee"]);
            q.mark_price = positive(&row["markPrice"]);
            q.index_price = positive(&row["indexPrice"]);
            q.quote_volume_24h = number(
                &row[if perpetual {
                    "usdVolume"
                } else {
                    "quoteVolume"
                }],
            );
            q.open_interest = number(&row["openInterestUsd"]);
            if perpetual {
                q.funding_rate_period = number(&row["fundingRate"]);
                q.funding_interval_hours = positive(&meta["fundingIntervalDivisions"])
                    .map(|n| 8.0 / n)
                    .filter(|n| n.is_finite());
            }
            Some(q)
        }),
    )
}

/// Parse one HIP-3 builder's aligned universe and asset contexts.
pub fn parse_hl_hip3(cfg: &Config, dex: &str, response: &Value) -> VenueSnapshot {
    let venue = format!("hl_hip3_{dex}");
    let universe = rows(&item(response, 0)["universe"]);
    let contexts = rows(item(response, 1));
    let aligned = universe.len() == contexts.len() && !dex.is_empty() && safe_symbol(dex);
    snapshot(
        &venue,
        aligned
            .then_some(universe)
            .into_iter()
            .flatten()
            .zip(contexts)
            .filter_map(|(market, ctx)| {
                let raw = market["name"].as_str()?;
                if raw.split_once(':')?.0 != dex || market["isDelisted"] == true {
                    return None;
                }
                let (bid, ask) = if ctx["impactPxs"].is_null() {
                    let mid = positive(&ctx["midPx"])?;
                    (mid, mid)
                } else {
                    (
                        positive(item(&ctx["impactPxs"], 0))?,
                        positive(item(&ctx["impactPxs"], 1))?,
                    )
                };
                let mut q = quote(
                    cfg,
                    GlobalVenueId::HlHip3,
                    &venue,
                    raw,
                    "USD",
                    InstrumentKind::Perpetual,
                    bid,
                    ask,
                )?;
                q.executable_top = false;
                q.maker_bps = Some(1.5);
                q.taker_bps = Some(4.5);
                q.funding_rate_period = number(&ctx["funding"]);
                q.funding_interval_hours = Some(1.0);
                q.index_price = positive(&ctx["oraclePx"]);
                q.mark_price = positive(&ctx["markPx"]);
                q.quote_volume_24h = number(&ctx["dayNtlVlm"]);
                q.open_interest = number(&ctx["openInterest"]);
                Some(q)
            }),
    )
}

fn lighter_markets<'a>(
    cfg: &'a Config,
    details: &'a Value,
) -> impl Iterator<Item = (u64, &'a Value)> + 'a {
    (details["code"] == 200)
        .then_some(rows(&details["order_book_details"]))
        .into_iter()
        .flatten()
        .filter_map(move |row| {
            if row["status"] != "active"
                || !matches!(row["market_type"].as_str(), Some("perp" | "spot"))
            {
                return None;
            }
            canonical_asset_from_cfg(row["symbol"].as_str()?, "lighter", cfg)?;
            Some((row["market_id"].as_u64()?, row))
        })
}

/// Join active Lighter instruments to public depth and native hourly funding.
pub fn parse_lighter(
    cfg: &Config,
    details: &Value,
    rates: &Value,
    books: &BTreeMap<u64, Book>,
) -> VenueSnapshot {
    let id = GlobalVenueId::Lighter;
    let venue = id.as_str();
    let funding: BTreeMap<_, _> = (rates["code"] == 200)
        .then_some(rows(&rates["funding_rates"]))
        .into_iter()
        .flatten()
        .filter(|r| r["exchange"] == venue)
        .filter_map(|r| Some((r["market_id"].as_u64()?, r)))
        .collect();
    snapshot(
        venue,
        lighter_markets(cfg, details).filter_map(|(market_id, row)| {
            let raw = row["symbol"].as_str()?;
            let (raw, currency) = raw.split_once('/').unwrap_or((raw, "USDC"));
            let book = books.get(&market_id);
            let top = book.and_then(|book| book.bid().zip(book.ask()));
            let (bid, ask) = if let Some(top) = top {
                top
            } else {
                let reference =
                    positive(&row["mark_price"]).or_else(|| positive(&row["last_trade_price"]))?;
                (reference, reference)
            };
            let kind = if row["market_type"] == "spot" {
                InstrumentKind::Spot
            } else {
                InstrumentKind::Perpetual
            };
            // Check the full symbol before extracting a spot base, including the quote leg.
            canonical_asset_from_cfg(row["symbol"].as_str()?, venue, cfg)?;
            let mut q = quote(
                cfg,
                id,
                venue,
                row["symbol"].as_str()?,
                currency,
                kind,
                bid,
                ask,
            )?;
            q.market_id = Some(market_id);
            q.ts_ms = book.and_then(|book| book.ts_ms);
            q.executable_top = top.is_some();
            q.mark_price = positive(&row["mark_price"]);
            q.index_price = positive(&row["index_price"]);
            q.quote_volume_24h = number(&row["daily_quote_token_volume"]);
            q.open_interest = number(&row["open_interest"]);
            // A zero fee is unambiguous across percentage and decimal representations.
            q.maker_bps = number(&row["maker_fee"]).filter(|n| *n == 0.0);
            q.taker_bps = number(&row["taker_fee"]).filter(|n| *n == 0.0);
            if kind == InstrumentKind::Perpetual {
                q.funding_rate_period = funding
                    .get(&market_id)
                    .filter(|rate| rate["symbol"] == raw)
                    .and_then(|rate| number(&rate["rate"]));
                q.funding_interval_hours = Some(1.0);
            }
            Some(q)
        }),
    )
}

/// Parse Paradex summaries using the retail zero-fee tier and the published 8h funding rate.
pub fn parse_paradex(cfg: &Config, response: &Value) -> VenueSnapshot {
    let id = GlobalVenueId::Paradex;
    let venue = id.as_str();
    snapshot(
        venue,
        rows(&response["results"]).iter().filter_map(|row| {
            let raw = row["symbol"].as_str()?;
            let (_, denom) = raw.strip_suffix("-PERP")?.rsplit_once('-')?;
            let mut q = quote(
                cfg,
                id,
                venue,
                raw,
                denom,
                InstrumentKind::Perpetual,
                positive(&row["bid"])?,
                positive(&row["ask"])?,
            )?;
            q.mark_price = positive(&row["mark_price"]);
            q.index_price = positive(&row["underlying_price"]);
            q.funding_rate_period = number(&row["funding_rate"]);
            q.funding_interval_hours = positive(&row["funding_interval_minutes"])
                .map(|minutes| minutes / 60.0)
                .filter(|hours| *hours > 0.0)
                .or_else(|| positive(&row["funding_period_hours"]))
                .or(Some(8.0));
            q.taker_bps = Some(0.0);
            q.quote_volume_24h = number(&row["volume_24h"]);
            q.open_interest = number(&row["open_interest"]);
            Some(q)
        }),
    )
}

/// Join Aster top-of-book quotes and premium indices by symbol.
pub fn parse_aster(cfg: &Config, premium: &Value, ticker: &Value) -> VenueSnapshot {
    parse_aster_with_funding_info(cfg, premium, ticker, &Value::Null)
}

/// Join Aster quotes with per-symbol funding rates and published settlement periods.
pub fn parse_aster_with_funding_info(
    cfg: &Config,
    premium: &Value,
    ticker: &Value,
    funding_info: &Value,
) -> VenueSnapshot {
    let intervals: BTreeMap<_, _> = rows(funding_info)
        .iter()
        .filter_map(|row| {
            Some((
                row["symbol"].as_str()?,
                positive(&row["fundingIntervalHours"])?,
            ))
        })
        .collect();
    let id = GlobalVenueId::Aster;
    let venue = id.as_str();
    let indices: BTreeMap<_, _> = rows(premium)
        .iter()
        .filter_map(|row| Some((row["symbol"].as_str()?, row)))
        .collect();
    snapshot(
        venue,
        rows(ticker).iter().filter_map(|row| {
            let raw = row["symbol"].as_str()?;
            let currency = ["USDT", "USDC", "USD"]
                .into_iter()
                .find(|suffix| raw.ends_with(suffix))?;
            let mut q = quote(
                cfg,
                id,
                venue,
                raw,
                currency,
                InstrumentKind::Perpetual,
                positive(&row["bidPrice"])?,
                positive(&row["askPrice"])?,
            )?;
            if let Some(index) = indices.get(raw) {
                q.mark_price = positive(&index["markPrice"]);
                q.index_price = positive(&index["indexPrice"]);
                q.funding_rate_period = number(&index["lastFundingRate"]);
            }
            q.ts_ms = row["time"].as_i64();
            q.funding_interval_hours = intervals.get(raw).copied();
            q.taker_bps = Some(4.0);
            Some(q)
        }),
    )
}

/// Parse Ostium oracle quotes, including closed-market quotes with explicit status.
pub fn parse_ostium(cfg: &Config, response: &Value) -> VenueSnapshot {
    let id = GlobalVenueId::Ostium;
    let venue = id.as_str();
    snapshot(
        venue,
        rows(response).iter().filter_map(|row| {
            let base = row["from"].as_str()?;
            let denom = row["to"].as_str()?;
            let raw = format!("{base}/{denom}");
            let mut q = quote(
                cfg,
                id,
                venue,
                &raw,
                denom,
                InstrumentKind::Oracle,
                positive(&row["bid"])?,
                positive(&row["ask"])?,
            )?;
            q.index_price = positive(&row["mid"]);
            q.taker_bps = Some(4.0);
            q.market_open = row["isMarketOpen"]
                .as_bool()
                .zip(row["isDayTradingClosed"].as_bool())
                .map(|(open, closed)| open && !closed);
            q.ts_ms = row["timestampSeconds"]
                .as_i64()
                .and_then(|ts| ts.checked_mul(1000));
            Some(q)
        }),
    )
}

fn parse_levels(rows: &[Value], px: &str, size: &str, descending: bool) -> Result<Vec<Level>> {
    let mut levels: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let (price, size) = if row.is_array() {
                (item(row, 0), item(row, 1))
            } else {
                (&row[px], &row[size])
            };
            Some(Level {
                px: positive(price)?,
                sz_base: positive(size)?,
            })
        })
        .collect();
    levels.sort_by(|a, b| {
        if descending {
            b.px.total_cmp(&a.px)
        } else {
            a.px.total_cmp(&b.px)
        }
    });
    let mut grouped: Vec<Level> = Vec::with_capacity(levels.len());
    for level in levels {
        if let Some(last) = grouped.last_mut().filter(|last| last.px == level.px) {
            last.sz_base += level.sz_base;
            ensure!(last.sz_base.is_finite(), "invalid aggregate level size");
        } else {
            grouped.push(level);
        }
    }
    Ok(grouped)
}

/// Normalize and validate public depth for a specific requested instrument.
pub fn parse_venue_l2_book(id: GlobalVenueId, symbol: &str, response: &Value) -> Result<Book> {
    ensure!(
        super::canonical_asset(symbol, id.as_str()).is_some(),
        "invalid or blacklisted book symbol"
    );
    let (bid_rows, ask_rows, px, size, ts_ms) = match id {
        GlobalVenueId::OndoPerp | GlobalVenueId::OndoSpot => {
            let book = &response["result"];
            ensure!(
                response["success"] == true && book["market"] == symbol,
                "invalid Ondo book identity"
            );
            let ts = book["time"]
                .as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp_millis());
            (&book["bids"], &book["asks"], "px", "sz", ts)
        }
        GlobalVenueId::HlHip3 => {
            ensure!(response["coin"] == symbol, "invalid HIP-3 book identity");
            (
                item(&response["levels"], 0),
                item(&response["levels"], 1),
                "px",
                "sz",
                response["time"].as_i64(),
            )
        }
        GlobalVenueId::Lighter => {
            ensure!(response["code"] == 200, "Lighter depth request failed");
            (
                &response["bids"],
                &response["asks"],
                "price",
                "remaining_base_amount",
                None,
            )
        }
        GlobalVenueId::Paradex => {
            ensure!(
                response["market"] == symbol,
                "invalid Paradex book identity"
            );
            (
                &response["bids"],
                &response["asks"],
                "px",
                "sz",
                response["last_updated_at"].as_i64(),
            )
        }
        GlobalVenueId::Aster => (
            &response["bids"],
            &response["asks"],
            "px",
            "sz",
            response["T"].as_i64(),
        ),
        GlobalVenueId::Ostium => bail!("Ostium only publishes oracle quotes"),
    };
    let bids = parse_levels(rows(bid_rows), px, size, true)?;
    let asks = parse_levels(rows(ask_rows), px, size, false)?;
    ensure!(
        bids.first()
            .zip(asks.first())
            .is_some_and(|(bid, ask)| bid.px <= ask.px),
        "empty or crossed L2 book"
    );
    Ok(Book {
        bids,
        asks,
        ts_ms,
        request_sent_ms: None,
    })
}

fn lighter_book(http: &PublicClient, id: u64, depth: usize) -> Result<Value> {
    http.get_json(
        &format!("{LIGHTER}/api/v1/orderBookOrders?market_id={id}&limit={depth}"),
        TIMEOUT,
    )
}

/// Fetch one venue snapshot. HIP-3 uses the xyz builder when no dex is supplied.
pub fn fetch_venue_snapshot(
    http: &PublicClient,
    cfg: &Config,
    id: GlobalVenueId,
    dex: Option<&str>,
) -> Result<VenueSnapshot> {
    let get = |url: &str| http.get_json(url, TIMEOUT);
    Ok(match id {
        GlobalVenueId::OndoPerp | GlobalVenueId::OndoSpot => {
            let perp = id == GlobalVenueId::OndoPerp;
            let path = if perp {
                "/v1/perps/contracts"
            } else {
                "/v1/spot/ticker"
            };
            parse_ondo(
                cfg,
                perp,
                &get(&format!("{ONDO}/v1/markets"))?,
                &get(&format!("{ONDO}{path}"))?,
            )
        }
        GlobalVenueId::HlHip3 => {
            let dex = dex.unwrap_or("xyz");
            ensure!(
                !dex.is_empty() && dex.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid HIP-3 dex"
            );
            let response =
                http.post_json(HL, &json!({"type":"metaAndAssetCtxs","dex":dex}), TIMEOUT)?;
            parse_hl_hip3(cfg, dex, &response)
        }
        GlobalVenueId::Lighter => {
            let details = get(&format!("{LIGHTER}/api/v1/orderBookDetails"))?;
            let rates = get(&format!("{LIGHTER}/api/v1/funding-rates"))?;
            // Discovery uses the public mark. REST depth is reserved for selected markets.
            parse_lighter(cfg, &details, &rates, &BTreeMap::new())
        }
        GlobalVenueId::Paradex => parse_paradex(
            cfg,
            &get(&format!("{PARADEX}/v1/markets/summary?market=ALL"))?,
        ),
        GlobalVenueId::Aster => parse_aster_with_funding_info(
            cfg,
            &get(&format!("{ASTER}/fapi/v1/premiumIndex"))?,
            &get(&format!("{ASTER}/fapi/v1/ticker/bookTicker"))?,
            &get(&format!("{ASTER}/fapi/v1/fundingInfo")).unwrap_or(Value::Null),
        ),
        GlobalVenueId::Ostium => {
            parse_ostium(cfg, &get(&format!("{OSTIUM}/PricePublish/latest-prices"))?)
        }
    })
}

/// Fetch public L2 depth. Input quotes normally come from the configured snapshot parser.
pub fn fetch_venue_l2_book(http: &PublicClient, quote: &MarketQuote, depth: usize) -> Result<Book> {
    ensure!(depth > 0, "depth must be positive");
    let id = quote.venue_id;
    ensure!(
        quote.has_l2_book && id != GlobalVenueId::Ostium,
        "venue has no public L2 book"
    );
    let symbol = &quote.raw_symbol;
    ensure!(
        (safe_symbol(symbol) || id == GlobalVenueId::Lighter)
            && super::canonical_asset(symbol, &quote.venue).as_deref()
                == Some(&quote.canonical_asset),
        "invalid or blacklisted book symbol"
    );
    let requested_at = Utc::now().timestamp_millis();
    let get = |url: &str| http.get_json(url, TIMEOUT);
    let response = match id {
        GlobalVenueId::OndoPerp | GlobalVenueId::OndoSpot => {
            let section = if id == GlobalVenueId::OndoPerp {
                "perps"
            } else {
                "spot"
            };
            get(&format!(
                "{ONDO}/v1/{section}/depth?market={symbol}&depth={depth}"
            ))?
        }
        GlobalVenueId::HlHip3 => {
            http.post_json(HL, &json!({"type":"l2Book","coin":symbol}), TIMEOUT)?
        }
        GlobalVenueId::Lighter => lighter_book(
            http,
            quote.market_id.context("missing Lighter market id")?,
            depth,
        )?,
        GlobalVenueId::Paradex => get(&format!("{PARADEX}/v1/orderbook/{symbol}?depth={depth}"))?,
        GlobalVenueId::Aster => {
            let limit = [5, 10, 20, 50, 100, 500, 1000]
                .into_iter()
                .find(|n| *n >= depth)
                .context("unsupported Aster depth")?;
            get(&format!(
                "{ASTER}/fapi/v1/depth?symbol={symbol}&limit={limit}"
            ))?
        }
        GlobalVenueId::Ostium => bail!("Ostium only publishes oracle quotes"),
    };
    let mut book = parse_venue_l2_book(id, symbol, &response)?;
    book.request_sent_ms = Some(requested_at);
    book.bids.truncate(depth);
    book.asks.truncate(depth);
    Ok(book)
}

#[derive(Debug, Serialize)]
pub struct VwapFill {
    pub average_price: f64,
    pub base_quantity: f64,
    pub notional_usd: f64,
}

/// Fill a USD notional across ordered levels with USD-denominated prices.
/// Convert native quote prices to USD before calling if needed.
pub fn vwap_fill_price(levels: &[Level], notional_usd: f64) -> Option<VwapFill> {
    if !notional_usd.is_finite() || notional_usd <= 0.0 {
        return None;
    }
    let mut remaining = notional_usd;
    let mut base_quantity = 0.0;
    for level in levels {
        if !level.px.is_finite()
            || !level.sz_base.is_finite()
            || level.px <= 0.0
            || level.sz_base <= 0.0
        {
            return None;
        }
        let available = level.px * level.sz_base;
        let fill = remaining.min(available);
        base_quantity += fill / level.px;
        if fill == remaining {
            let average_price = notional_usd / base_quantity;
            return (average_price > 0.0 && average_price.is_finite()).then_some(VwapFill {
                average_price,
                base_quantity,
                notional_usd,
            });
        }
        remaining -= fill;
    }
    None
}
