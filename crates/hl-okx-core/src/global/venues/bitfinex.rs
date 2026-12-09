//! Bitfinex USDT perpetual market data and signed base-unit depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{
    global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const ROOT: &str = "https://api-pub.bitfinex.com/v2";
pub struct BitfinexPerpAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_prefix('t')?.strip_suffix("F0:USTF0")
        .filter(|s| !s.is_empty() && !s.starts_with("TEST") && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn parse(cfg: &Config, statuses: &Value, tickers: &Value) -> Result<VenueSnapshot> {
    let id = GlobalVenueId::BitfinexPerp;
    let statuses: BTreeMap<_, _> = statuses.as_array().context("missing Bitfinex derivatives status")?
        .iter().filter_map(|r| Some((r[0].as_str()?, r))).collect();
    let ticks = tickers.as_array().context("missing Bitfinex tickers")?;
    Ok(snapshot(id.as_str(), ticks.iter().filter_map(|t| {
        let symbol = t[0].as_str()?;
        base(symbol)?;
        let status = statuses.get(symbol)?;
        let mut q = quote(cfg, id, id.as_str(), symbol, "USDT", InstrumentKind::Perpetual,
            positive(&t[1])?, positive(&t[3])?)?;
        // The published mark is based on the Bitfinex Composite Index.
        q.mark_price = Some(positive(&status[15])?);
        q.index_price = q.mark_price;
        q.funding_rate_period = Some(number(&status[12])?);
        q.funding_interval_hours = Some(8.);
        q.ts_ms = status[1].as_i64();
        q.taker_bps = Some(id.default_taker_fee_bps());
        q.maker_bps = Some(0.);
        Some(q)
    })))
}

pub(super) fn book(doc: &Value) -> Result<Book> {
    let mut bids = Vec::new();
    let mut asks = Vec::new();
    for row in doc.as_array().context("missing Bitfinex book levels")? {
        if let (Some(price), Some(_), Some(amount)) =
            (positive(&row[0]), positive(&row[1]), number(&row[2]))
        {
            if amount > 0. {
                bids.push(json!([price, amount]));
            } else if amount < 0. {
                asks.push(json!([price, -amount]));
            }
        }
    }
    normalize_book(&Value::Array(bids), &Value::Array(asks), "price", "amount", None)
}

impl GlobalVenueAdapter for BitfinexPerpAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::BitfinexPerp }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let status = client.get_json(&format!("{ROOT}/status/deriv?keys=ALL"), TIMEOUT)?;
        let tickers = client.get_json(&format!("{ROOT}/tickers?symbols=ALL"), TIMEOUT)?;
        parse(cfg, &status, &tickers)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            let limit = if depth <= 25 { 25 } else { 100 };
            book(&client.get_json(&format!("{ROOT}/book/{symbol}/P0?len={limit}"), TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_hour_rate_and_signed_base_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let symbols = ["tBTCF0:USTF0", "t1000PEPEF0:USTF0", "tCSOPSKHYNIX2LF0:USTF0",
            "tSKHYF0:USTF0", "tTESTBTCF0:USTF0", "tETHF0:USTF0"];
        let status = json!(symbols.map(|s| json!([s,1000,null,47500,47400,null,0,null,3000,0.07,3,null,-0.0002,null,null,47501])));
        let tick = json!(symbols.map(|s| json!([s,47500,1,if s=="tETHF0:USTF0" {47499} else {47502}])));
        let snap = parse(&cfg, &status, &tick)?;
        assert_eq!(snap.quotes.len(), 2);
        assert_eq!(snap.quotes[1].canonical_asset, "1000PEPE");
        assert_eq!(snap.quotes[0].funding_rate_period, Some(-0.0002));
        assert_eq!(snap.quotes[0].funding_interval_hours, Some(8.));
        assert_eq!(snap.quotes[0].index_price, Some(47501.));
        let b = book(&json!([[47500,2,0.3],[47502,2,-0.3],[47501,0,-10]]))?;
        assert!((vwap_fill_price(&b.asks, 10_000.).context("missing fill")?.average_price - 47502.).abs() < 1e-9);
        assert!(book(&json!([[47500,2,0.3]])).is_err());
        Ok(())
    }
}
