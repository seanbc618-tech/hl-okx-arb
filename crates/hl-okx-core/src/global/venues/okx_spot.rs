//! OKX USDT spot discovery and base-quantity depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;

pub(super) const ROOT: &str = "https://www.okx.com/api/v5/market";
pub struct OkxSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("-USDT").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn data(doc: &Value) -> Result<&[Value]> {
    ensure!(doc["code"] == "0", "OKX spot request failed: {}", doc["msg"]);
    doc["data"].as_array().map(Vec::as_slice).context("missing OKX spot data")
}

fn parse(cfg: &Config, doc: &Value) -> Result<VenueSnapshot> {
    let id = GlobalVenueId::OkxSpot;
    Ok(snapshot(id.as_str(), data(doc)?.iter().filter_map(|r| {
        let symbol = r["instId"].as_str()?;
        let mut q = spot_quote(cfg,id,symbol,base(symbol)?, "USDT",positive(&r["bidPx"])?,positive(&r["askPx"])?)?;
        q.ts_ms = r["ts"].as_str().and_then(|ts| ts.parse().ok());
        Some(q)
    })))
}

fn book(doc: &Value) -> Result<Book> {
    let b = data(doc)?.first().context("missing OKX spot book")?;
    normalize_book(&b["bids"], &b["asks"], "px", "sz", b["ts"].as_str().and_then(|ts| ts.parse().ok()))
}

impl GlobalVenueAdapter for OkxSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::OkxSpot }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg, &client.get_json(&format!("{ROOT}/tickers?instType=SPOT"), TIMEOUT)?)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            let size = depth.clamp(50,400);
            book(&client.get_json(&format!("{ROOT}/books?instId={symbol}&sz={size}"), TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strict_spot_quote_and_base_unit_book() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let entries = [("BTC-USDT","102"),("ETH-USDT","100"),("BTC-USDC","102"),
            ("SKHYNIXTEST-USDT","102"),("CSOPSKHYNIX2S-USDT","102"),("SKHY-USDT","102"),("SKHX-USDT","102")];
        let doc = json!({"code":"0","data":entries.map(|(id,ask)|json!({"instId":id,"bidPx":"100","askPx":ask,"ts":"123"}))});
        let q = parse(&cfg,&doc)?.quotes;
        assert_eq!(q.len(),1);
        assert_eq!(q[0].mark_price,Some(101.));
        assert_eq!(q[0].funding_interval_hours,None);
        let b = book(&json!({"code":"0","data":[{"ts":"123","bids":[["100","2","0","1"]],"asks":[["102","3","0","1"]]}]}))?;
        assert_eq!(b.ts_ms,Some(123));
        assert_eq!(b.bids[0].sz_base,2.);
        Ok(())
    }
}
