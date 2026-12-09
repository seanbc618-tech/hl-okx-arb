//! Public HTX linear swap discovery and contract-denominated depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;

const ROOT: &str = "https://api.hbdm.com";
pub struct HtxPerpAdapter;

fn symbol_ok(s: &str) -> bool {
    s.strip_suffix("-USDT").is_some_and(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

fn table<'a>(doc: &'a Value, field: &str) -> Result<BTreeMap<&'a str, &'a Value>> {
    ensure!(doc["status"] == "ok", "HTX swap request failed: {}", doc["err-msg"]);
    Ok(doc[field].as_array().context("missing HTX swap rows")?.iter().filter_map(|r|Some((r["contract_code"].as_str()?,r))).collect())
}

fn active(row: &Value) -> bool {
    row["contract_status"] == 1 && row["business_type"] == "swap" && row["trade_partition"] == "USDT" && positive(&row["contract_size"]).is_some()
}

fn parse(cfg:&Config, metadata:&Value, bbo:&Value, funding:&Value, index:&Value) -> Result<VenueSnapshot> {
    let meta = table(metadata,"data")?;
    let quotes = table(bbo,"ticks")?;
    let funding = table(funding,"data")?;
    let index = table(index,"data")?;
    let id = GlobalVenueId::HtxPerp;
    Ok(snapshot(id.as_str(), quotes.into_iter().filter_map(|(symbol,r)| {
        let m = meta.get(symbol)?;
        if !active(m) || !symbol_ok(symbol) { return None; }
        let bid = positive(&r["bid"][0])?;
        let ask = positive(&r["ask"][0])?;
        if bid >= ask {return None;}
        let mut q = quote(cfg,id,id.as_str(),symbol,"USDT",InstrumentKind::Perpetual,bid,ask)?;
        q.ts_ms = r["ts"].as_i64();
        q.index_price = index.get(symbol).and_then(|row|positive(&row["index_price"]));
        if let Some(f) = funding.get(symbol) {
            let cadence = number(&f["next_funding_time"]).zip(number(&f["funding_time"]))
                .map(|(next,current)|(next-current)/3_600_000.).filter(|h|*h>0.)
                .or_else(||positive(&m["settlement_period"]));
            q.funding_interval_hours = cadence;
            q.funding_rate_period = cadence.and_then(|_|number(&f["funding_rate"]));
        }
        Some(q)
    })))
}

fn book(doc:&Value, size:f64) -> Result<Book> {
    ensure!(doc["status"] == "ok", "HTX swap depth request failed");
    let tick=&doc["tick"];
    let mut book=normalize_book(&tick["bids"],&tick["asks"],"price","size",doc["ts"].as_i64())?;
    for l in book.bids.iter_mut().chain(&mut book.asks) {
        l.sz_base *= size;
        ensure!(l.sz_base.is_finite() && l.sz_base>0.,"invalid HTX swap base quantity");
    }
    Ok(book)
}

impl GlobalVenueAdapter for HtxPerpAdapter {
    fn id(&self)->GlobalVenueId {GlobalVenueId::HtxPerp}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient)->Result<VenueSnapshot> {
        let get=|path|client.get_json(&format!("{ROOT}{path}"),TIMEOUT);
        parse(cfg,&get("/linear-swap-api/v1/swap_contract_info?business_type=swap")?,
            &get("/linear-swap-ex/market/bbo")?,&get("/linear-swap-api/v1/swap_batch_funding_rate")?,
            &get("/linear-swap-api/v1/swap_index")?)
    }
    fn fetch_l2_book(&self,client:&PublicClient,q:&MarketQuote,depth:usize)->Result<Book> {
        let s=&q.raw_symbol;
        super::fetch_depth(self,q,depth,symbol_ok(s),|| {
            let meta=client.get_json(&format!("{ROOT}/linear-swap-api/v1/swap_contract_info?contract_code={s}"),TIMEOUT)?;
            let size=table(&meta,"data")?.get(s.as_str()).filter(|r|active(r)).and_then(|r|positive(&r["contract_size"])).context("missing HTX swap contract size")?;
            book(&client.get_json(&format!("{ROOT}/linear-swap-ex/market/depth?contract_code={s}&type=step0"),TIMEOUT)?, size)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn discovery_and_contract_depth()->Result<()> {
        let cfg=crate::config::load_config(None)?;
        let symbols=["BTC-USDT","SKHX-USDT"];
        let meta=json!({"status":"ok","data":symbols.map(|s|json!({"contract_code":s,"contract_status":1,"business_type":"swap","trade_partition":"USDT","contract_size":0.001,"settlement_period":"8"}))});
        let bbo=json!({"status":"ok","ticks":symbols.map(|s|json!({"contract_code":s,"bid":[50000,1000],"ask":[50001,1000]}))});
        let funding=json!({"status":"ok","data":[{"contract_code":"BTC-USDT","funding_rate":"-0.0001","funding_time":"100","next_funding_time":"14400100"}]});
        let snapshot=parse(&cfg,&meta,&bbo,&funding,&json!({"status":"ok","data":[]}))?;
        assert_eq!(snapshot.quotes.len(),1);
        assert_eq!(snapshot.quotes[0].funding_interval_hours,Some(4.));
        assert_eq!(snapshot.quotes[0].funding_rate_period,Some(-0.0001));
        let b=book(&json!({"status":"ok","tick":{"bids":[[50000,1000]],"asks":[[50001,2000]]}}),0.001)?;
        assert_eq!(b.bids[0].sz_base,1.);
        assert_eq!(b.asks[0].sz_base,2.);
        assert!(book(&json!({"status":"ok","tick":{"bids":[[102,1]],"asks":[[101,1]]}}),0.001).is_err());
        Ok(())
    }
}
