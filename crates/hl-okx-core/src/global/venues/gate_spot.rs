//! Gate USDT spot quotes and base-quantity depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{Context, Result};
use serde_json::Value;

const ROOT: &str = "https://api.gateio.ws/api/v4/spot";
pub struct GateSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("_USDT").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn parse(cfg: &Config, doc: &Value) -> Result<VenueSnapshot> {
    let rows = doc.as_array().context("missing Gate spot tickers")?;
    let id = GlobalVenueId::GateSpot;
    Ok(snapshot(id.as_str(), rows.iter().filter_map(|r| {
        let symbol = r["currency_pair"].as_str()?;
        if number(&r["etf_leverage"]).is_some_and(|v| v != 0.) {
            return None;
        }
        let mut q = spot_quote(cfg, id, symbol, base(symbol)?, "USDT", positive(&r["highest_bid"])?, positive(&r["lowest_ask"])?)?;
        q.quote_volume_24h = positive(&r["quote_volume"]);
        Some(q)
    })))
}

fn book(doc: &Value) -> Result<Book> {
    normalize_book(&doc["bids"], &doc["asks"], "price", "size", doc["update"].as_i64())
}

impl GlobalVenueAdapter for GateSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::GateSpot }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg, &client.get_json(&format!("{ROOT}/tickers"), TIMEOUT)?)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            let limit = depth.clamp(50, 100);
            book(&client.get_json(&format!("{ROOT}/order_book?currency_pair={symbol}&limit={limit}"), TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_leveraged_and_blacklisted_quotes_and_checks_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let symbols = ["BTC_USDT","ETH5S_USDT","SKHX_USDT","SKHY_USDT","CSOPSKHYNIX2S_USDT","SKHYSTOCK_USDT","NCSKSKHYNIX2USD_USDT","BTC_USDC","SOL_USDT","ETF_USDT"];
        let quotes = parse(&cfg,&json!(symbols.map(|s| json!({
            "currency_pair":s,"highest_bid":"100","lowest_ask":if s=="SOL_USDT" {"100"}else{"102"},
            "etf_leverage":if s=="ETF_USDT" {"3"} else {""}
        }))))?.quotes;
        assert_eq!(quotes.len(),1);
        assert_eq!(quotes[0].canonical_asset,"BTC");
        assert_eq!(quotes[0].index_price,Some(101.));
        assert_eq!(quotes[0].funding_interval_hours,None);
        let b = book(&json!({"update":100,"bids":[["100","2"]],"asks":[["102","3"]]}))?;
        assert_eq!(b.ts_ms,Some(100));
        assert_eq!(b.bids[0].sz_base,2.);
        assert!(book(&json!({"bids":[[103,2]],"asks":[[102,3]]})).is_err());
        Ok(())
    }
}
