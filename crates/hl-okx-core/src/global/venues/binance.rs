//! Binance USDⓈ-M linear perpetual discovery and base-unit depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{
    global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::BTreeMap;

const ROOT: &str = "https://fapi.binance.com/fapi/v1";
pub struct BinancePerpAdapter;

fn currency(symbol: &str) -> Option<&'static str> {
    ["USDT", "USDC"].into_iter().find(|quote| {
        symbol
            .strip_suffix(quote)
            .is_some_and(|base| !base.is_empty() && base.bytes().all(|c| c.is_ascii_alphanumeric()))
    })
}

fn by_symbol(rows: &[Value]) -> BTreeMap<&str, &Value> {
    rows.iter()
        .filter_map(|r| Some((r["symbol"].as_str()?, r)))
        .collect()
}

fn parse(
    cfg: &Config,
    info: &Value,
    tickers: &Value,
    marks: &Value,
    funding: &Value,
) -> VenueSnapshot {
    let id = GlobalVenueId::BinancePerp;
    let meta = by_symbol(rows(&info["symbols"]));
    let marks = by_symbol(rows(marks));
    let funding = by_symbol(rows(funding));
    snapshot(
        id.as_str(),
        rows(tickers).iter().filter_map(|r| {
            let symbol = r["symbol"].as_str()?;
            let quote_ccy = currency(symbol)?;
            let m = meta.get(symbol)?;
            if m["contractType"] != "PERPETUAL"
                || m["status"] != "TRADING"
                || m["quoteAsset"] != quote_ccy
            {
                return None;
            }
            let mark = marks.get(symbol)?;
            let mut q = quote(
                cfg,
                id,
                id.as_str(),
                symbol,
                quote_ccy,
                InstrumentKind::Perpetual,
                positive(&r["bidPrice"])?,
                positive(&r["askPrice"])?,
            )?;
            q.mark_price = positive(&mark["markPrice"]);
            q.index_price = positive(&mark["indexPrice"]);
            q.funding_rate_period = number(&mark["lastFundingRate"]);
            // fundingInfo enumerates explicit adjustments. Absent cadence stays unknown.
            q.funding_interval_hours = funding
                .get(symbol)
                .and_then(|f| positive(&f["fundingIntervalHours"]));
            q.taker_bps = Some(id.default_taker_fee_bps());
            q.maker_bps = Some(2.);
            q.ts_ms = r["time"].as_i64();
            Some(q)
        }),
    )
}

fn book(doc: &Value) -> Result<Book> {
    normalize_book(&doc["bids"], &doc["asks"], "px", "sz", doc["T"].as_i64())
}

impl GlobalVenueAdapter for BinancePerpAdapter {
    fn id(&self) -> GlobalVenueId {
        GlobalVenueId::BinancePerp
    }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let get = |path| client.get_json(&format!("{ROOT}/{path}"), TIMEOUT);
        let info = get("exchangeInfo")?;
        let tickers = get("ticker/bookTicker")?;
        let marks = get("premiumIndex")?;
        let funding = get("fundingInfo")?;
        ensure!(
            info["symbols"].is_array()
                && tickers.is_array()
                && marks.is_array()
                && funding.is_array(),
            "invalid Binance discovery response"
        );
        Ok(parse(cfg, &info, &tickers, &marks, &funding))
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, currency(symbol).is_some(), || {
            let limit = [5, 10, 20, 50, 100, 500, 1000]
                .into_iter()
                .find(|&n| n >= depth)
                .unwrap_or(1000);
            book(&client.get_json(
                &format!("{ROOT}/depth?symbol={symbol}&limit={limit}"),
                TIMEOUT,
            )?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    use serde_json::json;

    #[test]
    fn joins_linear_metadata_and_uses_base_unit_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let symbols = ["1000PEPEUSDT", "BTCUSDT", "SKHYUSDT", "ETHUSDT"];
        let meta:Vec<_>=symbols.iter().map(|s|json!({"symbol":s,"contractType":"PERPETUAL","status":"TRADING","quoteAsset":"USDT"})).collect();
        let ticks:Vec<_>=symbols.iter().map(|s|json!({"symbol":s,"bidPrice":"99","askPrice":if *s=="ETHUSDT" {"NaN"} else {"100"}})).collect();
        let marks:Vec<_>=symbols.iter().map(|s|json!({"symbol":s,"markPrice":"99.5","indexPrice":"99.6","lastFundingRate":"0.0001"})).collect();
        let shot = parse(
            &cfg,
            &json!({"symbols":meta}),
            &json!(ticks),
            &json!(marks),
            &json!([{"symbol":"1000PEPEUSDT","fundingIntervalHours":4}]),
        );
        assert_eq!(shot.quotes.len(), 2);
        let q = &shot.quotes[0];
        assert_eq!(q.canonical_asset, "1000PEPE");
        assert_eq!(
            (
                q.mark_price,
                q.index_price,
                q.funding_rate_period,
                q.funding_interval_hours
            ),
            (Some(99.5), Some(99.6), Some(0.0001), Some(4.))
        );
        assert!(shot.quotes[1].funding_interval_hours.is_none());
        let depth = book(&json!({"T":123,"bids":[["99","1000"]],"asks":[["100","200"]]}))?;
        let fill = vwap_fill_price(&depth.asks, 10_000.).context("missing fill")?;
        assert_eq!((fill.base_quantity, fill.average_price), (100., 100.));
        Ok(())
    }
}
