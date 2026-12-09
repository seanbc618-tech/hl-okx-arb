//! WhiteBIT USDT perpetual quotes and base-unit order books.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{
    global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;

const ROOT: &str = "https://whitebit.com/api/v4/public";
pub struct WhitebitPerpAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("_PERP").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn parse(cfg: &Config, doc: &Value) -> Result<VenueSnapshot> {
    ensure!(doc["success"] == true, "WhiteBIT futures request failed");
    let rows = doc["result"].as_array().context("missing WhiteBIT futures")?;
    let id = GlobalVenueId::WhitebitPerp;
    Ok(snapshot(id.as_str(), rows.iter().filter_map(|row| {
        let symbol = row["ticker_id"].as_str()?;
        if row["product_type"] != "Perpetual" || row["money_currency"] != "USDT"
            || row["stock_currency"] != base(symbol)? {
            return None;
        }
        let mut q = quote(cfg, id, id.as_str(), symbol, "USDT", InstrumentKind::Perpetual,
            positive(&row["bid"])?, positive(&row["ask"])?)?;
        q.mark_price = Some(positive(&row["mark_price"])?);
        q.index_price = Some(positive(&row["index_price"])?);
        q.funding_rate_period = Some(number(&row["funding_rate"])?);
        q.funding_interval_hours = Some(positive(&row["funding_interval_minutes"])? / 60.);
        q.taker_bps = Some(id.default_taker_fee_bps());
        q.quote_volume_24h = positive(&row["money_volume"]);
        Some(q)
    })))
}

fn book(doc: &Value, symbol: &str) -> Result<Book> {
    ensure!(doc["ticker_id"] == symbol, "unexpected WhiteBIT book symbol");
    normalize_book(&doc["bids"], &doc["asks"], "price", "size",
        doc["timestamp"].as_i64().and_then(|ts| ts.checked_mul(1000)))
}

impl GlobalVenueAdapter for WhitebitPerpAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::WhitebitPerp }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg, &client.get_json(&format!("{ROOT}/futures"), TIMEOUT)?)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            let limit = depth.min(100);
            book(&client.get_json(&format!("{ROOT}/orderbook/{symbol}?limit={limit}"), TIMEOUT)?, symbol)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn published_funding_minutes_and_base_unit_fill() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let row = |asset: &str, ask: f64, interval: u32| json!({
            "ticker_id":format!("{asset}_PERP"),"stock_currency":asset,"money_currency":"USDT",
            "product_type":"Perpetual","bid":47500,"ask":ask,"mark_price":47501,"index_price":47502,
            "funding_rate":"-0.0001","funding_interval_minutes":interval
        });
        let quotes = parse(&cfg, &json!({"success":true,"result":[row("BTC",47501.,480),
            row("1000PEPE",47501.,240),row("CSOPSKHYNIX2L",47501.,480),row("SKHXTEST",47501.,480),
            row("SKHYTEST",47501.,480),row("ETH",47400.,480),row("SOL",47501.,0)]}))?.quotes;
        assert_eq!(quotes.len(), 2);
        assert_eq!(quotes[1].canonical_asset, "1000PEPE");
        assert_eq!(crate::global::canonical_asset("BB_PERP", "whitebit_perp").as_deref(), Some("BB.CRYPTO"));
        assert_eq!(quotes[0].funding_interval_hours, Some(8.));
        assert_eq!(quotes[1].funding_interval_hours, Some(4.));
        assert_eq!(quotes[0].funding_rate_period, Some(-0.0001));
        let b = book(&json!({"ticker_id":"BTC_PERP","timestamp":100,"bids":[[47500,0.3]],"asks":[[47501,0.3]]}),"BTC_PERP")?;
        assert_eq!(b.ts_ms, Some(100000));
        assert!((vwap_fill_price(&b.asks, 10_000.).context("missing fill")?.average_price - 47501.).abs() < 1e-9);
        assert!(book(&json!({"ticker_id":"ETH_PERP"}),"BTC_PERP").is_err());
        Ok(())
    }
}
