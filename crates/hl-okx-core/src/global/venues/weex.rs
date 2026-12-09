//! WEEX V3 linear perpetual quotes and decimal base-quantity depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{
    global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;

const MAX_QUOTE_SKEW_MS: u64 = 60_000;
const ROOT: &str = "https://api-contract.weex.com/capi/v3/market";
pub struct WeexPerpAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("USDT").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn parse(cfg: &Config, info: &Value, tickers: &Value, premiums: &Value) -> Result<VenueSnapshot> {
    let meta: BTreeMap<_, _> = info["symbols"].as_array().context("missing WEEX instruments")?
        .iter().filter_map(|r| Some((r["symbol"].as_str()?, r))).collect();
    let premium: BTreeMap<_, _> = premiums.as_array().context("missing WEEX premium index")?
        .iter().filter_map(|r| Some((r["symbol"].as_str()?, r))).collect();
    let ticks = tickers.as_array().context("missing WEEX book tickers")?;
    let id = GlobalVenueId::WeexPerp;
    Ok(snapshot(id.as_str(), ticks.iter().filter_map(|row| {
        let symbol = row["symbol"].as_str()?;
        let m = meta.get(symbol)?;
        let p = premium.get(symbol)?;
        let ticker_ts = row["time"].as_i64()?;
        let premium_ts = p["time"].as_i64()?;
        // WEEX can serve old BBO and depth alongside a current premium index.
        if ticker_ts <= 0 || premium_ts <= 0 || ticker_ts.abs_diff(premium_ts) > MAX_QUOTE_SKEW_MS {
            return None;
        }
        if m["contractType"] != "PERPETUAL" || m["forwardContractFlag"] != true
            || m["quoteAsset"] != "USDT" || m["marginAsset"] != "USDT" || m["baseAsset"] != base(symbol)? {
            return None;
        }
        let mut q = quote(cfg, id, id.as_str(), symbol, "USDT", InstrumentKind::Perpetual,
            positive(&row["bidPrice"])?, positive(&row["askPrice"])?)?;
        q.mark_price = Some(positive(&p["markPrice"])?);
        q.index_price = Some(positive(&p["indexPrice"])?);
        q.funding_rate_period = Some(number(&p["forecastFundingRate"])?);
        q.funding_interval_hours = Some(positive(&p["collectCycle"])? / 60.);
        q.taker_bps = decimal_bps(&m["takerFeeRate"]);
        q.maker_bps = decimal_bps(&m["makerFeeRate"]);
        q.ts_ms = Some(ticker_ts);
        Some(q)
    })))
}

fn book(doc: &Value) -> Result<Book> {
    ensure!(doc.get("code").is_none(), "WEEX depth request failed: {}", doc["msg"]);
    // V3 depth returns base quantity, like its book ticker, even for markets
    // publishing a separate contract value in exchangeInfo.
    normalize_book(&doc["bids"], &doc["asks"], "price", "size", doc["T"].as_i64())
}

impl GlobalVenueAdapter for WeexPerpAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::WeexPerp }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let info = client.get_json(&format!("{ROOT}/exchangeInfo"), TIMEOUT)?;
        let ticks = client.get_json(&format!("{ROOT}/ticker/bookTicker"), TIMEOUT)?;
        let premiums = client.get_json(&format!("{ROOT}/premiumIndex"), TIMEOUT)?;
        parse(cfg, &info, &ticks, &premiums)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            let limit = if depth <= 15 {15} else {200};
            book(&client.get_json(&format!("{ROOT}/depth?symbol={symbol}&limit={limit}"), TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn joins_bulk_quotes_and_does_not_scale_base_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let assets = ["BTC","1000PEPE","CSOPSKHYNIX2S","SKHXTEST","SKHYTEST","ETH","SOL","PI"];
        let info = json!({"symbols":assets.map(|a| json!({"symbol":format!("{a}USDT"),"contractType":"PERPETUAL",
            "forwardContractFlag":true,"quoteAsset":"USDT","marginAsset":"USDT","baseAsset":a,
            "contractVal":0.0001,"makerFeeRate":0.0002,"takerFeeRate":0.0008}))});
        let ticks = json!(assets.map(|a| json!({"symbol":format!("{a}USDT"),"time":if a=="PI" { 1782463135565_i64 } else { 1796796725698_i64 },"bidPrice":"47500",
            "askPrice":if a=="ETH" {"47400"} else {"47501"}})));
        let premium = json!(assets.map(|a| json!({"symbol":format!("{a}USDT"),"time":1796796725698_i64,"markPrice":"47501",
            "indexPrice":"47502","forecastFundingRate":"-0.0002","lastFundingRate":"0.0001",
            "collectCycle":if a=="SOL" {0} else {480}})));
        let quotes = parse(&cfg,&info,&ticks,&premium)?.quotes;
        assert_eq!(quotes.len(),2);
        assert_eq!(quotes[1].canonical_asset,"1000PEPE");
        assert_eq!(quotes[0].funding_interval_hours,Some(8.));
        assert_eq!(quotes[0].funding_rate_period,Some(-0.0002));
        assert_eq!(quotes[0].taker_bps,Some(8.));
        let b = book(&json!({"bids":[["47500","0.3"]],"asks":[["47501","0.3"]]}))?;
        assert!((vwap_fill_price(&b.asks,10_000.).context("missing fill")?.average_price - 47501.).abs() < 1e-9);
        assert!(book(&json!({"bids":[[20,1]],"asks":[[19,1]]})).is_err());
        Ok(())
    }
}
