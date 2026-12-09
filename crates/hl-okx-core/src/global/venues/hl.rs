//! Hyperliquid main perpetual universe and public L2 books.
use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Result};
use serde_json::{json, Value};

const INFO: &str = "https://api.hyperliquid.xyz/info";

pub struct HlPerpAdapter;

fn parse_quotes(cfg: &Config, response: &Value) -> VenueSnapshot {
    let id = GlobalVenueId::HlPerp;
    let venue = id.as_str();
    let markets = rows(&item(response, 0)["universe"]);
    let contexts = rows(item(response, 1));
    snapshot(venue, markets.iter().zip(contexts).filter_map(|(market, ctx)| {
        let symbol = market["name"].as_str()?;
        if markets.len() != contexts.len() || market["isDelisted"] == true
            || !safe_symbol(symbol) || symbol.contains(':') {
            return None;
        }
        let impact = &ctx["impactPxs"];
        let (bid, ask) = if impact.is_null() {
            let mid = positive(&ctx["midPx"])?;
            (mid, mid)
        } else {
            (positive(item(impact, 0))?, positive(item(impact, 1))?)
        };
        let mut q = quote(cfg, id, venue, symbol, "USDC", InstrumentKind::Perpetual, bid, ask)?;
        q.executable_top = false;
        q.mark_price = positive(&ctx["markPx"]);
        q.index_price = positive(&ctx["oraclePx"]);
        q.funding_rate_period = number(&ctx["funding"]);
        q.funding_interval_hours = Some(1.0);
        q.quote_volume_24h = number(&ctx["dayNtlVlm"]);
        q.open_interest = number(&ctx["openInterest"]);
        q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
        q.maker_bps = Some(1.5);
        Some(q)
    }))
}

fn parse_book(symbol: &str, response: &Value) -> Result<Book> {
    ensure!(response["coin"] == symbol, "invalid Hyperliquid book identity");
    let levels = &response["levels"];
    normalize_book(item(levels, 0), item(levels, 1), "px", "sz", response["time"].as_i64())
}

impl GlobalVenueAdapter for HlPerpAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::HlPerp }

    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let response = client.post_json(INFO, &json!({"type":"metaAndAssetCtxs"}), TIMEOUT)?;
        Ok(parse_quotes(cfg, &response))
    }

    fn fetch_l2_book(&self, client: &PublicClient, quote: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        super::fetch_depth(self, quote, depth, safe_symbol(symbol) && !symbol.contains(':'), || {
            let response = client.post_json(INFO, &json!({"type":"l2Book","coin":symbol}), TIMEOUT)?;
            parse_book(symbol, &response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn main_universe_keeps_hourly_funding_and_rejects_bad_markets() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let result = parse_quotes(&cfg, &json!([
            {"universe":[{"name":"BTC"},{"name":"ETH","isDelisted":true},{"name":"SKHYNIXA"},{"name":"SKHX"},{"name":"SKHY"},{"name":"SOL"}]},
            [{"funding":"0.0000125","impactPxs":["100","101"],"markPx":"100.5"},{"midPx":"2"},
                {"midPx":"2"},{"midPx":"2"},{"midPx":"2"},{"impactPxs":["10","9"]}]
        ]));
        assert_eq!(result.quotes.len(), 1);
        let q = &result.quotes[0];
        assert_eq!((&*q.canonical_asset, &*q.quote_currency), ("BTC", "USDC"));
        assert_eq!((q.taker_bps,q.maker_bps),(Some(4.5),Some(1.5)));
        assert_eq!((q.funding_rate_period,q.funding_interval_hours),(Some(0.0000125),Some(1.0)));
        let book = parse_book("BTC", &json!({"coin":"BTC","time":123,"levels":[[{"px":"100","sz":"2"}],[{"px":"101","sz":"3"}]]}))?;
        assert_eq!((book.bid(),book.ask(),book.ts_ms),(Some(100.),Some(101.),Some(123)));
        assert_eq!(book.bids[0].sz_base,2.);
        Ok(())
    }
}
