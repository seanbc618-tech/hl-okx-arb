//! MEXC USDT perpetual quotes, published funding cycles and contract-count depth.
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

const ROOT: &str = "https://contract.mexc.com/api/v1/contract";

#[derive(Default)]
pub struct MexcPerpAdapter {
    sizes: Mutex<BTreeMap<String, f64>>,
}

fn base(symbol: &str) -> Option<&str> {
    symbol
        .strip_suffix("_USDT")
        .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric()))
}

fn data(doc: &Value) -> Result<&Value> {
    ensure!(
        doc["success"] == true && doc["code"] == 0,
        "MEXC request failed: {}",
        doc["message"]
    );
    Ok(&doc["data"])
}

fn listing(doc: &Value) -> Result<BTreeMap<&str, (&Value, f64)>> {
    let rows = data(doc)?.as_array().context("missing MEXC contracts")?;
    Ok(rows
        .iter()
        .filter_map(|m| {
            let symbol = m["symbol"].as_str()?;
            let base = base(symbol)?;
            if m["state"] != 0
                || m["futureType"] != 1
                || m["baseCoin"] != base
                || m["quoteCoin"] != "USDT"
                || m["settleCoin"] != "USDT"
            {
                return None;
            }
            Some((symbol, (m, positive(&m["contractSize"])?)))
        })
        .collect())
}

fn parse(
    cfg: &Config,
    meta: &BTreeMap<&str, (&Value, f64)>,
    tickers: &Value,
    funding: &Value,
) -> Result<VenueSnapshot> {
    let tickers = data(tickers)?.as_array().context("missing MEXC tickers")?;
    let rates: BTreeMap<_, _> = data(funding)?
        .as_array()
        .context("missing MEXC funding rows")?
        .iter()
        .filter_map(|r| Some((r["symbol"].as_str()?, r)))
        .collect();
    let id = GlobalVenueId::MexcPerp;
    Ok(snapshot(
        id.as_str(),
        tickers.iter().filter_map(|r| {
            let symbol = r["symbol"].as_str()?;
            let (m, _) = meta.get(symbol)?;
            let f = rates.get(symbol)?;
            let mut q = quote(
                cfg,
                id,
                id.as_str(),
                symbol,
                "USDT",
                InstrumentKind::Perpetual,
                positive(&r["bid1"])?,
                positive(&r["ask1"])?,
            )?;
            q.mark_price = Some(positive(&r["fairPrice"])?);
            q.index_price = Some(positive(&r["indexPrice"])?);
            q.funding_rate_period = Some(number(&f["fundingRate"])?);
            q.funding_interval_hours = Some(positive(&f["collectCycle"])?);
            q.taker_bps = decimal_bps(&m["takerFeeRate"]);
            q.maker_bps = decimal_bps(&m["makerFeeRate"]);
            q.quote_volume_24h = positive(&r["amount24"]);
            q.ts_ms = r["timestamp"].as_i64();
            Some(q)
        }),
    ))
}

fn book(doc: &Value, size: f64) -> Result<Book> {
    ensure!(size.is_finite() && size > 0., "invalid MEXC contract size");
    let d = data(doc)?;
    let mut book = normalize_book(&d["bids"], &d["asks"], "px", "sz", d["timestamp"].as_i64())?;
    for level in book.bids.iter_mut().chain(&mut book.asks) {
        level.sz_base *= size;
        ensure!(
            level.sz_base.is_finite() && level.sz_base > 0.,
            "invalid MEXC base quantity"
        );
    }
    Ok(book)
}

impl GlobalVenueAdapter for MexcPerpAdapter {
    fn id(&self) -> GlobalVenueId {
        GlobalVenueId::MexcPerp
    }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let info = client.get_json(&format!("{ROOT}/detail"), TIMEOUT)?;
        let meta = listing(&info)?;
        let tick = client.get_json(&format!("{ROOT}/ticker"), TIMEOUT)?;
        let fund = client.get_json(&format!("{ROOT}/funding_rate"), TIMEOUT)?;
        let out = parse(cfg, &meta, &tick, &fund)?;
        *self
            .sizes
            .lock()
            .map_err(|_| anyhow::anyhow!("MEXC contract cache poisoned"))? = meta
            .into_iter()
            .map(|(symbol, (_, size))| (symbol.to_owned(), size))
            .collect();
        Ok(out)
    }
    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, base(symbol).is_some(), || {
            let cached = self
                .sizes
                .lock()
                .map_err(|_| anyhow::anyhow!("MEXC contract cache poisoned"))?
                .get(symbol)
                .copied();
            let size = if let Some(size) = cached {
                size
            } else {
                let doc = client.get_json(&format!("{ROOT}/detail"), TIMEOUT)?;
                listing(&doc)?
                    .get(symbol.as_str())
                    .map(|(_, size)| *size)
                    .context("missing MEXC contract size")?
            };
            book(
                &client.get_json(&format!("{ROOT}/depth/{symbol}"), TIMEOUT)?,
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
    fn published_cycles_and_contract_sized_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let wrap = |rows| json!({"success":true,"code":0,"data":rows});
        let instruments = [
            ("BTC_USDT", "BTC"),
            ("1000PEPE_USDT", "1000PEPE"),
            ("SKHY_USDT", "SKHY"),
            ("SKHYSTOCK_USDT", "SKHYSTOCK"),
            ("CSOPSKHYNIX2L_USDT", "CSOPSKHYNIX2L"),
            ("ETH_USDT", "ETH"),
        ];
        let info=wrap(json!(instruments.map(|(symbol,base)|json!({"symbol":symbol,"state":0,"futureType":1,"baseCoin":base,"quoteCoin":"USDT","settleCoin":"USDT","contractSize":0.0001}))));
        let tick=wrap(json!(instruments.map(|(symbol,_)|json!({"symbol":symbol,"bid1":47512.8,"ask1":47512.9,"fairPrice":47508.2,"indexPrice":47528.2}))));
        let fund=wrap(json!(instruments.map(|(symbol,_)|json!({"symbol":symbol,"fundingRate":-0.0001,"collectCycle":if symbol=="ETH_USDT"{0}else{4}}))));
        let out = parse(&cfg, &listing(&info)?, &tick, &fund)?;
        assert_eq!(out.quotes.len(), 2);
        assert_eq!(out.quotes[1].canonical_asset, "1000PEPE");
        assert_eq!(
            (
                out.quotes[0].funding_interval_hours,
                out.quotes[0].funding_rate_period
            ),
            (Some(4.), Some(-0.0001))
        );
        let depth = wrap(json!({"asks":[[47512.9,147721,1]],"bids":[[47512.8,325145,1]]}));
        let b = book(&depth, 0.0001)?;
        assert!((b.asks[0].sz_base - 14.7721).abs() < 1e-10);
        let fill = vwap_fill_price(&b.asks, 10_000.).context("missing fill")?;
        assert!((fill.average_price - 47512.9).abs() < 1e-9);
        assert!(book(&depth, 0.).is_err());
        Ok(())
    }
}
