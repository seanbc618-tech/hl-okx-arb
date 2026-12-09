//! Bitget USDT perpetual tickers, bulk funding, and unmerged public depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient,
    types::Book, Config};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::BTreeMap;

const ROOT: &str = "https://api.bitget.com/api/v2/mix/market";
const PRODUCT: &str = "USDT-FUTURES";

pub struct BitgetPerpAdapter;

fn is_linear(symbol: &str) -> bool {
    symbol.strip_suffix("USDT").is_some_and(|base| !base.is_empty() && base.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn parse_quotes(cfg: &Config, ticker: &Value, bulk: &Value) -> VenueSnapshot {
    let id = GlobalVenueId::BitgetPerp;
    let venue = id.as_str();
    let funding: BTreeMap<_,_> = (bulk["code"] == "00000").then_some(rows(&bulk["data"]))
        .into_iter().flatten().filter_map(|row| Some((row["symbol"].as_str()?,row))).collect();
    snapshot(venue, rows(&ticker["data"]).iter().filter_map(|row| {
        let symbol = row["symbol"].as_str()?;
        if !is_linear(symbol) { return None; }
        let mut q = quote(cfg,id,venue,symbol,"USDT",InstrumentKind::Perpetual,
            positive(&row["bidPr"])?,positive(&row["askPr"])?)?;
        q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
        q.maker_bps = Some(2.);
        q.mark_price = positive(&row["markPrice"]);
        q.index_price = positive(&row["indexPrice"]);
        let rates = funding.get(symbol);
        q.funding_rate_period = rates.and_then(|funding| number(&funding["fundingRate"]))
            .or_else(|| number(&row["fundingRate"]));
        q.funding_interval_hours = rates.and_then(|funding| positive(&funding["fundingRateInterval"]));
        q.quote_volume_24h = number(&row["usdtVolume"]);
        q.open_interest = number(&row["holdingAmount"]).or_else(||number(&row["openInterest"]));
        q.ts_ms = row["ts"].as_i64().or_else(|| row["ts"].as_str()?.parse().ok());
        Some(q)
    }))
}

fn parse_book(response: &Value) -> Result<Book> {
    ensure!(response["code"] == "00000", "Bitget depth request failed");
    let book = &response["data"];
    let ts = book["ts"].as_i64().or_else(|| book["ts"].as_str()?.parse().ok());
    normalize_book(&book["bids"],&book["asks"],"px","sz",ts)
}

// The merge-depth endpoint accepts only its published depth tiers.
fn depth_limit(depth: usize) -> &'static str {
    match depth { 0..=1 => "1", 2..=5 => "5", 6..=15 => "15", 16..=50 => "50", _ => "max" }
}

impl GlobalVenueAdapter for BitgetPerpAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::BitgetPerp }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let value = client.get_json(&format!("{ROOT}/tickers?productType={PRODUCT}"),TIMEOUT)?;
        ensure!(value["code"] == "00000", "Bitget ticker discovery failed");
        let funding = client.get_json(&format!("{ROOT}/current-fund-rate?productType={PRODUCT}"),TIMEOUT)
            .unwrap_or(Value::Null);
        Ok(parse_quotes(cfg,&value,&funding))
    }
    fn fetch_l2_book(&self, client: &PublicClient, quote: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self,quote,depth,is_linear(symbol),|| {
            let limit = depth_limit(depth);
            let response = client.get_json(&format!("{ROOT}/merge-depth?productType={PRODUCT}&symbol={symbol}&precision=scale0&limit={limit}"),TIMEOUT)?;
            parse_book(&response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn joins_bulk_funding_and_preserves_unknown_periods() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let row = |symbol, ask| json!({"symbol":symbol,"bidPr":"100","askPr":ask,"markPrice":"101",
            "indexPrice":"100.5","fundingRate":"0.0002","usdtVolume":"5000","holdingAmount":"42"});
        let ticker = json!({"code":"00000","data":[row("BTCUSDT","101"),row("ETHUSDT","102"),row("SOLUSDT","101"),
            row("AAVEUSDT","0"),row("SKHYNIXAUSDT","101"),row("SKHXUSDT","101"),row("SKHYUSDT","101")]});
        let bulk = json!({"code":"00000","data":[
            {"symbol":"BTCUSDT","fundingRate":"0.000068","fundingRateInterval":"8"},
            {"symbol":"ETHUSDT","fundingRate":"-0.0001","fundingRateInterval":"NaN"}
        ]});
        let result = parse_quotes(&cfg,&ticker,&bulk);
        assert_eq!(result.quotes.len(),3);
        let btc = &result.quotes[0];
        assert_eq!((&*btc.canonical_asset,&*btc.quote_currency),("BTC","USDT"));
        assert_eq!((btc.taker_bps,btc.maker_bps),(Some(6.),Some(2.)));
        assert_eq!((btc.funding_rate_period,btc.funding_interval_hours),(Some(0.000068),Some(8.)));
        assert_eq!((btc.quote_volume_24h,btc.open_interest),(Some(5000.),Some(42.)));
        assert_eq!(result.quotes[1].funding_rate_period,Some(-0.0001));
        assert_eq!(result.quotes[2].funding_rate_period,Some(0.0002));
        assert!(result.quotes[1..].iter().all(|q|q.funding_interval_hours.is_none()));
        assert_eq!(depth_limit(20),"50");
        let book = parse_book(&json!({"code":"00000","data":{"bids":[[100,2.0]],"asks":[["101","3"]],"ts":"123"}}))?;
        assert_eq!((book.bid(),book.asks[0].sz_base,book.ts_ms),(Some(100.),3.,Some(123)));
        Ok(())
    }
}
