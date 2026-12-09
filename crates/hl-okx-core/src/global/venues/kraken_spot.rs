//! Public Kraken fiat-USD spot quotes and depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::{Map, Value};

const ROOT: &str = "https://api.kraken.com/0/public";
pub struct KrakenSpotAdapter;

fn result(doc: &Value) -> Result<&Map<String, Value>> {
    ensure!(doc["error"].as_array().is_some_and(Vec::is_empty), "Kraken spot error: {}", doc["error"]);
    doc["result"].as_object().context("missing Kraken spot result")
}

fn symbol_safe(symbol: &str) -> bool {
    symbol.strip_suffix("USD").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
}

fn parse(cfg: &Config, pairs: &Value, tickers: &Value) -> Result<VenueSnapshot> {
    let tickers = result(tickers)?;
    Ok(snapshot("kraken_spot", result(pairs)?.iter().filter_map(|(key, pair)| {
        let base = pair["wsname"].as_str()?.strip_suffix("/USD")?;
        let symbol = pair["altname"].as_str()?;
        if pair["status"] != "online" || key.ends_with(".d") || !symbol_safe(symbol)
            || symbol.strip_suffix("USD") != Some(base) {
            return None;
        }
        let row = tickers.get(key).or_else(|| tickers.get(symbol))?;
        let mut q = spot_quote(cfg, GlobalVenueId::KrakenSpot, symbol, base, "USD",
            positive(&row["b"][0])?, positive(&row["a"][0])?)?;
        q.quote_volume_24h = positive(&row["v"][1]).zip(positive(&row["p"][1]).or(q.mark_price)).map(|(v,p)| v*p).filter(|v| v.is_finite());
        Some(q)
    })))
}

fn book(doc: &Value) -> Result<Book> {
    let rows = result(doc)?;
    ensure!(rows.len() == 1, "unexpected Kraken spot book count");
    let data = rows.values().next().context("missing Kraken spot book")?;
    normalize_book(&data["bids"], &data["asks"], "price", "size", None)
}

impl GlobalVenueAdapter for KrakenSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::KrakenSpot }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let pairs = client.get_json(&format!("{ROOT}/AssetPairs"), TIMEOUT)?;
        let tickers = client.get_json(&format!("{ROOT}/Ticker"), TIMEOUT)?;
        parse(cfg, &pairs, &tickers)
    }

    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, symbol_safe(symbol), || {
            book(&client.get_json(&format!("{ROOT}/Depth?pair={symbol}&count=100"), TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn aliases_darkpool_blacklist_and_base_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let pairs = json!({"error":[],"result":{
            "XXBTZUSD":{"status":"online","altname":"XBTUSD","wsname":"XBT/USD"},
            "XDGUSD":{"status":"online","altname":"XDGUSD","wsname":"XDG/USD"},
            "XXBTZUSD.d":{"status":"online","altname":"XBTUSD","wsname":"XBT/USD"},
            "SKHYSTOCKUSD":{"status":"online","altname":"SKHYSTOCKUSD","wsname":"SKHYSTOCK/USD"}
        }});
        let quote = json!({"b":["99"],"a":["101"],"v":["1","2"],"p":["99","100"]});
        let tickers = json!({"error":[],"result":{"XXBTZUSD":quote,"XDGUSD":quote,"XXBTZUSD.d":quote,"SKHYSTOCKUSD":quote}});
        let snapshot = parse(&cfg, &pairs, &tickers)?;
        let mut assets: Vec<_> = snapshot.quotes.iter().map(|q| q.canonical_asset.as_str()).collect();
        assets.sort_unstable();
        assert_eq!(assets, ["BTC", "DOGE"]);
        assert!(snapshot.quotes.iter().all(|q| q.quote_currency == "USD"));
        let depth = |bid| json!({"error":[],"result":{"XXBTZUSD":{"bids":[[bid,"2",123]],"asks":[["101","3",123]]}}});
        assert_eq!(book(&depth("99"))?.asks[0].sz_base, 3.);
        assert!(book(&depth("102")).is_err());
        Ok(())
    }
}
