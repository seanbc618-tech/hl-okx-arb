use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::global::{canonical_asset_from_cfg, classify_asset, AssetClass};
use crate::{
    global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot},
    http::PublicClient,
    types::Book,
    Config,
};
use anyhow::{ensure, Result};
use chrono::DateTime;
use serde_json::Value;
use std::collections::BTreeMap;
const ONDO: &str = "https://api.ondoperps.xyz";

/// Parse Ondo market metadata and either the perp contracts or spot ticker response.
pub fn parse_ondo(cfg: &Config, perpetual: bool, markets: &Value, ticker: &Value) -> VenueSnapshot {
    let id = if perpetual {
        GlobalVenueId::OndoPerp
    } else {
        GlobalVenueId::OndoSpot
    };
    let venue = id.as_str();
    let quotes = (markets["success"] == true && ticker["success"] == true)
        .then_some(rows(&ticker["result"]))
        .into_iter()
        .flatten();
    let section = if perpetual { "perps" } else { "spot" };
    let metadata: BTreeMap<_, _> = rows(&markets["result"][section]["tradingPairs"])
        .iter()
        .filter_map(|row| Some((row["market"].as_str()?, row)))
        .collect();
    snapshot(
        venue,
        quotes.filter_map(|row| {
            let raw = row["market"].as_str()?;
            let meta = metadata.get(raw)?;
            if row["disabled"] == true
                || meta["disabled"] == true
                || meta["tradingState"]
                    .as_str()
                    .is_some_and(|s| s != "TRADING")
            {
                return None;
            }
            let base = row["baseCurrency"]
                .as_str()
                .or_else(|| meta["pair"]["base"].as_str())?;
            let base = canonical_asset_from_cfg(base, venue, cfg)?;
            let kind = if perpetual {
                InstrumentKind::Perpetual
            } else {
                InstrumentKind::Spot
            };
            let mut q = quote(
                cfg,
                id,
                venue,
                raw,
                row["quoteCurrency"]
                    .as_str()
                    .or_else(|| meta["pair"]["quote"].as_str())?,
                kind,
                positive(&row["bid"])?,
                positive(&row["ask"])?,
            )?;
            if base != q.canonical_asset {
                return None;
            }
            for tag in rows(&meta["tags"]).iter().filter_map(Value::as_str) {
                q.asset_class = match tag.to_ascii_lowercase().as_str() {
                    "etf" => AssetClass::Etf,
                    "stock" | "stocks" | "equity" => AssetClass::Equity,
                    "commodity" | "commodities" => AssetClass::Commodity,
                    "crypto" => AssetClass::Crypto,
                    _ => continue,
                };
                break;
            }
            if rows(&meta["tags"])
                .iter()
                .filter_map(Value::as_str)
                .any(|tag| tag.eq_ignore_ascii_case("Pre-IPO"))
                || classify_asset(&q.canonical_asset) == AssetClass::PreIpo
            {
                q.asset_class = AssetClass::PreIpo;
            }
            q.maker_bps = decimal_bps(&meta["makerFee"]);
            q.taker_bps = decimal_bps(&meta["takerFee"]);
            q.mark_price = positive(&row["markPrice"]);
            q.index_price = positive(&row["indexPrice"]);
            q.quote_volume_24h = number(
                &row[if perpetual {
                    "usdVolume"
                } else {
                    "quoteVolume"
                }],
            );
            q.open_interest = number(&row["openInterestUsd"]);
            if perpetual {
                q.funding_rate_period = number(&row["fundingRate"]);
                q.funding_interval_hours = positive(&meta["fundingIntervalDivisions"])
                    .map(|n| 8.0 / n)
                    .filter(|n| n.is_finite());
            }
            Some(q)
        }),
    )
}

fn parse_book(symbol: &str, response: &Value) -> Result<Book> {
    let book = &response["result"];
    ensure!(
        response["success"] == true && book["market"] == symbol,
        "invalid Ondo book identity"
    );
    let ts = book["time"]
        .as_str()
        .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
        .map(|time| time.timestamp_millis());
    normalize_book(&book["bids"], &book["asks"], "px", "sz", ts)
}

pub struct OndoPerpAdapter;
pub struct OndoSpotAdapter;

macro_rules! impl_ondo {
    ($adapter:ty, $id:ident, $perp:literal, $section:literal, $ticker:literal) => {
        impl GlobalVenueAdapter for $adapter {
            fn id(&self) -> GlobalVenueId {
                GlobalVenueId::$id
            }
            fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
                let markets = client.get_json(&format!("{ONDO}/v1/markets"), TIMEOUT)?;
                let ticker = client.get_json(&format!("{ONDO}{}", $ticker), TIMEOUT)?;
                Ok(parse_ondo(cfg, $perp, &markets, &ticker))
            }
            fn fetch_l2_book(
                &self,
                client: &PublicClient,
                quote: &MarketQuote,
                depth: usize,
            ) -> Result<Book> {
                let symbol = &quote.raw_symbol;
                super::fetch_depth(self, quote, depth, safe_symbol(symbol), || {
                    let response = client.get_json(
                        &format!("{ONDO}/v1/{}/depth?market={symbol}&depth={depth}", $section),
                        TIMEOUT,
                    )?;
                    parse_book(symbol, &response)
                })
            }
        }
    };
}
impl_ondo!(
    OndoPerpAdapter,
    OndoPerp,
    true,
    "perps",
    "/v1/perps/contracts"
);
impl_ondo!(OndoSpotAdapter, OndoSpot, false, "spot", "/v1/spot/ticker");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_config;
    use serde_json::json;
    #[test]
    fn ondo_metadata_fees_status_and_funding() -> Result<()> {
        let cfg = load_config(None)?;
        for (perp, section, raw, quote, base, banned) in [
            (true, "perps", "NVDA-USD.P", "USD", "NVDA", "SKHYNIX-USD.P"),
            (false, "spot", "SPYon-USDC", "USDC", "SPYon", "SKHX-USDC"),
        ] {
            let meta = |market, base, disabled| json!({"market":market,"pair":{"base":base,"quote":quote},"makerFee":"0.0002","takerFee":"0.0006","disabled":disabled,"tags":[if perp {"Stock"} else {"ETF"}],"tradingState":"TRADING","fundingIntervalDivisions":8});
            let ticker = |market, base, bid| json!({"market":market,"baseCurrency":base,"quoteCurrency":quote,"bid":bid,"ask":"131.05","fundingRate":"0.0000125","indexPrice":"131.04","disabled":false});
            let metadata = json!({"success":true,"result":{section:{"tradingPairs":[meta(raw,base,false),meta(banned,"SKHX",false),meta("TSLA-USD.P","TSLA",true),meta("AMD-USD.P","AMD",false)]}}});
            let payload = json!({"success":true,"result":[ticker(raw,base,"131.04"),ticker(banned,"SKHX","130"),ticker("TSLA-USD.P","TSLA","130"),ticker("AMD-USD.P","AMD","131.06"),null]});
            let result = parse_ondo(&cfg, perp, &metadata, &payload);
            assert_eq!(result.quotes.len(), 1);
            let q = &result.quotes[0];
            assert_eq!(q.canonical_asset, if perp { "NVDA" } else { "SPY" });
            assert_eq!(q.taker_bps, Some(0.0006 * 10_000.0));
            assert_eq!(q.maker_bps, Some(2.0));
            assert_eq!(q.funding_interval_hours, perp.then_some(1.0));
            assert_eq!(q.funding_rate_period, perp.then_some(0.0000125));
            let depth = json!({"success":true,"result":{"market":raw,"time":"2026-12-08T19:07:33Z","asks":[["131.05","11.43"]],"bids":[["131.03","16"]]}});
            let book = parse_book(raw, &depth)?;
            assert_eq!(book.bid(), Some(131.03));
            assert!(book.ts_ms.is_some());
        }
        Ok(())
    }
    #[test]
    fn explicit_pre_ipo_tag_takes_priority_over_stock_tag() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let markets = json!({"success":true,"result":{"perps":{"tradingPairs":[
            {"market":"PRIVATECO-USD.P","pair":{"base":"PRIVATECO","quote":"USD"},"tags":["Stock","Pre-IPO"]}
        ]}}});
        let ticker =
            json!({"success":true,"result":[{"market":"PRIVATECO-USD.P","bid":"100","ask":"101"}]});
        let snapshot = parse_ondo(&cfg, true, &markets, &ticker);
        assert_eq!(snapshot.quotes[0].asset_class, AssetClass::PreIpo);
        Ok(())
    }
}
