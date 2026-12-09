//! dYdX v4 public perpetual indexer data.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},http::PublicClient, types::Book,Config};
use anyhow::{ensure, Result};
use serde_json::Value;

const ROOT: &str = "https://indexer.dydx.trade/v4";

pub struct DydxPerpAdapter;

fn valid_symbol(symbol:&str)->bool {
    symbol.strip_suffix("-USD").is_some_and(|base| !base.is_empty() && base.bytes().all(|b|b.is_ascii_alphanumeric()))
}

fn parse_quotes(cfg:&Config,response:&Value)->VenueSnapshot{
    let id = GlobalVenueId::DydxPerp;
    let venue = id.as_str();
    snapshot(venue,response["markets"].as_object().into_iter().flatten().filter_map(|(key,row)|{
        let symbol = row["ticker"].as_str()?;
        if key != symbol || row["status"] != "ACTIVE" || !valid_symbol(symbol) { return None; }
        let oracle = positive(&row["oraclePrice"])?;
        let mut q = quote(cfg,id,venue,symbol,"USDC",InstrumentKind::Perpetual,oracle,oracle)?;
        q.executable_top = false;
        q.index_price = Some(oracle);
        q.funding_rate_period = number(&row["nextFundingRate"]);
        q.funding_interval_hours = Some(1.);
        q.quote_volume_24h = number(&row["volume24H"]);
        q.open_interest = positive(&row["openInterest"]).map(|size|size*oracle).filter(|value|value.is_finite()&&*value>0.);
        q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
        q.maker_bps = Some(1.);
        Some(q)
    }))
}

fn parse_book(doc:&Value)->Result<Book>{
    normalize_book(&doc["bids"],&doc["asks"],"price","size",None)
}

impl GlobalVenueAdapter for DydxPerpAdapter{
    fn id(&self)->GlobalVenueId{GlobalVenueId::DydxPerp}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient)->Result<VenueSnapshot>{
        let doc = client.get_json(&format!("{ROOT}/perpetualMarkets"),TIMEOUT)?;
        ensure!(doc["markets"].is_object(),"invalid dYdX markets response");
        Ok(parse_quotes(cfg,&doc))
    }
    fn fetch_l2_book(&self,client:&PublicClient,quote:&MarketQuote,depth:usize)->Result<Book>{
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self,quote,depth,valid_symbol(symbol),||{
            let doc = client.get_json(&format!("{ROOT}/orderbooks/perpetualMarket/{symbol}"),TIMEOUT)?;
            parse_book(&doc)
        })
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use serde_json::json;
    #[test]
    fn uses_hourly_funding_and_an_indicative_oracle_quote()->Result<()>{
        let cfg=crate::config::load_config(None)?;
        let row=|ticker,status,oracle|json!({"ticker":ticker,"status":status,"oraclePrice":oracle,
            "volume24H":"1037168.38","nextFundingRate":"0.00000376","openInterest":"139.16"});
        let out=parse_quotes(&cfg,&json!({"markets":{
            "BTC-USD":row("BTC-USD","ACTIVE","47612.39"),"ETH-USD":row("ETH-USD","PAUSED","100"),
            "SOL-USD":row("SOL-USD","ACTIVE","0"),"SKHYNIX-USD":row("SKHYNIX-USD","ACTIVE","100"),
            "SKHX-USD":row("SKHX-USD","ACTIVE","100"),"SKHY-USD":row("SKHY-USD","ACTIVE","100")
        }}));
        assert_eq!(out.quotes.len(),1);
        let q=&out.quotes[0];
        assert_eq!((&*q.canonical_asset,&*q.quote_currency),("BTC","USDC"));
        assert!(!q.executable_top && q.has_l2_book);
        assert_eq!((q.bid,q.ask),(47612.39,47612.39));
        assert_eq!((q.funding_rate_period,q.funding_interval_hours),(Some(0.00000376),Some(1.)));
        assert_eq!(q.open_interest,Some(47612.39*139.16));
        assert_eq!((q.taker_bps,q.maker_bps),(Some(5.),Some(1.)));
        let book=parse_book(&json!({"bids":[{"price":"99","size":"0.25"},{"price":"100","size":"0.5"}],
            "asks":[{"price":"102","size":"1"},{"price":"101","size":"2"}]}))?;
        assert_eq!((book.bid(),book.ask(),book.bids[0].sz_base),(Some(100.),Some(101.),0.5));
        Ok(())
    }
}
