//! BingX USDT perpetual quotes and base-asset order book depth.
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

const ROOT: &str = "https://open-api.bingx.com/openApi/swap/v2/quote";
pub struct BingxPerpAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol
        .strip_suffix("-USDT")
        .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric()))
}
fn data(doc: &Value) -> Result<&Value> {
    ensure!(doc["code"] == 0, "BingX request failed: {}", doc["msg"]);
    Ok(&doc["data"])
}
fn by_symbol(doc: &Value) -> Result<BTreeMap<&str, &Value>> {
    Ok(data(doc)?
        .as_array()
        .context("missing BingX market data")?
        .iter()
        .filter_map(|r| Some((r["symbol"].as_str()?, r)))
        .collect())
}

fn parse(cfg: &Config, meta: &Value, tick: &Value, premium: &Value) -> Result<VenueSnapshot> {
    let meta = by_symbol(meta)?;
    let rates = by_symbol(premium)?;
    let tickers = data(tick)?.as_array().context("missing BingX tickers")?;
    let id = GlobalVenueId::BingxPerp;
    Ok(snapshot(
        id.as_str(),
        tickers.iter().filter_map(|r| {
            let symbol = r["symbol"].as_str()?;
            let underlying = base(symbol)?;
            let m = meta.get(symbol)?;
            if m["status"] != 1 || m["asset"] != underlying || m["currency"] != "USDT" {
                return None;
            }
            let f = rates.get(symbol)?;
            let mut q = quote(
                cfg,
                id,
                id.as_str(),
                symbol,
                "USDT",
                InstrumentKind::Perpetual,
                positive(&r["bidPrice"])?,
                positive(&r["askPrice"])?,
            )?;
            q.mark_price = Some(positive(&f["markPrice"])?);
            q.index_price = Some(positive(&f["indexPrice"])?);
            q.funding_rate_period = Some(number(&f["lastFundingRate"])?);
            q.funding_interval_hours = Some(positive(&f["fundingIntervalHours"])?);
            q.taker_bps = decimal_bps(&m["takerFeeRate"]);
            q.maker_bps = decimal_bps(&m["makerFeeRate"]);
            q.quote_volume_24h = positive(&r["quoteVolume"]);
            q.ts_ms = r["closeTime"].as_i64();
            Some(q)
        }),
    ))
}

fn book(doc: &Value) -> Result<Book> {
    let d = data(doc)?;
    // This endpoint already quotes base units; contracts.size is not a multiplier here.
    normalize_book(&d["bids"], &d["asks"], "px", "sz", d["T"].as_i64())
}

impl GlobalVenueAdapter for BingxPerpAdapter {
    fn id(&self) -> GlobalVenueId {
        GlobalVenueId::BingxPerp
    }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let get = |path| client.get_json(&format!("{ROOT}/{path}"), TIMEOUT);
        parse(
            cfg,
            &get("contracts")?,
            &get("ticker")?,
            &get("premiumIndex")?,
        )
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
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
    use serde_json::json;

    #[test]
    fn keeps_cadence_scaled_symbols_and_base_quantities() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let wrap = |rows| json!({"code":0,"data":rows});
        let instruments = [
            ("BTC-USDT", "BTC"),
            ("1000PEPE-USDT", "1000PEPE"),
            ("SKHX-USDT", "SKHX"),
            ("NCSKSKHYNIX2USD-USDT", "NCSKSKHYNIX2USD"),
            ("ETH-USDT", "ETH"),
        ];
        let meta=wrap(json!(instruments.map(|(symbol,asset)|json!({"symbol":symbol,"asset":asset,"currency":"USDT","status":1,"size":"0.0001"}))));
        let tick=wrap(json!(instruments.map(|(symbol,_)|json!({"symbol":symbol,"bidPrice":"47506.3","askPrice":if symbol=="ETH-USDT"{"NaN"}else{"47506.4"}}))));
        let premium=wrap(json!(instruments.map(|(symbol,_)|json!({"symbol":symbol,"markPrice":"47506.5","indexPrice":"47529.5","lastFundingRate":"-0.000002","fundingIntervalHours":8}))));
        let shot = parse(&cfg, &meta, &tick, &premium)?;
        assert_eq!(shot.quotes.len(), 2);
        assert_eq!(shot.quotes[1].canonical_asset, "1000PEPE");
        assert_eq!(shot.quotes[0].funding_interval_hours, Some(8.));
        assert_eq!(shot.quotes[0].funding_rate_period, Some(-0.000002));
        let b = book(&wrap(
            json!({"bids":[["47506.3","16.1578"]],"asks":[["47506.4","3.0191"]]}),
        ))?;
        assert_eq!(b.bids[0].sz_base, 16.1578);
        assert!(
            (vwap_fill_price(&b.bids, 10_000.)
                .context("missing fill")?
                .average_price
                - 47506.3)
                .abs()
                < 1e-9
        );
        assert!(book(&json!({"code":1})).is_err());
        Ok(())
    }
}
