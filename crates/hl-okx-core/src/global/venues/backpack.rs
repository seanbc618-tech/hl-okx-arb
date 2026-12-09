//! Backpack public perpetual metadata, indicative quotes and sorted depth.
use super::{util::*,GlobalVenueAdapter,TIMEOUT};
use crate::{global::{GlobalVenueId,InstrumentKind,MarketQuote,VenueSnapshot},http::PublicClient,types::Book,Config};
use anyhow::{ensure,Result};
use serde_json::Value;
use std::collections::BTreeMap;

const ROOT:&str="https://api.backpack.exchange/api/v1";
const DEPTH_LIMITS:[usize;7]=[5,10,20,50,100,500,1000];

pub struct BackpackPerpAdapter;

fn parts(symbol:&str)->Option<(&str,&str)>{
    let (base,quote)=symbol.strip_suffix("_PERP")?.rsplit_once('_')?;
    [base,quote].into_iter().all(|part|!part.is_empty()&&part.bytes().all(|b|b.is_ascii_alphanumeric()))
        .then_some((base,quote))
}

fn depth_limit(depth:usize)->usize{
    DEPTH_LIMITS.into_iter().find(|limit|*limit>=depth).unwrap_or(1000)
}

fn by_symbol(doc:&Value)->BTreeMap<&str,&Value>{
    rows(doc).iter().filter_map(|row|Some((row["symbol"].as_str()?,row))).collect()
}

fn parse_quotes(cfg:&Config,markets:&Value,marks:&Value,tickers:&Value)->VenueSnapshot{
    let id=GlobalVenueId::BackpackPerp;
    let venue=id.as_str();
    let marks=by_symbol(marks);
    let tickers=by_symbol(tickers);
    snapshot(venue,rows(markets).iter().filter_map(|row|{
        if row["marketType"]!="PERP" || row["orderBookState"]!="Open" { return None; }
        let symbol=row["symbol"].as_str()?;
        let (base,denom)=parts(symbol)?;
        if row["baseSymbol"]!=base || row["quoteSymbol"]!=denom { return None; }
        let mark=marks.get(symbol);
        let ticker=tickers.get(symbol);
        let mark_price=mark.and_then(|row|positive(&row["markPrice"]));
        let indicative=mark_price.or_else(||ticker.and_then(|row|positive(&row["lastPrice"])))?;
        let mut q=quote(cfg,id,venue,symbol,denom,InstrumentKind::Perpetual,indicative,indicative)?;
        q.executable_top=false;
        q.mark_price=mark_price;
        q.index_price=mark.and_then(|row|positive(&row["indexPrice"]));
        q.funding_rate_period=mark.and_then(|row|number(&row["fundingRate"]));
        q.funding_interval_hours=positive(&row["fundingInterval"]).map(|ms|ms/3_600_000.).filter(|hours|*hours>0.);
        q.quote_volume_24h=ticker.and_then(|row|number(&row["quoteVolume"]));
        q.taker_bps=Some(q.venue_id.default_taker_fee_bps());
        q.maker_bps=Some(2.);
        Some(q)
    }))
}

fn parse_book(doc:&Value)->Result<Book>{
    normalize_book(&doc["bids"],&doc["asks"],"px","sz",None)
}

impl GlobalVenueAdapter for BackpackPerpAdapter{
    fn id(&self)->GlobalVenueId{GlobalVenueId::BackpackPerp}
    fn fetch_snapshot(&self,cfg:&Config,client:&PublicClient)->Result<VenueSnapshot>{
        let markets=client.get_json(&format!("{ROOT}/markets"),TIMEOUT)?;
        ensure!(markets.is_array(),"invalid Backpack markets response");
        let marks=client.get_json(&format!("{ROOT}/markPrices"),TIMEOUT).unwrap_or(Value::Null);
        let tickers=client.get_json(&format!("{ROOT}/tickers"),TIMEOUT).unwrap_or(Value::Null);
        ensure!(marks.is_array() || tickers.is_array(),"Backpack mark and ticker feeds unavailable");
        Ok(parse_quotes(cfg,&markets,&marks,&tickers))
    }
    fn fetch_l2_book(&self,client:&PublicClient,quote:&MarketQuote,depth:usize)->Result<Book>{
        let symbol=&quote.raw_symbol;
        super::fetch_depth(self,quote,depth,parts(symbol).is_some(),||{
            let limit=depth_limit(depth);
            let doc=client.get_json(&format!("{ROOT}/depth?symbol={symbol}&limit={limit}"),TIMEOUT)?;
            parse_book(&doc)
        })
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use serde_json::json;

    #[test]
    fn filters_markets_and_joins_mark_or_last_price()->Result<()>{
        let cfg=crate::config::load_config(None)?;
        let markets=json!([
            {"symbol":"SOL_USDC_PERP","baseSymbol":"SOL","quoteSymbol":"USDC","marketType":"PERP","orderBookState":"Open","fundingInterval":3600000},
            {"symbol":"BTC_USDC_PERP","baseSymbol":"BTC","quoteSymbol":"USDC","marketType":"PERP","orderBookState":"Open","fundingInterval":0},
            {"symbol":"ETH_USDC_PERP","baseSymbol":"ETH","quoteSymbol":"USDC","marketType":"PERP","orderBookState":"Closed","fundingInterval":7200000},
            {"symbol":"SOL_USDC","marketType":"SPOT","orderBookState":"Open"},
            {"symbol":"SKHYNIX_USDC_PERP","baseSymbol":"SKHYNIX","quoteSymbol":"USDC","marketType":"PERP","orderBookState":"Open"},
            {"symbol":"SKHX_USDC_PERP","baseSymbol":"SKHX","quoteSymbol":"USDC","marketType":"PERP","orderBookState":"Open"},
            {"symbol":"SKHY_USDC_PERP","baseSymbol":"SKHY","quoteSymbol":"USDC","marketType":"PERP","orderBookState":"Open"}
        ]);
        let marks=json!([{"symbol":"SOL_USDC_PERP","markPrice":"101","indexPrice":"100.9","fundingRate":"-0.0002"},
            {"symbol":"ETH_USDC_PERP","markPrice":"101"},{"symbol":"SKHYNIX_USDC_PERP","markPrice":"101"},
            {"symbol":"SKHX_USDC_PERP","markPrice":"101"},{"symbol":"SKHY_USDC_PERP","markPrice":"101"}]);
        let tickers=json!([{"symbol":"SOL_USDC_PERP","lastPrice":"100","quoteVolume":"1234"},
            {"symbol":"BTC_USDC_PERP","lastPrice":"47612","quoteVolume":"4567"}]);
        let out=parse_quotes(&cfg,&markets,&marks,&tickers);
        assert_eq!(out.quotes.len(),2);
        let sol=&out.quotes[0];
        assert_eq!((&*sol.canonical_asset,&*sol.quote_currency),("SOL","USDC"));
        assert!(!sol.executable_top && sol.has_l2_book);
        assert_eq!((sol.bid,sol.ask,sol.quote_volume_24h),(101.,101.,Some(1234.)));
        assert_eq!((sol.funding_rate_period,sol.funding_interval_hours),(Some(-0.0002),Some(1.)));
        assert_eq!((sol.taker_bps,sol.maker_bps),(Some(5.),Some(2.)));
        let btc=&out.quotes[1];
        assert_eq!((&*btc.canonical_asset,btc.bid,btc.mark_price,btc.funding_interval_hours),("BTC",47612.,None,None));
        Ok(())
    }

    #[test]
    fn sorts_books_before_depth_truncation_and_rounds_request_tiers()->Result<()>{
        let book=parse_book(&json!({"bids":[["99","2"],["100","3"]],"asks":[["102","4"],["101","5"]]}))?;
        assert_eq!((book.bid(),book.ask(),book.bids[0].sz_base),(Some(100.),Some(101.),3.));
        for (request,expected) in [(1,5),(5,5),(6,10),(11,20),(21,50),(51,100),(101,500),(501,1000),(1001,1000)]{
            assert_eq!(depth_limit(request),expected);
        }
        Ok(())
    }
}
