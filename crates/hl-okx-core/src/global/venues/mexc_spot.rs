//! Public MEXC USDT spot quotes and base-unit depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const ROOT: &str = "https://api.mexc.com/api/v3";
pub struct MexcSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("USDT").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
}

fn parse(cfg: &Config, info: &Value, ticks: &Value) -> Result<VenueSnapshot> {
    let active: BTreeMap<_, _> = info["symbols"].as_array().context("missing MEXC spot products")?.iter().filter_map(|r| {
        let symbol = r["symbol"].as_str()?;
        let asset = base(symbol)?;
        (r["status"] == "1" && r["isSpotTradingAllowed"] == true && r["quoteAsset"] == "USDT"
            && r["baseAsset"] == asset).then_some((symbol,asset))
    }).collect();
    let assets: BTreeSet<_> = active.values().copied().collect();
    let id = GlobalVenueId::MexcSpot;
    let quotes = ticks.as_array().context("missing MEXC spot BBOs")?.iter().filter_map(|r| {
        let symbol = r["symbol"].as_str()?;
        let asset = *active.get(symbol)?;
        if ["UP","DOWN"].iter().any(|suffix| asset.strip_suffix(suffix).is_some_and(|root| assets.contains(root))) {
            return None;
        }
        spot_quote(cfg,id,symbol,asset,"USDT",positive(&r["bidPrice"])?,positive(&r["askPrice"])?)
    });
    Ok(snapshot(id.as_str(),quotes))
}

fn book(doc: &Value) -> Result<Book> {
    normalize_book(&doc["bids"],&doc["asks"],"price","size",doc["timestamp"].as_i64())
}

impl GlobalVenueAdapter for MexcSpotAdapter {
    fn id(&self) -> GlobalVenueId {GlobalVenueId::MexcSpot}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient) -> Result<VenueSnapshot> {
        let info = client.get_json(&format!("{ROOT}/exchangeInfo"),TIMEOUT)?;
        let ticks = client.get_json(&format!("{ROOT}/ticker/bookTicker"),TIMEOUT)?;
        parse(cfg,&info,&ticks)
    }
    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self,q,depth,base(symbol).is_some(),|| {
            book(&client.get_json(&format!("{ROOT}/depth?symbol={symbol}&limit=100"),TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn joins_active_usdt_and_rejects_wrappers_and_crossed_books() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let assets = ["BTC","BTC3L","BTCUP","SKHYSTOCK","SKHX","NCSKSKHYNIX2USD","CSOPSKHYNIX2L","HALT","DISABLED","CROSS"];
        let info = json!({"symbols":assets.map(|asset|json!({"symbol":format!("{asset}USDT"),"baseAsset":asset,
            "quoteAsset":"USDT","status":if asset=="HALT" {"0"} else {"1"},"isSpotTradingAllowed":asset!="DISABLED"}))});
        let ticks = json!(assets.map(|asset|json!({"symbol":format!("{asset}USDT"),"bidPrice":"100","askPrice":if asset=="CROSS" {"99"} else {"101"}})));
        let quotes = parse(&cfg,&info,&ticks)?.quotes;
        assert_eq!(quotes.len(),1);
        assert_eq!(quotes[0].quote_currency,"USDT");
        assert_eq!(quotes[0].taker_bps,Some(5.));
        assert_eq!(book(&json!({"bids":[["100","2"]],"asks":[["101","3"]]}))?.asks[0].sz_base,3.);
        assert!(book(&json!({"bids":[["102","2"]],"asks":[["101","3"]]})).is_err());
        Ok(())
    }
}
