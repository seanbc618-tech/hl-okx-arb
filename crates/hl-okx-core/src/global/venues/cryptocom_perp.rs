//! Crypto.com Exchange public USD linear perpetuals.
use super::{util::*, GlobalVenueAdapter, LiveFundingQuote, TIMEOUT};
use crate::{global::{GlobalVenueId,InstrumentKind, MarketQuote, VenueSnapshot},http::PublicClient,types::Book,Config};
use anyhow::{ensure,Context,Result};
use serde_json::Value;
use std::collections::BTreeSet;

const ROOT:&str="https://api.crypto.com/exchange/v1/public";
pub struct CryptocomPerpAdapter;

fn base(s:&str)->Option<&str>{
    s.strip_suffix("USD-PERP").filter(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

fn parse(cfg:&Config,info:&Value,ticks:&Value)->Result<VenueSnapshot>{
    ensure!(info["code"]==0 && ticks["code"]==0,"Crypto.com swap discovery failed");
    // Only admit verified linear digital-asset markets with one base unit per contract.
    let active:BTreeSet<_>=info["result"]["data"].as_array().context("missing Crypto.com instruments")?.iter().filter_map(|r|{
        let s=r["symbol"].as_str()?;
        let b=base(s)?;
        (r["inst_type"]=="PERPETUAL_SWAP" && r["quote_ccy"]=="USD" && r["tradable"]==true && r["base_ccy"]==b
        && r["product_type"]=="DIGITAL_CURRENCIES" && number(&r["contract_size"])==Some(1.)).then_some(s)
    }).collect();
    let id=GlobalVenueId::CryptocomPerp;
    Ok(snapshot(id.as_str(),ticks["result"]["data"].as_array().context("missing Crypto.com tickers")?.iter().filter_map(|r|{
        let s=r["i"].as_str()?;
        if !active.contains(s){return None;}
        let bid=positive(&r["b"])?;
        let ask=positive(&r["k"])?;
        if bid>=ask{return None;}
        let mut q=quote(cfg,id,id.as_str(),s,"USD",InstrumentKind::Perpetual,bid,ask)?;
        q.quote_volume_24h=positive(&r["vv"]);
        q.open_interest=positive(&r["oi"]);
        q.ts_ms=r["t"].as_i64();
        Some(q)
    })))
}

fn funding(doc:&Value,s:&str)->Result<LiveFundingQuote>{
    ensure!(doc["code"]==0 && doc["result"]["instrument_name"]==s,"invalid Crypto.com funding response");
    Ok(LiveFundingQuote{
        funding_rate_period:number(&doc["result"]["data"][0]["v"]).context("missing Crypto.com hourly rate")?,
        // The indicative minute snapshots quote the rate for one hourly settlement.
        funding_interval_hours:1.,
        mark_price: None,
        index_price: None,
    })
}

fn reference(doc:&Value,symbol:&str,now:i64)->Option<f64>{
    let row=&doc["result"]["data"][0];
    let age=now.checked_sub(row["t"].as_i64()?)?;
    (doc["code"]==0 && doc["result"]["instrument_name"]==symbol && (-5_000..=180_000).contains(&age))
        .then(||positive(&row["v"])).flatten()
}

fn book(doc:&Value,s:&str)->Result<Book>{
    ensure!(doc["code"]==0 && doc["result"]["instrument_name"]==s,"invalid Crypto.com swap book");
    let data=&doc["result"]["data"][0];
    normalize_book(&data["bids"],&data["asks"],"price","size",data["t"].as_i64())
}

impl GlobalVenueAdapter for CryptocomPerpAdapter {
    fn id(&self)->GlobalVenueId{GlobalVenueId::CryptocomPerp}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient)->Result<VenueSnapshot>{
        parse(cfg,&client.get_json(&format!("{ROOT}/get-instruments"),TIMEOUT)?,&client.get_json(&format!("{ROOT}/get-tickers"),TIMEOUT)?)
    }
    fn fetch_live_funding(&self,client:&PublicClient,s:&str)->Result<Option<LiveFundingQuote>>{
        ensure!(base(s).is_some() && crate::global::model::canonical_asset(s,self.id().as_str()).is_some(),"invalid Crypto.com funding symbol");
        let get = |symbol, kind| client.get_json(&format!("{ROOT}/get-valuations?instrument_name={symbol}&valuation_type={kind}&count=1"), TIMEOUT);
        let mut rate = funding(&get(s,"funding_rate")?,s)?;
        let now=chrono::Utc::now().timestamp_millis();
        let index=format!("{}USD-INDEX",base(s).context("invalid Crypto.com underlying")?);
        rate.mark_price=get(s,"mark_price").ok().and_then(|v|reference(&v,s,now));
        rate.index_price=get(index.as_str(),"index_price").ok().and_then(|v|reference(&v,&index,now));
        Ok(Some(rate))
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
    fn rejects_stale_or_mismatched_reference() {
        let v = json!({"code":0,"result":{"instrument_name":"BTCUSD-INDEX","data":[{"v":"50729.56","t":3_600_000}]}});
        assert_eq!(reference(&v,"BTCUSD-INDEX",3_660_000),Some(50729.56));
        assert_eq!(reference(&v,"ETHUSD-INDEX",3_660_000),None);
        assert_eq!(reference(&v,"BTCUSD-INDEX",3_800_000),None);
    }
    #[test]
    fn swaps_filter_and_funding_is_hourly()->Result<()> {
        let cfg=crate::config::load_config(None)?;
        let assets=["BTC","SKHX","MULTI","EQUITY"];
        let info=json!({"code":0,"result":{"data":assets.map(|b|json!({"symbol":format!("{b}USD-PERP"),"base_ccy":b,"quote_ccy":"USD","inst_type":"PERPETUAL_SWAP","product_type":if b=="EQUITY"{"EQUITY"}else{"DIGITAL_CURRENCIES"},"contract_size":if b=="MULTI"{"10"}else{"1"},"tradable":true}))}});
        let ticks=json!({"code":0,"result":{"data":assets.map(|b|json!({"i":format!("{b}USD-PERP"),"b":"100","k":"101"}))}});
        let r=parse(&cfg,&info,&ticks)?;
        assert_eq!(r.quotes.len(),1);
        assert_eq!(r.quotes[0].canonical_asset,"BTC");
        let f=funding(&json!({"code":0,"result":{"instrument_name":"BTCUSD-PERP","data":[{"v":"-0.00005"}]}}),"BTCUSD-PERP")?;
        assert_eq!(f.funding_rate_period,-0.00005);
        assert_eq!(f.funding_interval_hours,1.);
        assert!(funding(&json!({"code":3}),"BTCUSD-PERP").is_err());
        assert_eq!(book(&json!({"code":0,"result":{"instrument_name":"BTCUSD-PERP","data":[{"bids":[[49000,0.5,1]],"asks":[[49001,1,1]]}]}}),"BTCUSD-PERP")?.bids[0].sz_base,0.5);
        Ok(())
    }
}
