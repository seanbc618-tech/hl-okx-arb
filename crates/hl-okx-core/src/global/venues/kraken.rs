//! Kraken Futures linear perpetual tickers and sorted public depth.

use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{
    global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Result};
use serde_json::Value;

const ROOT: &str = "https://futures.kraken.com/derivatives/api/v3";

pub struct KrakenPerpAdapter;

fn underlying(symbol: &str) -> Option<&str> {
    let base = symbol.strip_prefix("PF_")?.strip_suffix("USD")?;
    (!base.is_empty() && base.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(base)
}

fn parse_quotes(cfg: &Config, response: &Value) -> VenueSnapshot {
    let id = GlobalVenueId::KrakenPerp;
    let venue = id.as_str();
    snapshot(
        venue,
        rows(&response["tickers"]).iter().filter_map(|row| {
            let symbol = row["symbol"].as_str()?;
            let base = underlying(symbol)?;
            let pair_base = row["pair"].as_str()?.strip_suffix(":USD")?;
            if pair_base != base
                || row["tag"] != "perpetual"
                || row["suspended"] == true
                || row["postOnly"] == true
            {
                return None;
            }
            let mut q = quote(
                cfg,
                id,
                venue,
                symbol,
                "USD",
                InstrumentKind::Perpetual,
                positive(&row["bid"])?,
                positive(&row["ask"])?,
            )?;
            q.mark_price = positive(&row["markPrice"]);
            q.index_price = positive(&row["indexPrice"]);
            // fundingRate is an absolute payment. Only the relative hourly decimal is comparable.
            q.funding_rate_period = number(&row["relativeFundingRate"]);
            q.funding_interval_hours = q.funding_rate_period.map(|_| 1.0);
            q.open_interest = positive(&row["openInterest"])
                .zip(q.mark_price)
                .map(|(interest, mark)| interest * mark)
                .filter(|v| v.is_finite() && *v > 0.0);
            q.quote_volume_24h = number(&row["volumeQuote"]);
            q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
            q.maker_bps = Some(2.0);
            Some(q)
        }),
    )
}

fn parse_book(response: &Value) -> Result<Book> {
    ensure!(
        response["result"] == "success",
        "Kraken depth request failed"
    );
    let orderbook = &response["orderBook"];
    normalize_book(&orderbook["bids"], &orderbook["asks"], "px", "sz", None)
}

impl GlobalVenueAdapter for KrakenPerpAdapter {
    fn id(&self) -> GlobalVenueId {
        GlobalVenueId::KrakenPerp
    }

    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let response = client.get_json(&format!("{ROOT}/tickers"), TIMEOUT)?;
        ensure!(
            response["result"] == "success",
            "Kraken ticker discovery failed"
        );
        Ok(parse_quotes(cfg, &response))
    }

    fn fetch_l2_book(
        &self,
        client: &PublicClient,
        quote: &MarketQuote,
        depth: usize,
    ) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self, quote, depth, underlying(symbol).is_some(), || {
            let response =
                client.get_json(&format!("{ROOT}/orderbook?symbol={symbol}"), TIMEOUT)?;
            parse_book(&response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    use serde_json::json;

    fn ticker(symbol: &str, pair: &str) -> Value {
        json!({"symbol":symbol,"tag":"perpetual","pair":pair,"markPrice":47794.82,"indexPrice":47796.48,
            "bid":47796,"ask":47797,"volumeQuote":406712610.8,"openInterest":2243.145,"fundingRate":-0.01488,
            "relativeFundingRate":-3.123e-7,"suspended":false,"postOnly":false})
    }

    #[test]
    fn aliases_filter_perpetuals_and_use_only_relative_funding() -> Result<()> {
        let mut cfg = crate::config::load_config(None)?;
        cfg.blacklist.exact_tokens.push("ETH".into());
        let mut suspended = ticker("PF_ADAUSD", "ADA:USD");
        suspended["suspended"] = json!(true);
        let mut post_only = ticker("PF_LINKUSD", "LINK:USD");
        post_only["postOnly"] = json!(true);
        let mut dated = ticker("PF_LTCUSD", "LTC:USD");
        dated["tag"] = json!("month");
        let mut crossed = ticker("PF_HYPEUSD", "HYPE:USD");
        crossed["ask"] = json!(99);
        let mut doge = ticker("PF_XDGUSD", "XDG:USD");
        doge.as_object_mut()
            .context("ticker fixture is not an object")?
            .remove("relativeFundingRate");
        let mut sol = ticker("PF_SOLUSD", "SOL:USD");
        sol["relativeFundingRate"] = json!("NaN");
        let snapshot = parse_quotes(
            &cfg,
            &json!({"result":"success","tickers":[ticker("PF_XBTUSD","XBT:USD"),
            doge,sol,suspended,post_only,dated,crossed,ticker("PI_XBTUSD","XBT:USD"),
            ticker("PF_ETHUSD","ETH:USD"),ticker("PF_SKHYNIXUSD","SKHYNIX:USD"),ticker("PF_SKHXUSD","SKHX:USD"),
            ticker("PF_SKHYUSD","SKHY:USD"),ticker("PF_XBTUSD","XBT:EUR")]}),
        );
        assert_eq!(
            snapshot
                .quotes
                .iter()
                .map(|q| q.canonical_asset.as_str())
                .collect::<Vec<_>>(),
            ["BTC", "DOGE", "SOL"]
        );
        let btc = &snapshot.quotes[0];
        assert_eq!(btc.quote_currency, "USD");
        assert_eq!((btc.taker_bps, btc.maker_bps), (Some(5.), Some(2.)));
        assert_eq!(
            (btc.funding_rate_period, btc.funding_interval_hours),
            (Some(-3.123e-7), Some(1.))
        );
        assert_eq!(btc.open_interest, Some(2243.145 * 47794.82));
        assert!(snapshot.quotes[1..]
            .iter()
            .all(|q| q.funding_interval_hours.is_none() && q.funding_rate_period.is_none()));
        Ok(())
    }

    #[test]
    fn sorts_ascending_bids_before_truncating_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let snapshot = parse_quotes(
            &cfg,
            &json!({"result":"success","tickers":[ticker("PF_XBTUSD","XBT:USD")]}),
        );
        let response = json!({"result":"success","orderBook":{"bids":[[1,240],[5,1.12],[47796,2]],"asks":[[47798,1],[47797,0.5]]}});
        let book =
            super::super::fetch_depth(&KrakenPerpAdapter, &snapshot.quotes[0], 1, true, || {
                parse_book(&response)
            })?;
        assert_eq!(
            (
                book.bid(),
                book.ask(),
                book.bids[0].sz_base,
                book.asks[0].sz_base
            ),
            (Some(47796.), Some(47797.), 2., 0.5)
        );
        assert_eq!((book.bids.len(), book.asks.len()), (1, 1));
        Ok(())
    }
}
