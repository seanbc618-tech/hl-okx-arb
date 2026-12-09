//! WOO X linear USDT perpetuals with indicative bulk marks and executable L2.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId,InstrumentKind,MarketQuote,VenueSnapshot},http::PublicClient,types::Book,Config};
use anyhow::{ensure,Context,Result};
use serde_json::Value;
use std::collections::{BTreeMap,BTreeSet};

const ROOT:&str="https://api.woo.org/v1/public";
pub struct WooPerpAdapter;

fn valid(s:&str)->bool{
    s.strip_prefix("PERP_").and_then(|s|s.strip_suffix("_USDT")).is_some_and(|s|!s.is_empty() && s.bytes().all(|c|c.is_ascii_uppercase()||c.is_ascii_digit()))
}
fn data(v:&Value)->Result<&[Value]>{
    ensure!(v["success"]==true,"WOO X public request failed");
    Ok(v["rows"].as_array().context("missing WOO X rows")?)
}
fn parse(cfg:&Config,info:&Value,futures:&Value,funding:&Value)->Result<VenueSnapshot>{
    let active:BTreeSet<_>=data(info)?.iter().filter(|r|r["status"]=="TRADING" && r["is_trading"]==1).filter_map(|r|r["symbol"].as_str()).collect();
    let rates:BTreeMap<_,_>=data(funding)?.iter().filter_map(|r|Some((r["symbol"].as_str()?,r))).collect();
    let id=GlobalVenueId::WooPerp;
    Ok(snapshot(id.as_str(),data(futures)?.iter().filter_map(|r|{
        let s=r["symbol"].as_str()?;
        if !valid(s)||!active.contains(s){return None;}
        let mark=positive(&r["mark_price"])?;
        let mut q=quote(cfg,id,id.as_str(),s,"USDT",InstrumentKind::Perpetual,mark,mark)?;
        q.executable_top=false;
        q.mark_price=Some(mark);
        q.index_price=positive(&r["index_price"]);
        q.open_interest=positive(&r["open_interest"]);
        q.quote_volume_24h=positive(&r["24h_amount"]);
        q.ts_ms=futures["timestamp"].as_i64();
        if let Some(f)=rates.get(s){
            q.funding_interval_hours=positive(&f["est_funding_rate_interval"]);
            q.funding_rate_period=q.funding_interval_hours.and_then(|_|number(&f["est_funding_rate"]));
        }
        Some(q)
    })))
}
fn book(doc:&Value)->Result<Book>{
    ensure!(doc["success"]==true,"WOO X depth request failed");
    normalize_book(&doc["bids"],&doc["asks"],"price","quantity",doc["timestamp"].as_i64())
}
impl GlobalVenueAdapter for WooPerpAdapter{
    fn id(&self)->GlobalVenueId{GlobalVenueId::WooPerp}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient)->Result<VenueSnapshot>{
        let get=|p|client.get_json(&format!("{ROOT}/{p}"),TIMEOUT);
        parse(cfg,&get("info")?,&get("futures")?,&get("funding_rates")?)
    }
    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize)->Result<Book>{
        let s=&q.raw_symbol;
        super::fetch_depth(self,q,depth,valid(s),||book(&client.get_json(&format!("{ROOT}/orderbook/{s}?max_level=50"),TIMEOUT)?))
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use serde_json::json;
    #[test]
    fn verifies_active_marks_funding_and_depth()->Result<()>{
        let cfg=crate::config::load_config(None)?;
        let symbols=["PERP_BTC_USDT","PERP_SKHX_USDT","PERP_OLD_USDT","PERP_ETH_USDC"];
        let meta=json!({"success":true,"rows":symbols.map(|s|json!({"symbol":s,"status":"TRADING","is_trading":if s=="PERP_OLD_USDT"{0}else{1}}))});
        let marks=json!({"success":true,"rows":symbols.map(|s|json!({"symbol":s,"mark_price":100,"index_price":101}))});
        let funding=json!({"success":true,"rows":[{"symbol":"PERP_BTC_USDT","est_funding_rate":"-0.0002","est_funding_rate_interval":8}]});
        let r=parse(&cfg,&meta,&marks,&funding)?;
        assert_eq!(r.quotes.len(),1);
        assert!(!r.quotes[0].executable_top);
        assert_eq!(r.quotes[0].funding_rate_period,Some(-0.0002));
        assert_eq!(r.quotes[0].funding_interval_hours,Some(8.));
        let d=book(&json!({"success":true,"bids":[{"price":99,"quantity":0.25},{"price":100,"quantity":0.5}],"asks":[{"price":101,"quantity":1}]}))?;
        assert_eq!(d.bids[0].sz_base,0.5);
        Ok(())
    }
}
