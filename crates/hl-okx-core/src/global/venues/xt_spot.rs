//! Xt public USDT spot quotes and base-unit depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;

const ROOT: &str = "https://sapi.xt.com/v4/public";
pub struct XtSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("_usdt").filter(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

fn parse(cfg: &Config, listings: &Value, ticks: &Value) -> Result<VenueSnapshot> {
    ensure!(listings["rc"] == 0 && ticks["rc"] == 0, "XT discovery failed");
    let active: BTreeSet<_> = listings["result"]["symbols"].as_array().context("missing Xt listings")?.iter()
        .filter(|row| row["state"] == "ONLINE" && row["tradingEnabled"] == true && row["openapiEnabled"] == true && row["type"] == "normal")
        .filter_map(|r| base(r["symbol"].as_str()?))
        .map(str::to_ascii_uppercase)
        .collect();
    let id = GlobalVenueId::XtSpot;
    Ok(snapshot(id.as_str(), ticks["result"].as_array().context("missing Xt tickers")?.iter().filter_map(|r| {
        let raw = r["s"].as_str()?;
        let b = base(raw)?.to_ascii_uppercase();
        if !active.contains(&b) || ["2L","2S","3L","3S","5L","5S","UP","DOWN"].iter().any(|suffix| b.strip_suffix(suffix).is_some_and(|root| active.contains(root))) {
            return None;
        }
        let mut q = spot_quote(cfg,id,raw,&b,"USDT",positive(&r["bp"])?,positive(&r["ap"])?)?;
        q.ts_ms = r["t"].as_i64();
        
        Some(q)
    })))
}

fn book(doc: &Value, symbol: &str) -> Result<Book> {
    ensure!(doc["rc"] == 0 && doc["result"]["symbol"] == symbol, "invalid XT depth response");
    let data = &doc["result"];
    normalize_book(&data["bids"], &data["asks"], "price", "size", data["timestamp"].as_i64())
}

impl GlobalVenueAdapter for XtSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::XtSpot }

    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg, &client.get_json(&format!("{ROOT}/symbol"),TIMEOUT)?, &client.get_json(&format!("{ROOT}/ticker/book?tags=spot"),TIMEOUT)?)
    }

    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize)->Result<Book> {
        let symbol=&q.raw_symbol;
        super::fetch_depth(self,q,depth,base(symbol).is_some(),|| {
            let limit = depth.min(100);
            book(&client.get_json(&format!("{ROOT}/depth?symbol={symbol}&limit={limit}"),TIMEOUT)?,symbol)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters_quotes_and_validates_base_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let rows = ["btc_usdt","btc3l_usdt","csopskhynix2l_usdt","old_usdt"];
        let listings = json!({"rc":0,"result":{"symbols":rows.map(|s| json!({"symbol":s,"type":"normal","openapiEnabled":true,"tradingEnabled":true,"state":if s=="old_usdt"{"OFFLINE"}else{"ONLINE"}}))}});
        let ticks = json!({"rc":0,"result":rows.map(|s| json!({"s":s,"bp":99,"ap":101}))});
        let quotes = parse(&cfg,&listings,&ticks)?.quotes;
        assert_eq!(quotes.len(),1);
        assert_eq!(quotes[0].canonical_asset,"BTC");
        let depth = book(&json!({"rc":0,"result":{"symbol":rows[0],"bids":[[98,2],[99,1]],"asks":[[102,1],[101,3]]}}),rows[0])?;
        assert_eq!(depth.bids[0].sz_base,1.);
        assert_eq!(depth.asks[0].sz_base,3.);
        assert!(book(&json!({"rc":0,"result":{"symbol":rows[0],"bids":[[102,1]],"asks":[[101,1]]}}),rows[0]).is_err());
        Ok(())
    }
}
