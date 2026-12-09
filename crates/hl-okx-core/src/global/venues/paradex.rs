use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Result};
use serde_json::Value;
const PARADEX: &str = "https://api.prod.paradex.trade";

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
            q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
            q.quote_volume_24h = number(&row["volume_24h"]);
            q.open_interest = number(&row["open_interest"]);
            Some(q)
        }),
    )
}


fn parse_book(symbol: &str, response: &Value) -> Result<Book> {
    ensure!(response["market"] == symbol, "invalid Paradex book identity");
    normalize_book(&response["bids"], &response["asks"], "px", "sz", response["last_updated_at"].as_i64())
}

pub struct ParadexAdapter;
impl GlobalVenueAdapter for ParadexAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::Paradex }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let response = client.get_json(&format!("{PARADEX}/v1/markets/summary?market=ALL"), TIMEOUT)?;
        Ok(parse_paradex(cfg, &response))
    }
    fn fetch_l2_book(&self, client: &PublicClient, quote: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self, quote, depth, safe_symbol(symbol), || {
            let response = client.get_json(&format!("{PARADEX}/v1/orderbook/{symbol}?depth={depth}"), TIMEOUT)?;
            parse_book(symbol, &response)
        })
    }
}

#[cfg(test)]
mod tests {
use super::*;
use crate::config::load_config;
use serde_json::json;
#[test]
fn filters_bad_quotes() -> Result<()> {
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
    let book = json!({"market":"NVDA-USD-PERP","last_updated_at":123,"bids":[["100","1"]],"asks":[["101","2"]]});
    assert_eq!(parse_book("NVDA-USD-PERP", &book)?.ts_ms, Some(123));
    assert!(parse_book("NVDA-USD-PERP", &Value::Null).is_err());
    Ok(())
}
#[test]
fn live_published_funding_minutes() -> Result<()> {
    let cfg = load_config(None)?;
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

}
