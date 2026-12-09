//! Bybit public linear perpetual tickers and order books.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient,
    types::Book, Config};
use anyhow::{ensure, Result};
use serde_json::Value;

const ROOT: &str = "https://api.bybit.com/v5/market";

pub struct BybitPerpAdapter;

fn currency(symbol: &str) -> Option<&'static str> {
    ["USDT","USDC"].into_iter().find(|quote| symbol.strip_suffix(quote)
        .is_some_and(|base| !base.is_empty() && base.bytes().all(|b| b.is_ascii_alphanumeric())))
}

fn parse_quotes(cfg: &Config, response: &Value) -> VenueSnapshot {
    let id = GlobalVenueId::BybitPerp;
    let venue = id.as_str();
    snapshot(venue, rows(&response["result"]["list"]).iter().filter_map(|row| {
        let raw = row["symbol"].as_str()?;
        let mut q = quote(cfg,id,venue,raw,currency(raw)?,InstrumentKind::Perpetual,
            positive(&row["bid1Price"])?,positive(&row["ask1Price"])?)?;
        q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
        q.maker_bps = Some(2.);
        q.mark_price = positive(&row["markPrice"]);
        q.index_price = positive(&row["indexPrice"]);
        q.funding_rate_period = number(&row["fundingRate"]);
        q.funding_interval_hours = positive(&row["fundingIntervalHour"]);
        q.quote_volume_24h = number(&row["turnover24h"]);
        q.open_interest = number(&row["openInterestValue"]);
        q.ts_ms = response["time"].as_i64();
        Some(q)
    }))
}

fn parse_book(symbol: &str, response: &Value) -> Result<Book> {
    let book = &response["result"];
    ensure!(response["retCode"] == 0 && book["s"] == symbol, "invalid Bybit book response");
    normalize_book(&book["b"],&book["a"],"px","sz",book["ts"].as_i64())
}

impl GlobalVenueAdapter for BybitPerpAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::BybitPerp }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let value = client.get_json(&format!("{ROOT}/tickers?category=linear"),TIMEOUT)?;
        ensure!(value["retCode"] == 0, "Bybit ticker discovery failed");
        Ok(parse_quotes(cfg,&value))
    }
    fn fetch_l2_book(&self, client: &PublicClient, quote: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self,quote,depth,currency(symbol).is_some(),|| {
            let limit = depth.min(1000);
            let value = client.get_json(&format!("{ROOT}/orderbook?category=linear&symbol={symbol}&limit={limit}"),TIMEOUT)?;
            parse_book(symbol,&value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn linear_tickers_keep_only_published_funding_intervals() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let row = |symbol, ask, interval| json!({"symbol":symbol,"bid1Price":"100","ask1Price":ask,
            "markPrice":"101","indexPrice":"100.5","fundingRate":"-0.0001",
            "fundingIntervalHour":interval,"turnover24h":"2000","openInterestValue":"300"});
        let out = parse_quotes(&cfg,&json!({"retCode":0,"time":42,"result":{"list":[
            row("BTCUSDT","101",json!("4")),row("ETHUSDC","102",Value::Null),row("SOLUSDT","102",json!(0)),
            row("BTCUSDT-27MAR","101",json!("8")),row("BTCUSD","101",json!("8")),
            row("AAVEUSDT","99",json!(8)),row("SKHYNIXAUSDT","101",json!(1)),
            row("SKHXUSDT","101",json!(1)),row("SKHYUSDC","101",json!(1))
        ]}}));
        assert_eq!(out.quotes.len(),3);
        let btc = &out.quotes[0];
        assert_eq!((&*btc.canonical_asset,&*btc.quote_currency),("BTC","USDT"));
        assert_eq!((btc.taker_bps,btc.maker_bps),(Some(5.5),Some(2.)));
        assert_eq!((btc.funding_rate_period,btc.funding_interval_hours),(Some(-0.0001),Some(4.)));
        assert_eq!((btc.quote_volume_24h,btc.open_interest),(Some(2000.),Some(300.)));
        assert_eq!(out.quotes[1].quote_currency,"USDC");
        assert!(out.quotes[1..].iter().all(|q|q.funding_interval_hours.is_none()));
        let book = parse_book("BTCUSDT",&json!({"retCode":0,"result":{"s":"BTCUSDT","b":[["100","2"]],"a":[["101","3"]],"ts":123}}))?;
        assert_eq!((book.bid(),book.asks[0].sz_base,book.ts_ms),(Some(100.),3.,Some(123)));
        Ok(())
    }
}
