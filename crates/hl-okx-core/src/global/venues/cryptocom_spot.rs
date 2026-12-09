//! Crypto.com Exchange public USD spot discovery and depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot},http::PublicClient,types::Book,Config};
use anyhow::{ensure,Context,Result};
use serde_json::Value;
use std::collections::BTreeMap;

const ROOT:&str="https://api.crypto.com/exchange/v1/public";
pub struct CryptocomSpotAdapter;

fn base(s:&str)->Option<&str>{
    s.strip_suffix("_USD").filter(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

fn parse(cfg:&Config,info:&Value,ticks:&Value)->Result<VenueSnapshot>{
    ensure!(info["code"]==0 && ticks["code"]==0,"Crypto.com spot discovery failed");
    let assets:BTreeMap<_,_>=info["result"]["data"].as_array().context("missing Crypto.com instruments")?.iter().filter_map(|r|{
        let s=r["symbol"].as_str()?;
        let b=base(s)?;
        (r["inst_type"]=="CCY_PAIR" && r["quote_ccy"]=="USD" && r["tradable"]==true && r["base_ccy"]==b
        && !matches!(b,"USDT"|"USDC"|"PYUSD"|"DAI"|"USD1"|"USDE"|"TUSD"|"FDUSD"|"USDP"|"GUSD"|"RLUSD"|"USDS"|"USDG"|"USDD"|"USDK"|"BUSD"|"USDX")).then_some((s,b))
    }).collect();
    let id=GlobalVenueId::CryptocomSpot;
    Ok(snapshot(id.as_str(),ticks["result"]["data"].as_array().context("missing Crypto.com tickers")?.iter().filter_map(|r|{
        let s=r["i"].as_str()?;
        let b=assets.get(s)?;
        if ["2L","2S","3L","3S","5L","5S","UP","DOWN"].iter().any(|suffix|b.strip_suffix(suffix).is_some_and(|root|assets.contains_key(format!("{root}_USD").as_str()))) {return None;}
        let mut q=spot_quote(cfg,id,s,b,"USD",positive(&r["b"])?,positive(&r["k"])?)?;
        q.quote_volume_24h=positive(&r["vv"]);
        q.ts_ms=r["t"].as_i64();
        Some(q)
    })))
}

fn book(doc:&Value,symbol:&str)->Result<Book>{
    ensure!(doc["code"]==0 && doc["result"]["instrument_name"]==symbol,"invalid Crypto.com spot book");
    let data=&doc["result"]["data"][0];
    normalize_book(&data["bids"],&data["asks"],"price","size",data["t"].as_i64())
}

impl GlobalVenueAdapter for CryptocomSpotAdapter {
    fn id(&self)->GlobalVenueId{GlobalVenueId::CryptocomSpot}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient)->Result<VenueSnapshot>{
        parse(cfg,&client.get_json(&format!("{ROOT}/get-instruments"),TIMEOUT)?,&client.get_json(&format!("{ROOT}/get-tickers"),TIMEOUT)?)
    }
    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize)->Result<Book>{
        let s=&q.raw_symbol;
        super::fetch_depth(self,q,depth,base(s).is_some(),||book(&client.get_json(&format!("{ROOT}/get-book?instrument_name={s}&depth=50"),TIMEOUT)?,s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn spot_filters_and_books()->Result<()> {
        let cfg=crate::config::load_config(None)?;
        let assets=["BTC","BTC3L","USDT","PYUSD","SKHX"];
        let info=json!({"code":0,"result":{"data":assets.map(|b|json!({"symbol":format!("{b}_USD"),"base_ccy":b,"quote_ccy":"USD","inst_type":"CCY_PAIR","tradable":true}))}});
        let ticks=json!({"code":0,"result":{"data":assets.map(|b|json!({"i":format!("{b}_USD"),"b":"100","k":"101"}))}});
        let r=parse(&cfg,&info,&ticks)?;
        assert_eq!(r.quotes.len(),1);
        assert_eq!(r.quotes[0].quote_currency,"USD");
        let mut raw=json!({"code":0,"result":{"instrument_name":"BTC_USD","data":[{"bids":[["100","1",2]],"asks":[["101","2",1]]}]}});
        assert_eq!(book(&raw,"BTC_USD")?.asks[0].sz_base,2.);
        raw["result"]["data"][0]["bids"][0][0]=json!("102");
        assert!(book(&raw,"BTC_USD").is_err());
        Ok(())
    }
}
