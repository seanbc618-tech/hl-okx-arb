//! KuCoin USDT spot quotes and base-quantity depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;

const ROOT: &str = "https://api.kucoin.com/api/v1/market";
pub struct KucoinSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("-USDT").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}


fn data(doc: &Value) -> Result<&Value> {
    ensure!(doc["code"] == "200000", "KuCoin spot request failed: {}", doc["code"]);
    Ok(&doc["data"])
}

fn parse(cfg: &Config, doc: &Value) -> Result<VenueSnapshot> {
    data(doc)?;
    let rows = doc["data"]["ticker"].as_array().context("missing KuCoin spot tickers")?;
    let assets: BTreeSet<_> = rows.iter().filter_map(|r| base(r["symbol"].as_str()?)).collect();
    let id = GlobalVenueId::KucoinSpot;
    Ok(snapshot(id.as_str(), rows.iter().filter_map(|r| {
        let symbol = r["symbol"].as_str()?;
        let asset = base(symbol)?;
        if ["3L", "3S", "2L", "2S", "UP", "DOWN"].iter()
            .any(|suffix| asset.strip_suffix(suffix).is_some_and(|root| assets.contains(root))) {
            return None;
        }
        let mut q = spot_quote(cfg, id, symbol, asset, "USDT", positive(&r["buy"])?, positive(&r["sell"])?)?;
        q.quote_volume_24h = positive(&r["volValue"]);
        q.ts_ms = doc["data"]["time"].as_i64();
        Some(q)
    })))
}

fn book(doc: &Value) -> Result<Book> {
    let data = data(doc)?;
    normalize_book(&data["bids"], &data["asks"], "price", "size", data["time"].as_i64())
}

impl GlobalVenueAdapter for KucoinSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::KucoinSpot }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg, &client.get_json(&format!("{ROOT}/allTickers"), TIMEOUT)?)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            book(&client.get_json(&format!("{ROOT}/orderbook/level2_100?symbol={symbol}"), TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters_wrappers_and_validates_base_quantity_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let rows = ["BTC", "BTC3L", "BTCDOWN", "SKHX", "SKHY", "NCSKSKHYNIX2USD", "CSOPSKHYNIX2L", "SOL"]
            .map(|asset| json!({"symbol":format!("{asset}-USDT"),"buy":"100",
                "sell":if asset == "SOL" { "100" } else { "102" }, "volValue":"20","ts":"123"}));
        let doc = json!({"code":"200000","data":{"time":123,"ticker":rows}});
        let quotes = parse(&cfg, &doc)?.quotes;
        assert_eq!(quotes.len(), 1);
        assert_eq!(quotes[0].canonical_asset, "BTC");
        assert_eq!(quotes[0].quote_volume_24h, Some(20.));
        assert_eq!(quotes[0].ts_ms, Some(123));
        assert_eq!(quotes[0].funding_rate_period, None);
        let b = book(&json!({"code":"200000","data":{"bids":[["100","2"]],"asks":[["102","3"]]}}))?;
        assert_eq!(b.asks[0].sz_base, 3.);
        assert!(book(&json!({"code":"200000","data":{"bids":[[104,2]],"asks":[[102,3]]}})).is_err());
        assert!(parse(&cfg, &json!({"code":"failed"})).is_err());
        Ok(())
    }
}
