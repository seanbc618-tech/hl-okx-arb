//! KuCoin linear perpetual discovery and contract-to-base depth conversion.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{
    global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Mutex};

const ROOT: &str = "https://api-futures.kucoin.com/api/v1";

#[derive(Default)]
pub struct KucoinPerpAdapter {
    multipliers: Mutex<BTreeMap<String, f64>>,
}

fn currency(symbol: &str) -> Option<&'static str> {
    [("USDTM", "USDT"), ("USDCM", "USDC")]
        .into_iter()
        .find_map(|(suffix, quote)| {
            symbol
                .strip_suffix(suffix)
                .filter(|base| !base.is_empty() && base.bytes().all(|c| c.is_ascii_alphanumeric()))
                .map(|_| quote)
        })
}

fn contracts(doc: &Value) -> Result<BTreeMap<&str, (&Value, f64)>> {
    ensure!(
        doc["code"] == "200000" && doc["data"].is_array(),
        "invalid KuCoin contract response"
    );
    Ok(rows(&doc["data"])
        .iter()
        .filter_map(|r| {
            let symbol = r["symbol"].as_str()?;
            let quote = currency(symbol)?;
            if r["status"] != "Open"
                || !r["expireDate"].is_null()
                || r["isInverse"] != false
                || r["quoteCurrency"] != quote
                || r["settleCurrency"] != quote
            {
                return None;
            }
            Some((symbol, (r, positive(&r["multiplier"])?)))
        })
        .collect())
}

fn parse(cfg: &Config, meta: &BTreeMap<&str, (&Value, f64)>, doc: &Value) -> Result<VenueSnapshot> {
    ensure!(
        doc["code"] == "200000" && doc["data"].is_array(),
        "invalid KuCoin ticker response"
    );
    let id = GlobalVenueId::KucoinPerp;
    Ok(snapshot(
        id.as_str(),
        rows(&doc["data"]).iter().filter_map(|r| {
            let symbol = r["symbol"].as_str()?;
            let (m, _) = meta.get(symbol)?;
            let mut q = quote(
                cfg,
                id,
                id.as_str(),
                symbol,
                currency(symbol)?,
                InstrumentKind::Perpetual,
                positive(&r["bestBidPrice"])?,
                positive(&r["bestAskPrice"])?,
            )?;
            q.mark_price = positive(&m["markPrice"]);
            q.index_price = positive(&m["indexPrice"]);
            q.funding_rate_period = number(&m["fundingFeeRate"]);
            q.funding_interval_hours = positive(&m["currentFundingRateGranularity"])
                .or_else(|| positive(&m["fundingRateGranularity"]))
                .map(|ms| ms / 3_600_000.);
            q.taker_bps = decimal_bps(&m["takerFeeRate"]);
            q.maker_bps = decimal_bps(&m["makerFeeRate"]);
            q.quote_volume_24h = positive(&m["turnoverOf24h"]);
            q.ts_ms = r["ts"].as_i64().map(|ns| ns / 1_000_000);
            Some(q)
        }),
    ))
}

fn book(symbol: &str, doc: &Value, multiplier: f64) -> Result<Book> {
    let data = &doc["data"];
    ensure!(
        doc["code"] == "200000" && data["symbol"] == symbol,
        "invalid KuCoin depth response"
    );
    ensure!(
        multiplier.is_finite() && multiplier > 0.,
        "invalid KuCoin contract multiplier"
    );
    let mut book = normalize_book(
        &data["bids"],
        &data["asks"],
        "px",
        "sz",
        data["ts"].as_i64().map(|ns| ns / 1_000_000),
    )?;
    for level in book.bids.iter_mut().chain(&mut book.asks) {
        level.sz_base *= multiplier;
        ensure!(
            level.sz_base.is_finite() && level.sz_base > 0.,
            "invalid KuCoin base size"
        );
    }
    Ok(book)
}

impl GlobalVenueAdapter for KucoinPerpAdapter {
    fn id(&self) -> GlobalVenueId {
        GlobalVenueId::KucoinPerp
    }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let doc = client.get_json(&format!("{ROOT}/contracts/active"), TIMEOUT)?;
        let meta = contracts(&doc)?;
        let tickers = client.get_json(&format!("{ROOT}/allTickers"), TIMEOUT)?;
        let snapshot = parse(cfg, &meta, &tickers)?;
        *self
            .multipliers
            .lock()
            .map_err(|_| anyhow::anyhow!("KuCoin multiplier cache poisoned"))? = meta
            .into_iter()
            .map(|(symbol, (_, size))| (symbol.to_owned(), size))
            .collect();
        Ok(snapshot)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, currency(symbol).is_some(), || {
            let cached = self
                .multipliers
                .lock()
                .map_err(|_| anyhow::anyhow!("KuCoin multiplier cache poisoned"))?
                .get(symbol)
                .copied();
            let size = if let Some(size) = cached {
                size
            } else {
                let doc = client.get_json(&format!("{ROOT}/contracts/active"), TIMEOUT)?;
                contracts(&doc)?
                    .get(symbol.as_str())
                    .map(|(_, size)| *size)
                    .context("missing KuCoin contract multiplier")?
            };
            let route = if depth <= 20 { "depth20" } else { "depth100" };
            book(
                symbol,
                &client.get_json(&format!("{ROOT}/level2/{route}?symbol={symbol}"), TIMEOUT)?,
                size,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_xbt_and_converts_depth_contracts() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let contract = |symbol, multiplier| {
            json!({"symbol":symbol,"quoteCurrency":"USDT","settleCurrency":"USDT",
            "status":"Open","isInverse":false,"multiplier":multiplier,"markPrice":47442.48,"indexPrice":47466.5,
            "fundingFeeRate":0.000024,"currentFundingRateGranularity":14400000,"fundingRateGranularity":28800000,"takerFeeRate":0.0006})
        };
        let doc = json!({"code":"200000","data":[contract("XBTUSDTM",0.001),contract("SKHXUSDTM",1.),contract("ETHUSDTM",0.)]});
        let meta = contracts(&doc)?;
        let tick = |symbol| json!({"symbol":symbol,"bestBidPrice":"47429.4","bestAskPrice":"47429.5","ts":1796777797535000000_i64});
        let shot = parse(
            &cfg,
            &meta,
            &json!({"code":"200000","data":[tick("XBTUSDTM"),tick("SKHXUSDTM"),tick("ETHUSDTM")]}),
        )?;
        assert_eq!(shot.quotes.len(), 1);
        let q = &shot.quotes[0];
        assert_eq!(q.canonical_asset, "BTC");
        assert_eq!(
            (q.funding_rate_period, q.funding_interval_hours, q.ts_ms),
            (Some(0.000024), Some(4.), Some(1796777797535))
        );
        let doc = json!({"code":"200000","data":{"symbol":"XBTUSDTM","bids":[[47429.4,68]],"asks":[[47429.5,286]]}});
        let size = meta.get("XBTUSDTM").context("missing fixture")?.1;
        let depth = book("XBTUSDTM", &doc, size)?;
        assert!((depth.asks[0].sz_base - 0.286).abs() < 1e-12);
        let fill = vwap_fill_price(&depth.asks, 10_000.).context("missing fill")?;
        assert!((fill.average_price - 47429.5).abs() < 1e-9);
        assert!(book("XBTUSDTM", &doc, 0.).is_err());
        assert!(book("ETHUSDTM", &doc, size).is_err());
        Ok(())
    }
}
