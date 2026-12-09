//! OKX linear USDT swap quotes and contract-size-aware depth.
use super::{util::*, GlobalVenueAdapter, LiveFundingQuote, TIMEOUT};
use crate::{
    global::{canonical_asset_from_cfg, GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Mutex};

const ROOT: &str = "https://www.okx.com/api/v5";
type ContractSizes = BTreeMap<String, f64>;

#[derive(Default)]
pub struct OkxPerpAdapter {
    // A fresh standalone depth adapter can load this once too.
    instruments: Mutex<Option<ContractSizes>>,
}

fn base(symbol: &str) -> Option<&str> {
    symbol
        .strip_suffix("-USDT-SWAP")
        .filter(|base| !base.is_empty() && base.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn contract_sizes(response: &Value) -> ContractSizes {
    rows(&response["data"])
        .iter()
        .filter_map(|row| {
            let symbol = row["instId"].as_str()?;
            let base = base(symbol)?;
            if row["state"].as_str().is_some_and(|state| state != "live")
                || row["ctType"].as_str().is_some_and(|kind| kind != "linear")
                || row["ctValCcy"]
                    .as_str()
                    .is_some_and(|currency| currency != base)
            {
                return None;
            }
            Some((symbol.to_owned(), positive(&row["ctVal"])?))
        })
        .collect()
}

#[derive(Default)]
struct ReferencePrices {
    marks: BTreeMap<String, f64>,
    indexes: BTreeMap<String, f64>,
}

impl ReferencePrices {
    fn from_responses(marks: Option<&Value>, indexes: Option<&Value>) -> Self {
        fn prices(response: Option<&Value>, field: &str) -> BTreeMap<String, f64> {
            response
                .filter(|doc| doc["code"] == "0")
                .into_iter()
                .flat_map(|doc| rows(&doc["data"]))
                .filter_map(|row| {
                    Some((row["instId"].as_str()?.to_owned(), positive(&row[field])?))
                })
                .collect()
        }
        Self {
            marks: prices(marks, "markPx"),
            indexes: prices(indexes, "idxPx"),
        }
    }
}

fn parse_quotes(
    cfg: &Config,
    response: &Value,
    sizes: &ContractSizes,
    references: &ReferencePrices,
) -> VenueSnapshot {
    let id = GlobalVenueId::OkxPerp;
    let venue = id.as_str();
    snapshot(
        venue,
        rows(&response["data"]).iter().filter_map(|row| {
            let symbol = row["instId"].as_str()?;
            base(symbol)?;
            // Do not advertise depth support without confirmed base-unit sizing.
            sizes.get(symbol)?;
            canonical_asset_from_cfg(symbol, venue, cfg)?;
            let mut q = quote(
                cfg,
                id,
                venue,
                symbol,
                "USDT",
                InstrumentKind::Perpetual,
                positive(&row["bidPx"])?,
                positive(&row["askPx"])?,
            )?;
            q.ts_ms = row["ts"].as_str().and_then(|ts| ts.parse().ok());
            q.mark_price = references.marks.get(symbol).copied();
            q.index_price = symbol
                .strip_suffix("-SWAP")
                .and_then(|index| references.indexes.get(index))
                .copied();
            q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
            q.maker_bps = Some(2.0);
            // volCcy24h is base volume on derivatives. Leave USD turnover unknown.
            Some(q)
        }),
    )
}

fn parse_live_funding(doc: &Value, symbol: &str) -> Result<LiveFundingQuote> {
    ensure!(doc["code"] == "0", "OKX funding request failed: {}", doc["msg"]);
    let row = doc["data"].as_array().and_then(|rows| rows.iter().find(|r| r["instId"] == symbol))
        .context("missing OKX funding row for instrument")?;
    let funding_rate_period = number(&row["fundingRate"]).context("invalid OKX funding rate")?;
    let timestamp = |field: &str| row[field].as_i64().or_else(|| row[field].as_str()?.parse().ok());
    let funding_interval_hours = match (timestamp("fundingTime"), timestamp("nextFundingTime")) {
        (Some(start), Some(end)) => {
            let delta = end.checked_sub(start).filter(|v| *v > 0 && start > 0)
                .context("invalid OKX funding interval")?;
            delta as f64 / crate::timeutil::HOUR_MS as f64
        }
        _ => 8.,
    };
    Ok(LiveFundingQuote { funding_rate_period, funding_interval_hours, mark_price: None, index_price: None })
}

fn parse_book(response: &Value, ct_val: f64) -> Result<Book> {
    ensure!(response["code"] == "0", "OKX depth request failed");
    ensure!(
        ct_val.is_finite() && ct_val > 0.0,
        "invalid OKX contract size"
    );
    let row = item(&response["data"], 0);
    let ts = row["ts"].as_str().and_then(|ts| ts.parse().ok());
    let mut book = normalize_book(&row["bids"], &row["asks"], "px", "sz", ts)?;
    for level in book.bids.iter_mut().chain(&mut book.asks) {
        level.sz_base *= ct_val;
        ensure!(
            level.sz_base.is_finite() && level.sz_base > 0.0,
            "invalid converted OKX book size"
        );
    }
    Ok(book)
}

impl OkxPerpAdapter {
    fn with_instruments<T>(
        &self,
        client: &PublicClient,
        read: impl FnOnce(&ContractSizes) -> T,
    ) -> Result<T> {
        let mut slot = self
            .instruments
            .lock()
            .map_err(|_| anyhow::anyhow!("OKX instruments cache poisoned"))?;
        if slot.is_none() {
            let response =
                client.get_json(&format!("{ROOT}/public/instruments?instType=SWAP"), TIMEOUT)?;
            ensure!(response["code"] == "0", "OKX instrument discovery failed");
            let sizes = contract_sizes(&response);
            ensure!(!sizes.is_empty(), "OKX provided no valid contract sizes");
            *slot = Some(sizes);
        }
        Ok(read(slot.as_ref().context("missing OKX instruments")?))
    }
}

impl GlobalVenueAdapter for OkxPerpAdapter {
    fn id(&self) -> GlobalVenueId {
        GlobalVenueId::OkxPerp
    }

    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let response = client.get_json(&format!("{ROOT}/market/tickers?instType=SWAP"), TIMEOUT)?;
        ensure!(response["code"] == "0", "OKX ticker discovery failed");
        let marks = client
            .get_json(&format!("{ROOT}/public/mark-price?instType=SWAP"), TIMEOUT)
            .ok();
        let indexes = client
            .get_json(
                &format!("{ROOT}/market/index-tickers?quoteCcy=USDT"),
                TIMEOUT,
            )
            .ok();
        let references = ReferencePrices::from_responses(marks.as_ref(), indexes.as_ref());
        self.with_instruments(client, |sizes| {
            parse_quotes(cfg, &response, sizes, &references)
        })
    }

    fn fetch_live_funding(&self, client: &PublicClient, symbol: &str) -> Result<Option<LiveFundingQuote>> {
        ensure!(base(symbol).is_some() && super::canonical_asset(symbol, self.id().as_str()).is_some(),
            "invalid or blacklisted OKX funding symbol");
        let doc = client.get_json(&format!("{ROOT}/public/funding-rate?instId={symbol}"), TIMEOUT)?;
        Ok(Some(parse_live_funding(&doc, symbol)?))
    }

    fn fetch_l2_book(
        &self,
        client: &PublicClient,
        quote: &MarketQuote,
        depth: usize,
    ) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self, quote, depth, base(symbol).is_some(), || {
            let ct_val = self
                .with_instruments(client, |sizes| sizes.get(symbol).copied())?
                .with_context(|| format!("missing base contract size for {symbol}"))?;
            let limit = depth.min(400);
            let response = client.get_json(
                &format!("{ROOT}/market/books?instId={symbol}&sz={limit}"),
                TIMEOUT,
            )?;
            parse_book(&response, ct_val)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn live_funding_intervals_and_errors() -> Result<()> {
        let symbol = "ETH-USDT-SWAP";
        let doc = |next, rate| serde_json::json!({"code":"0","data":[{"instId":symbol,
            "fundingRate":rate,"fundingTime":"3600000","nextFundingTime":next}]});
        let four = parse_live_funding(&doc("18000000","-0.0001"),symbol)?;
        assert_eq!(four.funding_interval_hours, 4.);
        assert_eq!(four.funding_rate_period, -0.0001);
        assert_eq!(parse_live_funding(&doc("32400000","0.0001"),symbol)?.funding_interval_hours, 8.);
        assert_eq!(parse_live_funding(&doc("","0.0001"),symbol)?.funding_interval_hours, 8.);
        assert!(parse_live_funding(&doc("3600000","0.0001"),symbol).is_err());
        assert!(parse_live_funding(&doc("18000000","NaN"),symbol).is_err());
        assert!(parse_live_funding(&serde_json::json!({"code":"1"}),symbol).is_err());
        Ok(())
    }

    #[test]
    fn bulk_references_join_independently_and_skip_invalid_prices() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let tickers = json!({"data":[
            {"instId":"BTC-USDT-SWAP","bidPx":"100","askPx":"101"},
            {"instId":"ETH-USDT-SWAP","bidPx":"100","askPx":"101"}
        ]});
        let sizes =
            ContractSizes::from([("BTC-USDT-SWAP".into(), 1.), ("ETH-USDT-SWAP".into(), 1.)]);
        let marks = json!({"code":"0","data":[{"instId":"BTC-USDT-SWAP","markPx":"100.5"},{"instId":"ETH-USDT-SWAP","markPx":"NaN"}]});
        let indexes = json!({"code":"0","data":[{"instId":"BTC-USDT","idxPx":"100.3"}]});
        let error = json!({"code":"50000","data":indexes["data"]});
        for (mark_doc, index_doc, expected) in [
            (Some(&marks), Some(&indexes), (Some(100.5), Some(100.3))),
            (None, Some(&indexes), (None, Some(100.3))),
            (Some(&marks), Some(&error), (Some(100.5), None)),
        ] {
            let refs = ReferencePrices::from_responses(mark_doc, index_doc);
            let snapshot = parse_quotes(&cfg, &tickers, &sizes, &refs);
            assert_eq!(snapshot.quotes.len(), 2);
            let btc = &snapshot.quotes[0];
            let eth = &snapshot.quotes[1];
            assert_eq!((btc.mark_price, btc.index_price), expected);
            assert_eq!((eth.mark_price, eth.index_price), (None, None));
        }
        Ok(())
    }

    #[test]
    fn linear_quotes_require_instruments_and_convert_contract_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let instrument =
            |symbol, ct| json!({"instId":symbol,"ctVal":ct,"state":"live","ctType":"linear"});
        let info = json!({"data":[instrument("BTC-USDT-SWAP","0.01"),instrument("ETH-USDT-SWAP","0.1"),
            instrument("BTC-USD-SWAP","100"),instrument("SOL-USDT-SWAP","0"),
            instrument("SKHYNIXA-USDT-SWAP","1"),instrument("SKHX-USDT-SWAP","1"),instrument("SKHY-USDT-SWAP","1")]});
        let ticker = |symbol, ask| json!({"instId":symbol,"bidPx":"100","askPx":ask,"ts":"123"});
        let out = parse_quotes(
            &cfg,
            &json!({"data":[ticker("BTC-USDT-SWAP","101"),ticker("ETH-USDT-SWAP","99"),
            ticker("BTC-USD-SWAP","101"),ticker("SOL-USDT-SWAP","101"),ticker("SKHYNIXA-USDT-SWAP","101"),
            ticker("SKHX-USDT-SWAP","101"),ticker("SKHY-USDT-SWAP","101")]}),
            &contract_sizes(&info),
            &ReferencePrices::default(),
        );
        assert_eq!(out.quotes.len(), 1);
        let q = &out.quotes[0];
        assert_eq!((&*q.canonical_asset, &*q.quote_currency), ("BTC", "USDT"));
        assert_eq!((q.taker_bps, q.maker_bps), (Some(5.), Some(2.)));
        assert_eq!(
            (q.funding_rate_period, q.funding_interval_hours),
            (None, None)
        );
        let book = parse_book(
            &json!({"code":"0","data":[{"bids":[["100","150","0","1"]],
            "asks":[["101","25","0","2"]],"ts":"123"}]}),
            0.01,
        )?;
        assert_eq!(
            (book.bids[0].sz_base, book.asks[0].sz_base, book.ts_ms),
            (1.5, 0.25, Some(123))
        );
        Ok(())
    }
}
