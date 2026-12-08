//! Deribit public USDC perpetual instruments, summaries and depth.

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

const ROOT: &str = "https://www.deribit.com/api/v2/public";

pub struct DeribitPerpAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol
        .strip_suffix("_USDC-PERPETUAL")
        .filter(|base| !base.is_empty() && base.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn notional(size: &Value, mark: Option<f64>) -> Option<f64> {
    positive(size)
        .zip(mark)
        .map(|(size, mark)| size * mark)
        .filter(|total| total.is_finite() && *total > 0.0)
}

fn parse_quotes(cfg: &Config, instruments: &Value, summaries: &Value) -> VenueSnapshot {
    let id = GlobalVenueId::DeribitPerp;
    let venue = id.as_str();
    let active: BTreeMap<_, _> = rows(&instruments["result"])
        .iter()
        .filter_map(|row| {
            let symbol = row["instrument_name"].as_str()?;
            let base = base(symbol)?;
            (row["is_active"] == true
                && row["quote_currency"] == "USDC"
                && row["base_currency"] == base
                && row["kind"] == "future")
                .then_some((symbol, row))
        })
        .collect();
    snapshot(
        venue,
        rows(&summaries["result"]).iter().filter_map(|row| {
            let symbol = row["instrument_name"].as_str()?;
            let instrument = active.get(symbol)?;
            let mut q = quote(
                cfg,
                id,
                venue,
                symbol,
                "USDC",
                InstrumentKind::Perpetual,
                positive(&row["bid_price"])?,
                positive(&row["ask_price"])?,
            )?;
            q.taker_bps = decimal_bps(&instrument["taker_commission"]);
            q.maker_bps = decimal_bps(&instrument["maker_commission"]);
            q.mark_price = positive(&row["mark_price"]);
            q.index_price = positive(&row["estimated_delivery_price"]);
            q.funding_rate_period = number(&row["funding_8h"]);
            q.funding_interval_hours = q.funding_rate_period.map(|_| 8.);
            q.quote_volume_24h =
                number(&row["volume_usd"]).or_else(|| notional(&row["volume"], q.mark_price));
            q.open_interest = notional(&row["open_interest"], q.mark_price);
            q.ts_ms = row["creation_timestamp"].as_i64();
            Some(q)
        }),
    )
}

fn parse_book(response: &Value) -> Result<Book> {
    let book = &response["result"];
    ensure!(book["state"] == "open", "Deribit book is not open");
    normalize_book(
        &book["bids"],
        &book["asks"],
        "px",
        "sz",
        book["timestamp"].as_i64(),
    )
}

impl GlobalVenueAdapter for DeribitPerpAdapter {
    fn id(&self) -> GlobalVenueId {
        GlobalVenueId::DeribitPerp
    }

    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let instruments = client.get_json(
            &format!("{ROOT}/get_instruments?currency=USDC&kind=future&expired=false"),
            TIMEOUT,
        )?;
        ensure!(
            instruments["result"].is_array(),
            "invalid Deribit instruments response"
        );
        let summaries = client.get_json(
            &format!("{ROOT}/get_book_summary_by_currency?currency=USDC&kind=future"),
            TIMEOUT,
        )?;
        ensure!(
            summaries["result"].is_array(),
            "invalid Deribit summaries response"
        );
        Ok(parse_quotes(cfg, &instruments, &summaries))
    }

    fn fetch_l2_book(
        &self,
        client: &PublicClient,
        quote: &MarketQuote,
        depth: usize,
    ) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self, quote, depth, base(symbol).is_some(), || {
            let doc = client.get_json(
                &format!("{ROOT}/get_order_book?instrument_name={symbol}&depth={depth}"),
                TIMEOUT,
            )?;
            parse_book(&doc)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn joins_active_usdc_perpetuals_and_keeps_published_terms() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let instrument = |name, base, currency, active| {
            json!({
                "instrument_name":name,"base_currency":base,"quote_currency":currency,"kind":"future",
                "is_active":active,"taker_commission":0.00035,"maker_commission":0.00015,
            })
        };
        let summary = |name, ask, funding| {
            json!({
                "instrument_name":name,"bid_price":47704.8,"ask_price":ask,"mark_price":47704.6,
                "estimated_delivery_price":47705.18,"funding_8h":funding,"open_interest":2.,"volume":4.,
            })
        };
        let instruments = json!({"result":[
            instrument("BTC_USDC-PERPETUAL","BTC","USDC",true),
            instrument("1000PEPE_USDC-PERPETUAL","1000PEPE","USDC",true),
            instrument("BTC_USDC-26DEC26","BTC","USDC",true),
            instrument("ETH_USDC-PERPETUAL","ETH","USDC",false),
            instrument("SOL_USDC-PERPETUAL","SOL","USD",true),
            instrument("SKHYNIX_USDC-PERPETUAL","SKHYNIX","USDC",true),
            instrument("SKHX_USDC-PERPETUAL","SKHX","USDC",true),
            instrument("SKHY_USDC-PERPETUAL","SKHY","USDC",true),
            instrument("DOGE_USDC-PERPETUAL","DOGE","USDC",true),
        ]});
        let mut btc = summary("BTC_USDC-PERPETUAL", 47704.9, json!(-8.3e-6));
        btc["volume_usd"] = json!(850000.);
        let summaries = json!({"result":[btc,
            summary("1000PEPE_USDC-PERPETUAL",47704.9,json!("NaN")),
            summary("BTC_USDC-26DEC26",47704.9,Value::Null),
            summary("ETH_USDC-PERPETUAL",47704.9,Value::Null),
            summary("SOL_USDC-PERPETUAL",47704.9,Value::Null),
            summary("SKHYNIX_USDC-PERPETUAL",47704.9,Value::Null),
            summary("SKHX_USDC-PERPETUAL",47704.9,Value::Null),
            summary("SKHY_USDC-PERPETUAL",47704.9,Value::Null),
            summary("DOGE_USDC-PERPETUAL",47704.,Value::Null),
            summary("XRP_USDC-PERPETUAL",47704.9,Value::Null),
        ]});
        let result = parse_quotes(&cfg, &instruments, &summaries);
        assert_eq!(result.quotes.len(), 2);
        let q = &result.quotes[0];
        assert_eq!((&*q.canonical_asset, &*q.quote_currency), ("BTC", "USDC"));
        assert_eq!((q.bid, q.ask), (47704.8, 47704.9));
        assert_eq!(
            (q.taker_bps, q.maker_bps),
            (Some(3.5), Some(0.00015 * 10_000.0))
        );
        assert_eq!(
            (q.funding_rate_period, q.funding_interval_hours),
            (Some(-8.3e-6), Some(8.))
        );
        assert_eq!(q.index_price, Some(47705.18));
        assert_eq!(q.open_interest, Some(2. * 47704.6));
        assert_eq!(q.quote_volume_24h, Some(850000.));
        let pepe = &result.quotes[1];
        assert_eq!(pepe.canonical_asset, "1000PEPE");
        assert_eq!(
            (pepe.funding_rate_period, pepe.funding_interval_hours),
            (None, None)
        );
        assert_eq!(pepe.quote_volume_24h, Some(4. * 47704.6));
        Ok(())
    }

    #[test]
    fn sorts_open_depth_in_base_units_and_rejects_closed_state() -> Result<()> {
        let mut response = json!({"result":{"timestamp":1796761213332i64,"state":"open",
            "bids":[[47704.7,2],[47704.8,1.2611]],"asks":[[47705,1],[47704.9,0.7814]]}});
        let book = parse_book(&response)?;
        assert_eq!(book.ts_ms, Some(1796761213332));
        assert_eq!((book.bid(), book.ask()), (Some(47704.8), Some(47704.9)));
        assert_eq!(
            (book.bids[0].sz_base, book.asks[0].sz_base),
            (1.2611, 0.7814)
        );
        response["result"]["state"] = json!("closed");
        assert!(parse_book(&response).is_err());
        assert!(parse_book(&Value::Null).is_err());
        Ok(())
    }
}
