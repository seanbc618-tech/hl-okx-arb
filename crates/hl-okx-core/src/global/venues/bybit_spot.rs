//! Bybit USDT spot quotes and base-quantity depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;

const ROOT: &str = "https://api.bybit.com/v5/market";
pub struct BybitSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("USDT").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn result(doc: &Value) -> Result<&Value> {
    ensure!(doc["retCode"] == 0, "Bybit spot request failed: {}", doc["retMsg"]);
    Ok(&doc["result"])
}

fn parse(cfg: &Config, doc: &Value) -> Result<VenueSnapshot> {
    let rows = result(doc)?["list"].as_array().context("missing Bybit spot tickers")?;
    let assets: BTreeSet<_> = rows.iter().filter_map(|r| base(r["symbol"].as_str()?)).collect();
    let id = GlobalVenueId::BybitSpot;
    Ok(snapshot(id.as_str(), rows.iter().filter_map(|r| {
        let symbol = r["symbol"].as_str()?;
        let asset = base(symbol)?;
        if ["UP", "DOWN"].iter().any(|suffix| asset.strip_suffix(suffix).is_some_and(|root| assets.contains(root))) {
            return None;
        }
        let mut q = spot_quote(cfg, id, symbol, asset, "USDT", positive(&r["bid1Price"])?, positive(&r["ask1Price"])?)?;
        q.quote_volume_24h = positive(&r["turnover24h"]);
        q.ts_ms = doc["time"].as_i64();
        Some(q)
    })))
}

fn book(doc: &Value, symbol: &str) -> Result<Book> {
    let r = result(doc)?;
    ensure!(r["s"] == symbol, "unexpected Bybit spot book symbol");
    normalize_book(&r["b"], &r["a"], "price", "size", r["ts"].as_i64())
}

impl GlobalVenueAdapter for BybitSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::BybitSpot }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg, &client.get_json(&format!("{ROOT}/tickers?category=spot"), TIMEOUT)?)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            let limit = depth.clamp(50, 200);
            book(&client.get_json(&format!("{ROOT}/orderbook?category=spot&symbol={symbol}&limit={limit}"), TIMEOUT)?, symbol)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn spot_quotes_filter_wrappers_and_book_sizes_are_base_units() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let symbols = ["BTCUSDT","JUPUSDT","BTCUPUSDT","BTC3LUSDT","SKHXUSDT","SKHYUSDT","CSOPSKHYNIX2LUSDT","SKHYSTOCKUSDT","NCSKSKHYNIX2USDUSDT","ETHUSDC","SOLUSDT"];
        let doc = json!({"retCode":0,"time":100,"result":{"list":symbols.map(|s| json!({"symbol":s,"bid1Price":"100","ask1Price":if s=="SOLUSDT" {"99"}else{"102"}}))}});
        let quotes = parse(&cfg,&doc)?.quotes;
        assert_eq!(quotes.iter().map(|q|q.canonical_asset.as_str()).collect::<Vec<_>>(),["BTC","JUP"]);
        assert_eq!(quotes[0].mark_price,Some(101.));
        assert_eq!(quotes[0].funding_rate_period,None);
        let b = book(&json!({"retCode":0,"result":{"s":"BTCUSDT","b":[["100","2"]],"a":[["102","3"]],"ts":100}}),"BTCUSDT")?;
        assert_eq!(b.asks[0].sz_base,3.);
        assert!(book(&json!({"retCode":0,"result":{"s":"BTCUSDT","b":[[103,2]],"a":[[102,3]]}}),"BTCUSDT").is_err());
        Ok(())
    }
}
