use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Result};
use serde_json::Value;
use crate::global::canonical_asset_from_cfg;
use std::collections::BTreeMap;
use anyhow::Context;
const LIGHTER: &str = "https://mainnet.zklighter.elliot.ai";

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

/// The public funding-rates endpoint publishes 8-hour-normalized decimal rates across venues.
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
                q.funding_interval_hours = Some(8.0);
            }
            Some(q)
        }),
    )
}


fn parse_book(response: &Value) -> Result<Book> {
    ensure!(response["code"] == 200, "Lighter depth request failed");
    normalize_book(&response["bids"], &response["asks"], "price", "remaining_base_amount", None)
}

pub struct LighterAdapter;
impl GlobalVenueAdapter for LighterAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::Lighter }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let details = client.get_json(&format!("{LIGHTER}/api/v1/orderBookDetails"), TIMEOUT)?;
        let rates = client.get_json(&format!("{LIGHTER}/api/v1/funding-rates"), TIMEOUT)?;
        // REST depth is reserved for selected markets.
        Ok(parse_lighter(cfg, &details, &rates, &BTreeMap::new()))
    }
    fn fetch_l2_book(&self, client: &PublicClient, quote: &MarketQuote, depth: usize) -> Result<Book> {
        super::fetch_depth(self, quote, depth, true, || {
            let id = quote.market_id.context("missing Lighter market id")?;
            let response = client.get_json(&format!("{LIGHTER}/api/v1/orderBookOrders?market_id={id}&limit={depth}"), TIMEOUT)?;
            parse_book(&response)
        })
    }
}

#[cfg(test)]
mod tests {
use super::*;
use crate::config::load_config;
use serde_json::json;
#[test]
fn lighter_aggregates_resting_orders_and_uses_own_funding() -> Result<()> {
    let cfg = load_config(None)?;
    let depth = json!({"code":200,"bids":[{"price":"99","remaining_base_amount":"1"},{"price":"100","remaining_base_amount":"2"},{"price":"100","remaining_base_amount":"3"}],"asks":[{"price":"102","remaining_base_amount":"4"},{"price":"101","remaining_base_amount":"5"}]});
    let book = parse_book(&depth)?;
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
    assert_eq!(out.quotes[0].funding_interval_hours, Some(8.0));
    assert_eq!(crate::global::scoring::hourly(&out.quotes[0]), Some(0.0001 / 8.0));
    Ok(())
}

#[test]
fn live_mark_fallback() -> Result<()> {
    let cfg = load_config(None)?;
    let details = json!({"code":200,"order_book_details":[{"symbol":"EURUSD","market_id":96,
        "market_type":"perp","status":"active","mark_price":"1.08706","index_price":"1.08651",
        "last_trade_price":1.08696,"taker_fee":"0.0000"}]});
    let out = parse_lighter(&cfg, &details, &Value::Null, &BTreeMap::new());
    let q = &out.quotes[0];
    assert_eq!((q.bid, q.ask), (1.08706, 1.08706));
    assert!(!q.executable_top);
    assert!(q.has_l2_book);
    Ok(())
}

}
