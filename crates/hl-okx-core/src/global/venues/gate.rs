//! Gate USDT perpetual metadata, executable tickers and contract-sized depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{
    global::{AssetClass, GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Mutex};

const ROOT: &str = "https://api.gateio.ws/api/v4/futures/usdt";

struct Contract {
    base_size: f64,
    asset_class: Option<AssetClass>,
    funding_rate: Option<f64>,
    funding_hours: Option<f64>,
    taker_bps: Option<f64>,
    maker_bps: Option<f64>,
    mark: Option<f64>,
    index: Option<f64>,
}

type Contracts = BTreeMap<String, Contract>;

#[derive(Default)]
pub struct GatePerpAdapter {
    contracts: Mutex<Option<Contracts>>,
}

fn valid_symbol(symbol: &str) -> bool {
    symbol
        .strip_suffix("_USDT")
        .is_some_and(|base| !base.is_empty() && base.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn parse_contracts(response: &Value) -> Contracts {
    rows(response)
        .iter()
        .filter_map(|row| {
            let symbol = row["name"].as_str()?;
            if !valid_symbol(symbol) || row["in_delisting"] == true {
                return None;
            }
            Some((
                symbol.into(),
                Contract {
                    asset_class: match row["contract_type"].as_str() {
                        Some("stocks") => Some(AssetClass::Equity),
                        Some("metals" | "commodities") => Some(AssetClass::Commodity),
                        Some("forex") => Some(AssetClass::Fx),
                        _ => None,
                    },
                    base_size: positive(&row["quanto_multiplier"])?,
                    funding_rate: number(&row["funding_rate"]),
                    funding_hours: positive(&row["funding_interval"])
                        .map(|seconds| seconds / 3600.)
                        .filter(|hours| *hours > 0.),
                    taker_bps: decimal_bps(&row["taker_fee_rate"]),
                    maker_bps: decimal_bps(&row["maker_fee_rate"]),
                    mark: positive(&row["mark_price"]),
                    index: positive(&row["index_price"]),
                },
            ))
        })
        .collect()
}

fn parse_quotes(cfg: &Config, response: &Value, contracts: &Contracts) -> VenueSnapshot {
    let id = GlobalVenueId::GatePerp;
    let venue = id.as_str();
    snapshot(
        venue,
        rows(response).iter().filter_map(|row| {
            let symbol = row["contract"].as_str()?;
            let contract = contracts.get(symbol)?;
            let mut q = quote(
                cfg,
                id,
                venue,
                symbol,
                "USDT",
                InstrumentKind::Perpetual,
                positive(&row["highest_bid"])?,
                positive(&row["lowest_ask"])?,
            )?;
            if q.asset_class == AssetClass::Unknown {
                q.asset_class = contract.asset_class.unwrap_or(q.asset_class);
            }
            q.taker_bps = contract.taker_bps;
            q.maker_bps = contract.maker_bps;
            q.funding_interval_hours = contract.funding_hours;
            q.funding_rate_period = number(&row["funding_rate"]).or(contract.funding_rate);
            q.mark_price = positive(&row["mark_price"]).or(contract.mark);
            q.index_price = positive(&row["index_price"]).or(contract.index);
            q.quote_volume_24h = number(&row["volume_24h_quote"]);
            Some(q)
        }),
    )
}

fn parse_book(response: &Value, base_size: f64) -> Result<Book> {
    ensure!(
        base_size.is_finite() && base_size > 0.,
        "invalid Gate contract size"
    );
    let ts_ms = response["update_us"]
        .as_i64()
        .map(|micros| micros.div_euclid(1000));
    let mut book = normalize_book(&response["bids"], &response["asks"], "p", "s", ts_ms)?;
    for level in book.bids.iter_mut().chain(&mut book.asks) {
        level.sz_base *= base_size;
        ensure!(
            level.sz_base.is_finite() && level.sz_base > 0.,
            "invalid converted Gate book size"
        );
    }
    Ok(book)
}

impl GatePerpAdapter {
    fn with_contracts<T>(
        &self,
        client: &PublicClient,
        read: impl FnOnce(&Contracts) -> T,
    ) -> Result<T> {
        let mut slot = self
            .contracts
            .lock()
            .map_err(|_| anyhow::anyhow!("Gate contracts cache poisoned"))?;
        if slot.is_none() {
            let doc = client.get_json(&format!("{ROOT}/contracts"), TIMEOUT)?;
            let contracts = parse_contracts(&doc);
            ensure!(!contracts.is_empty(), "Gate provided no valid contracts");
            *slot = Some(contracts);
        }
        Ok(read(slot.as_ref().context("missing Gate contracts")?))
    }
}

impl GlobalVenueAdapter for GatePerpAdapter {
    fn id(&self) -> GlobalVenueId {
        GlobalVenueId::GatePerp
    }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let doc = client.get_json(&format!("{ROOT}/tickers"), TIMEOUT)?;
        self.with_contracts(client, |contracts| parse_quotes(cfg, &doc, contracts))
    }
    fn fetch_l2_book(
        &self,
        client: &PublicClient,
        quote: &MarketQuote,
        depth: usize,
    ) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self, quote, depth, valid_symbol(symbol), || {
            // Keep venue-specific sizing alongside discovery metadata, keyed by the raw symbol.
            let base_size = self
                .with_contracts(client, |contracts| {
                    contracts.get(symbol).map(|c| c.base_size)
                })?
                .with_context(|| format!("missing contract size for {symbol}"))?;
            let response = client.get_json(
                &format!("{ROOT}/order_book?contract={symbol}&limit={depth}"),
                TIMEOUT,
            )?;
            parse_book(&response, base_size)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uses_published_stock_category_and_book_timestamp() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let contracts = parse_contracts(
            &json!([{"name":"ANTA_USDT","quanto_multiplier":"0.1","contract_type":"stocks"}]),
        );
        let out = parse_quotes(
            &cfg,
            &json!([{"contract":"ANTA_USDT","highest_bid":"10.27","lowest_ask":"10.28"}]),
            &contracts,
        );
        assert_eq!(out.quotes[0].asset_class, AssetClass::Equity);
        let book = parse_book(
            &json!({"update_us":1796760020298433i64,"bids":[{"s":2,"p":"10.27"}],"asks":[{"s":1,"p":"10.28"}]}),
            0.1,
        )?;
        assert_eq!(book.ts_ms, Some(1796760020298));
        Ok(())
    }

    #[test]
    fn joins_live_swaps_and_converts_contract_counts() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let names = [
            "BTC_USDT",
            "1000PEPE_USDT",
            "ETH_USDT",
            "SOL_USDT",
            "AVAX_USDT",
            "SKHYNIX_USDT",
            "SKHX_USDT",
            "SKHY_USDT",
        ];
        let contracts:Vec<_> = names.iter().map(|name|json!({"name":name,
            "quanto_multiplier":if *name=="SOL_USDT"{"0"}else{"0.0001"},
            "funding_rate":"-0.0000092","funding_interval":if *name=="1000PEPE_USDT"{0}else{28800},
            "taker_fee_rate":"0.00075","maker_fee_rate":"-0.0001","in_delisting":*name=="ETH_USDT","mark_price":"47618"})).collect();
        let tickers:Vec<_> = names.iter().map(|name|json!({"contract":name,"highest_bid":"47618.3",
            "lowest_ask":if *name=="AVAX_USDT"{"47618.2"}else{"47618.4"},"volume_24h_quote":"420000"})).collect();
        let sizes = parse_contracts(&json!(contracts));
        let snapshot = parse_quotes(&cfg, &json!(tickers), &sizes);
        assert_eq!(snapshot.quotes.len(), 2);
        let btc = &snapshot.quotes[0];
        assert_eq!(
            (&*btc.canonical_asset, &*btc.quote_currency),
            ("BTC", "USDT")
        );
        assert!(btc.executable_top);
        assert_eq!((btc.taker_bps, btc.maker_bps), (Some(7.5), Some(-1.)));
        assert_eq!(
            (btc.funding_rate_period, btc.funding_interval_hours),
            (Some(-0.0000092), Some(8.))
        );
        assert_eq!(snapshot.quotes[1].canonical_asset, "1000PEPE");
        assert_eq!(snapshot.quotes[1].funding_interval_hours, None);
        let doc = json!({"bids":[{"s":11979,"p":"47618.3"}],"asks":[{"s":6064.5,"p":"47618.4"}]});
        let book = parse_book(&doc, sizes["BTC_USDT"].base_size)?;
        assert!((book.bids[0].sz_base - 1.1979).abs() < 1e-12);
        assert!((book.asks[0].sz_base - 0.60645).abs() < 1e-12);
        assert!(parse_book(&doc, 0.).is_err());
        Ok(())
    }
}
