use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use anyhow::Context;
const ASTER: &str = "https://fapi.asterdex.com";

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
            q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
            Some(q)
        }),
    )
}


fn parse_book(response: &Value) -> Result<Book> {
    normalize_book(&response["bids"], &response["asks"], "px", "sz", response["T"].as_i64())
}

pub struct AsterAdapter;
impl GlobalVenueAdapter for AsterAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::Aster }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let get = |path| client.get_json(&format!("{ASTER}/fapi/v1/{path}"), TIMEOUT);
        Ok(parse_aster_with_funding_info(cfg, &get("premiumIndex")?, &get("ticker/bookTicker")?,
            &get("fundingInfo").unwrap_or(Value::Null)))
    }
    fn fetch_l2_book(&self, client: &PublicClient, quote: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self, quote, depth, safe_symbol(symbol), || {
            let limit = [5,10,20,50,100,500,1000].into_iter().find(|n| *n >= depth)
                .context("unsupported Aster depth")?;
            let response = client.get_json(&format!("{ASTER}/fapi/v1/depth?symbol={symbol}&limit={limit}"),TIMEOUT)?;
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

#[test]
fn filters_bad_quotes() -> Result<()> {
    let cfg = load_config(None)?;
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
    let book = json!({"T":123,"bids":[["100","1"]],"asks":[["101","2"]]});
    assert_eq!(parse_book(&book)?.ts_ms, Some(123));
    assert!(parse_book(&Value::Null).is_err());
    assert!(parse_book(&json!({"bids":[["102","1"]],"asks":[["101","2"]]})).is_err());
    Ok(())
}

}
