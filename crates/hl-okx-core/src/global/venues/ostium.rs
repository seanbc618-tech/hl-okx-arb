use super::{util::*, GlobalVenueAdapter, TIMEOUT};
use crate::{global::{GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot}, http::PublicClient, types::Book, Config};
use anyhow::Result;
use serde_json::Value;
const OSTIUM: &str = "https://metadata-backend.ostium.io";

/// Parse Ostium oracle quotes, including closed-market quotes with explicit status.
pub fn parse_ostium(cfg: &Config, response: &Value) -> VenueSnapshot {
    let id = GlobalVenueId::Ostium;
    let venue = id.as_str();
    snapshot(
        venue,
        rows(response).iter().filter_map(|row| {
            let base = row["from"].as_str()?;
            let denom = row["to"].as_str()?;
            let raw = format!("{base}/{denom}");
            let mut q = quote(
                cfg,
                id,
                venue,
                &raw,
                denom,
                InstrumentKind::Oracle,
                positive(&row["bid"])?,
                positive(&row["ask"])?,
            )?;
            q.index_price = positive(&row["mid"]);
            q.taker_bps = Some(q.venue_id.default_taker_fee_bps());
            q.market_open = row["isMarketOpen"]
                .as_bool()
                .zip(row["isDayTradingClosed"].as_bool())
                .map(|(open, closed)| open && !closed);
            q.ts_ms = row["timestampSeconds"]
                .as_i64()
                .and_then(|ts| ts.checked_mul(1000));
            Some(q)
        }),
    )
}


pub struct OstiumAdapter;
impl GlobalVenueAdapter for OstiumAdapter {
    fn id(&self) -> GlobalVenueId { GlobalVenueId::Ostium }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot> {
        let response = client.get_json(&format!("{OSTIUM}/PricePublish/latest-prices"), TIMEOUT)?;
        Ok(parse_ostium(cfg, &response))
    }
    fn fetch_l2_book(&self, _: &PublicClient, _: &MarketQuote, _: usize) -> Result<Book> {
        anyhow::bail!("Ostium only publishes oracle quotes")
    }
}

#[cfg(test)]
mod tests {
use super::*;
use crate::config::load_config;
use serde_json::json;
#[test]
fn filters_bad_quotes() -> Result<()> {
    let cfg = load_config(None)?;
    let ostium = |base, open, closed| json!({"from":base,"to":"USD","bid":1.086,"mid":1.0863,"ask":1.0864,"isMarketOpen":open,"isDayTradingClosed":closed,"timestampSeconds":1796756752});
    let out = parse_ostium(
        &cfg,
        &json!([
            ostium("EUR", true, false),
            ostium("GBP", true, true),
            ostium("AUD", false, false),
            ostium("SKHY", true, false),
            {}
        ]),
    );
    assert_eq!(out.quotes.len(), 3);
    assert_eq!(out.quotes[0].canonical_asset, "EURUSD");
    assert_eq!(out.quotes[0].market_open, Some(true));
    assert_eq!(out.quotes[1].market_open, Some(false));
    assert_eq!(out.quotes[2].market_open, Some(false));
    assert!(!out.quotes[0].has_l2_book);
    assert_eq!(out.quotes[0].ts_ms, Some(1796756752000));
    Ok(())
}

}
