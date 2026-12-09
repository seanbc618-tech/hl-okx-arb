//! Public HTX USDT spot quotes and base-unit depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot},http::PublicClient,types::Book,Config};
use anyhow::{ensure,Context,Result};
use serde_json::Value;
use std::collections::{BTreeMap,BTreeSet};

const ROOT:&str="https://api.huobi.pro";
pub struct HtxSpotAdapter;

fn base(symbol:&str)->Option<&str> {
    symbol.strip_suffix("usdt").filter(|s| !s.is_empty() && s.bytes().all(|b|b.is_ascii_lowercase() || b.is_ascii_digit()))
}

fn parse(cfg:&Config,info:&Value,ticks:&Value)->Result<VenueSnapshot>{
    ensure!(info["status"]=="ok" && ticks["status"]=="ok","HTX spot discovery failed");
    let active:BTreeMap<_,_>=info["data"].as_array().context("missing HTX spot symbols")?.iter().filter_map(|r|{
        let symbol=r["symbol"].as_str()?;
        let b=base(symbol)?;
        (r["state"]=="online" && r["quote-currency"]=="usdt" && r["base-currency"]==b).then_some((symbol,b))
    }).collect();
    let assets:BTreeSet<_>=active.values().copied().collect();
    let id=GlobalVenueId::HtxSpot;
    Ok(snapshot(id.as_str(),ticks["data"].as_array().context("missing HTX spot ticks")?.iter().filter_map(|r|{
        let s=r["symbol"].as_str()?;
        let b=active.get(s)?;
        if ["2l","2s","3l","3s","5l","5s"].iter().any(|suffix|b.strip_suffix(suffix).is_some_and(|root|assets.contains(root))) {return None;}
        let mut q=spot_quote(cfg,id,s,b,"USDT",positive(&r["bid"])?,positive(&r["ask"])?)?;
        q.quote_volume_24h=positive(&r["vol"]);
        q.ts_ms=ticks["ts"].as_i64();
        Some(q)
    })))
}

fn book(doc:&Value)->Result<Book>{
    ensure!(doc["status"]=="ok","HTX spot depth request failed");
    normalize_book(&doc["tick"]["bids"],&doc["tick"]["asks"],"price","size",doc["ts"].as_i64())
}

impl GlobalVenueAdapter for HtxSpotAdapter {
    fn id(&self)->GlobalVenueId {GlobalVenueId::HtxSpot}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient)->Result<VenueSnapshot>{
        parse(cfg,&client.get_json(&format!("{ROOT}/v1/common/symbols"),TIMEOUT)?,
            &client.get_json(&format!("{ROOT}/market/tickers"),TIMEOUT)?)
    }
    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize)->Result<Book>{
        let s=&q.raw_symbol;
        super::fetch_depth(self,q,depth,base(s).is_some(),||book(&client.get_json(&format!("{ROOT}/market/depth?symbol={s}&type=step0"),TIMEOUT)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn discovery_filters_and_depth()->Result<()>{
        let cfg=crate::config::load_config(None)?;
        let assets=["btc","btc3l","skhx","halt"];
        let info=json!({"status":"ok","data":assets.map(|b|json!({"base-currency":b,"quote-currency":"usdt","symbol":format!("{b}usdt"),"state":if b=="halt" {"offline"} else {"online"}}))});
        let ticks=json!({"status":"ok","data":assets.map(|b|json!({"symbol":format!("{b}usdt"),"bid":100,"ask":101}))});
        let r=parse(&cfg,&info,&ticks)?;
        assert_eq!(r.quotes.len(),1);
        assert_eq!(r.quotes[0].canonical_asset,"BTC");
        assert_eq!(book(&json!({"status":"ok","tick":{"bids":[[100,1]],"asks":[[101,2]]}}))?.asks[0].sz_base,2.);
        assert!(book(&json!({"status":"ok","tick":{"bids":[[102,1]],"asks":[[101,2]]}})).is_err());
        Ok(())
    }
}
