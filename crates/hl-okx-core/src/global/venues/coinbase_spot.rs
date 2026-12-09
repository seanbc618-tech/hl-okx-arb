//! Public Coinbase Exchange fiat-USD spot quotes and depth.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Context, Result};
use serde_json::Value;

const ROOT: &str = "https://api.exchange.coinbase.com";
// Exchange has no anonymous bulk BBO endpoint. Bound fan-out to major cash markets.
const MARKETS: &[&str] = &["BTC-USD", "ETH-USD", "SOL-USD", "XRP-USD", "DOGE-USD", "ADA-USD"];
pub struct CoinbaseSpotAdapter;

fn base(symbol: &str) -> Option<&str> {
    symbol.strip_suffix("-USD").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
}

fn online(product: &Value) -> Option<&str> {
    let symbol = product["id"].as_str()?;
    (product["status"] == "online" && product["quote_currency"] == "USD"
        && product["base_currency"].as_str() == Some(base(symbol)?)
        && ["trading_disabled","cancel_only","post_only","auction_mode"].iter().all(|key| product[key] != true))
        .then_some(symbol)
}

fn ticker(cfg: &Config, symbol: &str, doc: &Value) -> Option<MarketQuote> {
    let mut q = spot_quote(cfg, GlobalVenueId::CoinbaseSpot, symbol, base(symbol)?, "USD",
        positive(&doc["bid"])?, positive(&doc["ask"])?)?;
    q.quote_volume_24h = positive(&doc["volume"]).zip(q.mark_price).map(|(v,p)| v*p).filter(|v| v.is_finite());
    // Ticker time is the last match time, not a BBO observation timestamp.
    Some(q)
}

fn book(doc: &Value) -> Result<Book> {
    normalize_book(&doc["bids"], &doc["asks"], "price", "size", None)
}

impl GlobalVenueAdapter for CoinbaseSpotAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::CoinbaseSpot }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let doc = client.get_json(&format!("{ROOT}/products"), TIMEOUT)?;
        let rows = doc.as_array().context("missing Coinbase products")?;
        let available = |symbol: &&str| rows.iter().any(|p| online(p) == Some(*symbol));
        let mut quotes = Vec::new();
        let mut failures = Vec::new();
        std::thread::scope(|scope| {
            let jobs: Vec<_> = MARKETS.iter().copied().filter(available).map(|symbol| {
                (symbol, scope.spawn(move || client.get_json(&format!("{ROOT}/products/{symbol}/ticker"), TIMEOUT)))
            }).collect();
            for (symbol, job) in jobs {
                match job.join() {
                    Ok(Ok(doc)) => quotes.extend(ticker(cfg, symbol, &doc)),
                    Ok(Err(err)) => failures.push(format!("{symbol}: {err}")),
                    Err(_) => failures.push(format!("{symbol}: ticker worker failed")),
                }
            }
        });
        ensure!(!quotes.is_empty(), "no valid Coinbase USD tickers: {}", failures.join("; "));
        Ok(snapshot(self.id().as_str(), quotes.into_iter()))
    }

    fn fetch_l2_book(&self, client: &PublicClient, q: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &q.raw_symbol;
        super::fetch_depth(self, q, depth, MARKETS.contains(&symbol.as_str()), || {
            book(&client.get_json(&format!("{ROOT}/products/{symbol}/book?level=2"), TIMEOUT)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn online_usd_quotes_and_base_depth() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let product = json!({"id":"BTC-USD","base_currency":"BTC","quote_currency":"USD","status":"online"});
        assert_eq!(online(&product), Some("BTC-USD"));
        let mut halted = product;
        halted["auction_mode"] = json!(true);
        assert!(online(&halted).is_none());
        let row = json!({"bid":"99","ask":"101","volume":"3"});
        let q = ticker(&cfg, "BTC-USD", &row).context("missing fixture quote")?;
        assert_eq!(q.quote_currency, "USD");
        assert_eq!(q.quote_volume_24h, Some(300.));
        assert!(ticker(&cfg, "CSOPSKHYNIX2L-USD", &row).is_none());
        assert!(ticker(&cfg, "BTC-USDT", &row).is_none());
        assert_eq!(book(&json!({"bids":[["99","3",1]],"asks":[["101","2",2]]}))?.asks[0].sz_base, 2.);
        assert!(book(&json!({"bids":[["102","3",1]],"asks":[["101","2",2]]})).is_err());
        Ok(())
    }
}
