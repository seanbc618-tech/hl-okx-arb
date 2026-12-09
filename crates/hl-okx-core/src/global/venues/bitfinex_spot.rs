//! Public Bitfinex fiat-USD spot quotes and signed base-unit depth.
use super::{bitfinex::book, util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{model::bitfinex_spot_base, GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{Context, Result};
use serde_json::Value;

const ROOT: &str = "https://api-pub.bitfinex.com/v2";
pub struct BitfinexSpotAdapter;

fn parse(cfg: &Config, doc: &Value) -> Result<VenueSnapshot> {
    let id = GlobalVenueId::BitfinexSpot;
    let rows = doc.as_array().context("missing Bitfinex spot tickers")?;
    Ok(snapshot(id.as_str(),rows.iter().filter_map(|r| {
        let symbol = r[0].as_str()?;
        let asset = bitfinex_spot_base(symbol)?;
        // UST and UDC are Bitfinex's native ticker codes for USDT and USDC.
        if matches!(asset,"UST"|"UDC"|"USDT"|"USDC") { return None; }
        let mut q = spot_quote(cfg,id,symbol,asset,"USD",positive(&r[1])?,positive(&r[3])?)?;
        q.quote_volume_24h = positive(&r[8]).zip(q.mark_price).map(|(v,p)|v*p).filter(|v|v.is_finite());
        Some(q)
    })))
}

impl GlobalVenueAdapter for BitfinexSpotAdapter {
    fn id(&self) -> GlobalVenueId {GlobalVenueId::BitfinexSpot}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient) -> Result<VenueSnapshot> {
        parse(cfg,&client.get_json(&format!("{ROOT}/tickers?symbols=ALL"),TIMEOUT)?)
    }
    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self,q,depth,bitfinex_spot_base(symbol).is_some(),|| {
            book(&client.get_json(&format!("{ROOT}/book/{symbol}/P0?len=100"),TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_usd_pairs_and_filters_derivatives_and_blacklist() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let symbols = ["tBTCUSD","tSOL:USD","tIOTUSD","tBTCF0:USTF0","tBTCF0:USD","tETH:UST","tETH2X:USD",
            "tUDCUSD","tUSTUSD","tTESTBTC:USD","tCSOPSKHYNIX2L:USD","tSKHYSTOCK:USD","tSKHXUSD"];
        let doc = json!(symbols.map(|s|json!([s,100,2,102,1,0,0,101,4])));
        let snap = parse(&cfg,&doc)?;
        assert_eq!(snap.quotes.iter().map(|q|q.canonical_asset.as_str()).collect::<Vec<_>>(),["BTC","SOL","IOTA"]);
        assert!(snap.quotes.iter().all(|q|q.quote_currency=="USD" && q.taker_bps==Some(20.)));
        assert_eq!(snap.quotes[0].quote_volume_24h,Some(404.));
        let b = book(&json!([[98,1,2],[102,1,-4],[100,1,3],[101,1,-5],[105,0,9]]))?;
        assert_eq!(b.bids[0].px,100.);
        assert_eq!(b.asks[0].sz_base,5.);
        assert!(book(&json!([[102,1,2],[101,1,-2]])).is_err());
        Ok(())
    }
}
