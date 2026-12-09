//! BingX public USDT spot quotes and base-unit L2.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;

const ROOT: &str = "https://open-api.bingx.com/openApi/spot/v1";
pub struct BingxSpotAdapter;

fn base(s: &str) -> Option<&str> {
    s.strip_suffix("-USDT").filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

fn parse(cfg: &Config, listings: &Value, ticks: &Value) -> Result<VenueSnapshot> {
    ensure!(listings["code"] == 0 && ticks["code"] == 0, "BingX spot discovery failed");
    let active: BTreeSet<_> = listings["data"]["symbols"].as_array().context("missing BingX spot listings")?.iter()
        .filter(|r| r["status"] == 1 && r["apiStateBuy"] == true && r["apiStateSell"] == true)
        .filter_map(|r| base(r["symbol"].as_str()?)).collect();
    let id = GlobalVenueId::BingxSpot;
    Ok(snapshot(id.as_str(), ticks["data"].as_array().context("missing BingX spot tickers")?.iter().filter_map(|r| {
        let s = r["symbol"].as_str()?;
        let b = base(s)?;
        if !active.contains(b) || ["2L","2S","3L","3S","5L","5S","UP","DOWN"].iter().any(|suffix| b.strip_suffix(suffix).is_some_and(|root| active.contains(root))) { return None; }
        let mut q = spot_quote(cfg,id,s,b,"USDT",positive(&r["bidPrice"])?,positive(&r["askPrice"])?)?;
        q.ts_ms = r["closeTime"].as_i64();
        q.quote_volume_24h = positive(&r["quoteVolume"]);
        Some(q)
    })))
}

fn book(doc: &Value) -> Result<Book> {
    ensure!(doc["code"] == 0, "BingX spot depth request failed");
    let data = &doc["data"];
    normalize_book(&data["bids"], &data["asks"], "price", "size", data["ts"].as_i64())
}

impl GlobalVenueAdapter for BingxSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::BingxSpot }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg,&client.get_json(&format!("{ROOT}/common/symbols"),TIMEOUT)?,&client.get_json(&format!("{ROOT}/ticker/24hr"),TIMEOUT)?)
    }
    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize)->Result<Book> {
        let s=&q.raw_symbol;
        super::fetch_depth(self,q,depth,base(s).is_some(),||book(&client.get_json(&format!("{ROOT}/market/depth?symbol={s}&limit=50"),TIMEOUT)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn filters_listings_and_preserves_base_depth()->Result<()>{
        let cfg=crate::config::load_config(None)?;
        let symbols=["BTC-USDT","BTC3L-USDT","SKHX-USDT","OLD-USDT","BTC-USDC"];
        let listings=json!({"code":0,"data":{"symbols":symbols.map(|s|json!({"symbol":s,"status":if s=="OLD-USDT"{0}else{1},"apiStateBuy":true,"apiStateSell":true}))}});
        let ticks=json!({"code":0,"data":symbols.map(|s|json!({"symbol":s,"bidPrice":100,"askPrice":101}))});
        assert_eq!(parse(&cfg,&listings,&ticks)?.quotes.len(),1);
        let depth=book(&json!({"code":0,"data":{"bids":[[98,2],[99,1]],"asks":[[102,1],[101,3]]}}))?;
        assert_eq!(depth.bids[0].sz_base,1.);
        assert_eq!(depth.asks[0].sz_base,3.);
        assert!(book(&json!({"code":0,"data":{"bids":[[102,1]],"asks":[[101,1]]}})).is_err());
        Ok(())
    }
}
