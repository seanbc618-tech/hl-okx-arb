//! Extended public USD perpetual market data and base-unit depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{
    global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;

const ROOT: &str = "https://api.starknet.extended.exchange/api/v1/info";
pub struct ExtendedPerpAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("-USD").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn data(doc: &Value) -> Result<&Value> {
    ensure!(doc["status"] == "OK", "Extended request failed");
    Ok(&doc["data"])
}

fn parse(cfg: &Config, doc: &Value) -> Result<VenueSnapshot> {
    let id = GlobalVenueId::ExtendedPerp;
    let rows = data(doc)?.as_array().context("missing Extended markets")?;
    Ok(snapshot(id.as_str(), rows.iter().filter_map(|r| {
        let symbol = r["name"].as_str()?;
        if r["type"] != "PERPETUAL" || r["category"] != "Crypto" || r["active"] != true
            || r["status"] != "ACTIVE" || r["isRfq"] == true || r["isOffHours"] == true
            || r["collateralAssetName"] != "USD" || r["assetName"] != base(symbol)?
        {
            return None;
        }
        let stats = &r["marketStats"];
        let mut q = quote(cfg, id, id.as_str(), symbol, "USD", InstrumentKind::Perpetual,
            positive(&stats["bidPrice"])?, positive(&stats["askPrice"])?)?;
        q.mark_price = Some(positive(&stats["markPrice"])?);
        q.index_price = Some(positive(&stats["indexPrice"])?);
        q.funding_rate_period = Some(number(&stats["fundingRate"])?);
        q.funding_interval_hours = Some(1.);
        q.taker_bps = Some(id.default_taker_fee_bps());
        q.maker_bps = Some(0.);
        q.quote_volume_24h = positive(&stats["dailyVolume"]);
        Some(q)
    })))
}

fn book(doc: &Value, symbol: &str) -> Result<Book> {
    let data = data(doc)?;
    ensure!(data["market"] == symbol, "unexpected Extended book symbol");
    normalize_book(&data["bid"], &data["ask"], "price", "qty", None)
}

impl GlobalVenueAdapter for ExtendedPerpAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::ExtendedPerp }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        parse(cfg, &client.get_json(&format!("{ROOT}/markets"), TIMEOUT)?)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            book(&client.get_json(&format!("{ROOT}/markets/{symbol}/orderbook"), TIMEOUT)?, symbol)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hourly_funding_and_base_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let market = |asset: &str, ask| json!({
            "name":format!("{asset}-USD"), "type":"PERPETUAL","category":"Crypto",
            "active":true,"status":"ACTIVE","assetName":asset,"collateralAssetName":"USD",
            "marketStats":{"bidPrice":"47500","askPrice":ask,"markPrice":"47501","indexPrice":"47502","fundingRate":"-0.00002"}
        });
        let doc = json!({"status":"OK","data":[market("BTC","47501"),market("1000PEPE","47501"),
            market("CSOPSKHYNIX2S","47501"),market("SKHX","47501"),market("ETH","47400")]});
        let snap = parse(&cfg, &doc)?;
        assert_eq!(snap.quotes.len(), 2);
        assert_eq!(snap.quotes[1].canonical_asset, "1000PEPE");
        assert_eq!(snap.quotes[0].funding_interval_hours, Some(1.));
        assert_eq!(snap.quotes[0].funding_rate_period, Some(-0.00002));
        let depth = json!({"status":"OK","data":{"market":"BTC-USD",
            "bid":[{"price":"47500","qty":"0.3"}],"ask":[{"price":"47501","qty":"0.3"}]}});
        let b = book(&depth, "BTC-USD")?;
        assert!((vwap_fill_price(&b.asks, 10_000.).context("missing fill")?.average_price - 47501.).abs() < 1e-9);
        assert!(book(&depth, "ETH-USD").is_err());
        Ok(())
    }
}
