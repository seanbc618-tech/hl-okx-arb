//! Poloniex public USDT spot quotes and base-unit depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;

const ROOT: &str = "https://api.poloniex.com";
pub struct PoloniexSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("_USDT").filter(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

fn parse(cfg: &Config, listings: &Value, ticks: &Value) -> Result<VenueSnapshot> {
    
    let active: BTreeSet<_> = listings.as_array().context("missing Poloniex listings")?.iter()
        .filter(|row| row["state"] == "NORMAL")
        .filter_map(|r| base(r["symbol"].as_str()?))
        .map(str::to_ascii_uppercase)
        .collect();
    let id = GlobalVenueId::PoloniexSpot;
    Ok(snapshot(id.as_str(), ticks.as_array().context("missing Poloniex tickers")?.iter().filter_map(|r| {
        let raw = r["symbol"].as_str()?;
        let b = base(raw)?.to_ascii_uppercase();
        if !active.contains(&b) || ["2L","2S","3L","3S","5L","5S","UP","DOWN"].iter().any(|suffix| b.strip_suffix(suffix).is_some_and(|root| active.contains(root))) {
            return None;
        }
        let mut q = spot_quote(cfg,id,raw,&b,"USDT",positive(&r["bid"])?,positive(&r["ask"])?)?;
        q.ts_ms = r["ts"].as_i64();
        q.quote_volume_24h = positive(&r["amount"]);
        Some(q)
    })))
}

fn book(doc: &Value, _symbol: &str) -> Result<Book> {
    let levels = |side: &str| -> Result<Value> {
        let values = doc[side].as_array().context("missing Poloniex book side")?;
        let (chunks, remainder) = values.as_chunks::<2>();
        ensure!(remainder.is_empty(), "invalid Poloniex book level");
        Ok(Value::Array(chunks.iter().map(|level| Value::Array(level.to_vec())).collect()))
    };
    normalize_book(&levels("bids")?, &levels("asks")?, "price", "size", doc["time"].as_i64())
}

fn depth_limit(depth: usize) -> usize {
    [5, 10, 20, 50, 100].into_iter().find(|limit| *limit >= depth).unwrap_or(100)
}

impl GlobalVenueAdapter for PoloniexSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::PoloniexSpot }

    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg, &client.get_json(&format!("{ROOT}/markets"),TIMEOUT)?, &client.get_json(&format!("{ROOT}/markets/ticker24h"),TIMEOUT)?)
    }

    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize)->Result<Book> {
        let symbol=&q.raw_symbol;
        super::fetch_depth(self,q,depth,base(symbol).is_some(),|| {
            let limit = depth_limit(depth);
            book(&client.get_json(&format!("{ROOT}/markets/{symbol}/orderBook?limit={limit}"),TIMEOUT)?,symbol)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters_quotes_and_validates_base_depth() -> Result<()> {
        assert_eq!(depth_limit(25), 50);
        let cfg = crate::config::load_config(None)?;
        let rows = ["BTC_USDT","BTC3L_USDT","CSOPSKHYNIX2L_USDT","OLD_USDT"];
        let listings = rows.map(|s| json!({"symbol":s,"state":if s=="OLD_USDT"{"OFFLINE"}else{"NORMAL"}}));
        let ticks = rows.map(|s| json!({"symbol":s,"bid":99,"ask":101}));
        let listings = json!(listings);
        let ticks = json!(ticks);
        let quotes = parse(&cfg,&listings,&ticks)?.quotes;
        assert_eq!(quotes.len(),1);
        assert_eq!(quotes[0].canonical_asset,"BTC");
        let depth = book(&json!({"bids":["98","2","99","1"],"asks":["102","1","101","3"]}),rows[0])?;
        assert_eq!(depth.bids[0].sz_base,1.);
        assert_eq!(depth.asks[0].sz_base,3.);
        assert!(book(&json!({"bids":["102","1"],"asks":["101","1"]}),rows[0]).is_err());
        Ok(())
    }
}
