//! Binance USDT spot discovery and base-quantity depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) const ROOT: &str = "https://api.binance.com/api/v3";
pub struct BinanceSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("USDT").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn parse(cfg: &Config, info: &Value, tickers: &Value) -> Result<VenueSnapshot> {
    let listings: BTreeSet<_> = info["symbols"].as_array().context("missing Binance spot symbols")?
        .iter().filter_map(|r| {
            let symbol = r["symbol"].as_str()?;
            let asset = base(symbol)?;
            (r["status"] == "TRADING" && r["isSpotTradingAllowed"] == true
                && r["quoteAsset"] == "USDT" && r["baseAsset"] == asset).then_some(symbol)
        }).collect();
    let rows = tickers.as_array().context("missing Binance spot book tickers")?;
    let id = GlobalVenueId::BinanceSpot;
    Ok(snapshot(id.as_str(), rows.iter().filter_map(|r| {
        let symbol = r["symbol"].as_str()?;
        let asset = base(symbol)?;
        if !listings.contains(symbol) || ["UP","DOWN","BULL","BEAR"].iter().any(|suffix|
            asset.strip_suffix(suffix).is_some_and(|underlying| listings.contains(format!("{underlying}USDT").as_str()))) {
            return None;
        }
        spot_quote(cfg, id, symbol, asset, "USDT", positive(&r["bidPrice"])?, positive(&r["askPrice"])?)
    })))
}

fn book(doc: &Value) -> Result<Book> {
    ensure!(doc.get("code").is_none(), "Binance spot depth request failed");
    normalize_book(&doc["bids"], &doc["asks"], "price", "size", None)
}

impl GlobalVenueAdapter for BinanceSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::BinanceSpot }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let info = client.get_json(&format!("{ROOT}/exchangeInfo?permissions=SPOT"), TIMEOUT)?;
        let tick = client.get_json(&format!("{ROOT}/ticker/bookTicker"), TIMEOUT)?;
        parse(cfg, &info, &tick)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            let limit = depth.clamp(100, 5000);
            book(&client.get_json(&format!("{ROOT}/depth?symbol={symbol}&limit={limit}"), TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn active_spot_only_and_base_unit_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let entries = [("BTC","BTCUSDT","USDT","TRADING"),("ETH","ETHUSDT","USDT","BREAK"),
            ("BTC","BTCUSDC","USDC","TRADING"),("USDC","USDCUSDT","USDT","TRADING"),
            ("BTCUP","BTCUPUSDT","USDT","TRADING"),("CSOPSKHYNIX2L","CSOPSKHYNIX2LUSDT","USDT","TRADING"),
            ("SKHX","SKHXUSDT","USDT","TRADING"),("SKHY","SKHYUSDT","USDT","TRADING")];
        let info = json!({"symbols":entries.map(|(base,symbol,quote,status)| json!({
            "symbol":symbol,"baseAsset":base,"quoteAsset":quote,"status":status,"isSpotTradingAllowed":true
        }))});
        let ticks = json!(entries.map(|(_,symbol,_,_)| json!({"symbol":symbol,"bidPrice":"100","askPrice":"102"})));
        let quotes = parse(&cfg,&info,&ticks)?.quotes;
        assert_eq!(quotes.len(),1);
        assert_eq!(quotes[0].canonical_asset,"BTC");
        assert_eq!(quotes[0].index_price,Some(101.));
        assert_eq!(quotes[0].funding_rate_period,None);
        let b = book(&json!({"bids":[["100","2"]],"asks":[["102","3"]]}))?;
        assert_eq!(b.asks[0].sz_base,3.);
        assert!(book(&json!({"bids":[[103,2]],"asks":[[102,3]]})).is_err());
        Ok(())
    }
}
