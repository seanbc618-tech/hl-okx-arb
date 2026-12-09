use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::{ensure, Result};
use serde_json::Value;
use serde_json::json;
const HL: &str = "https://api.hyperliquid.xyz/info";

/// Parse one HIP-3 builder's aligned universe and asset contexts.
pub fn parse_hl_hip3(cfg: &Config, dex: &str, response: &Value) -> VenueSnapshot {
    let venue = format!("hl_hip3_{dex}");
    let universe = rows(&item(response, 0)["universe"]);
    let contexts = rows(item(response, 1));
    let aligned = universe.len() == contexts.len() && !dex.is_empty() && safe_symbol(dex);
    snapshot(
        &venue,
        aligned
            .then_some(universe)
            .into_iter()
            .flatten()
            .zip(contexts)
            .filter_map(|(market, ctx)| {
                let raw = market["name"].as_str()?;
                if raw.split_once(':')?.0 != dex || market["isDelisted"] == true {
                    return None;
                }
                let (bid, ask) = if ctx["impactPxs"].is_null() {
                    let mid = positive(&ctx["midPx"])?;
                    (mid, mid)
                } else {
                    (
                        positive(item(&ctx["impactPxs"], 0))?,
                        positive(item(&ctx["impactPxs"], 1))?,
                    )
                };
                let mut q = quote(
                    cfg,
                    GlobalVenueId::HlHip3,
                    &venue,
                    raw,
                    "USD",
                    InstrumentKind::Perpetual,
                    bid,
                    ask,
                )?;
                q.executable_top = false;
                q.maker_bps = Some(1.5);
                q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
                q.funding_rate_period = number(&ctx["funding"]);
                q.funding_interval_hours = Some(1.0);
                q.index_price = positive(&ctx["oraclePx"]);
                q.mark_price = positive(&ctx["markPx"]);
                q.quote_volume_24h = number(&ctx["dayNtlVlm"]);
                q.open_interest = number(&ctx["openInterest"]);
                Some(q)
            }),
    )
}


fn parse_book(symbol: &str, response: &Value) -> Result<Book> {
    ensure!(response["coin"] == symbol, "invalid HIP-3 book identity");
    let levels = &response["levels"];
    normalize_book(item(levels,0), item(levels,1), "px", "sz", response["time"].as_i64())
}

pub struct HlHip3Adapter { dex: String }
impl HlHip3Adapter {
    pub fn new(dex: &str) -> Self { Self { dex: dex.into() } }
}
impl GlobalVenueAdapter for HlHip3Adapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::HlHip3 }
    fn venue_name(&self) -> String { format!("hl_hip3_{}", self.dex) }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let dex = &self.dex;
        ensure!(!dex.is_empty() && dex.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "invalid HIP-3 dex");
        let response = client.post_json(HL, &json!({"type":"metaAndAssetCtxs","dex":dex}), TIMEOUT)?;
        Ok(parse_hl_hip3(cfg, dex, &response))
    }
    fn fetch_l2_book(&self, client: &PublicClient, quote: &MarketQuote, depth: usize) -> Result<Book> {
        let symbol = &quote.raw_symbol;
        let valid = safe_symbol(symbol) && symbol.split_once(':').is_some_and(|(dex, _)| dex == self.dex);
        super::fetch_depth(self, quote, depth, valid, || {
            let response = client.post_json(HL, &json!({"type":"l2Book","coin":symbol}), TIMEOUT)?;
            parse_book(symbol, &response)
        })
    }
}

#[cfg(test)]
mod tests {
use super::*;
use crate::config::load_config;
#[test]
fn hip3_uses_aligned_contexts_and_exact_hourly_funding() -> Result<()> {
    let cfg = load_config(None)?;
    let response = json!([{"universe":[{"name":"xyz:NVDA"},{"name":"xyz:SKHYNIX"},{"name":"xyz:ETH"},{"name":"xyz:SOL"}]},[
        {"funding":"0.00000625","markPx":"130.0","oraclePx":"131.0","impactPxs":["129.0","131.0"]},
        {"midPx":"100"}, {"impactPxs":["2","1"]}, {"midPx":"42"}
    ]]);
    let snapshot = parse_hl_hip3(&cfg, "xyz", &response);
    assert_eq!(snapshot.venue, "hl_hip3_xyz");
    assert_eq!(snapshot.quotes.len(), 2);
    assert_eq!(snapshot.quotes[0].funding_rate_period, Some(0.00000625));
    assert_eq!(snapshot.quotes[0].funding_interval_hours, Some(1.0));
    assert_eq!(snapshot.quotes[1].bid, 42.0);
    assert!(!snapshot.quotes[1].executable_top);
    assert!(parse_hl_hip3(&cfg, "xyz", &json!([{"universe":[{}]},[]]))
        .quotes
        .is_empty());
    let book = parse_book(
        "xyz:NVDA",
        &json!({"coin":"xyz:NVDA","time":1796756749946i64,"levels":[[{"px":"130","sz":"2"}],[{"px":"131","sz":"3"}]]}),
    )?;
    assert_eq!(book.ts_ms, Some(1796756749946));
    Ok(())
}

}
