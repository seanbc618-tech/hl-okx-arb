//! Shared pure JSON, quote, book and VWAP helpers.
use super::super::{
    canonical_asset_from_cfg, classify_asset, GlobalVenueId, InstrumentKind, MarketQuote,
    VenueSnapshot,
};
use crate::{
    types::{Book, Level},
    Config,
};
use anyhow::{ensure, Result};
use serde::Serialize;
use serde_json::Value;

pub(super) fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

// serde_json object keys return Null for missing fields. Array access uses get.
pub(super) fn item(value: &Value, index: usize) -> &Value {
    value.get(index).unwrap_or(&Value::Null)
}

pub(super) fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|x| x.is_finite())
}

pub(super) fn positive(value: &Value) -> Option<f64> {
    number(value).filter(|x| *x > 0.0)
}

pub(super) fn decimal_bps(value: &Value) -> Option<f64> {
    number(value)
        .map(|x| x * 10_000.0)
        .filter(|x| x.is_finite())
}

pub(super) fn safe_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

pub(super) fn spot_quote(
    cfg: &Config,
    id: GlobalVenueId,
    symbol: &str,
    asset: &str,
    quote_currency: &str,
    bid: f64,
    ask: f64,
) -> Option<MarketQuote> {
    if ask <= bid
        || matches!(
            asset,
            "USDT"
                | "USDC"
                | "FDUSD"
                | "TUSD"
                | "USDP"
                | "DAI"
                | "BUSD"
                | "USDS"
                | "USD1"
                | "USDE"
                | "PYUSD"
        )
        || ["2L", "2S", "3L", "3S", "5L", "5S"]
            .iter()
            .any(|suffix| asset.strip_suffix(suffix).is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    let mut q = quote(
        cfg,
        id,
        id.as_str(),
        symbol,
        quote_currency,
        InstrumentKind::Spot,
        bid,
        ask,
    )?;
    q.mark_price = Some(bid / 2. + ask / 2.);
    q.index_price = q.mark_price;
    q.taker_bps = Some(id.default_taker_fee_bps());
    Some(q)
}

pub(super) fn quote(
    cfg: &Config,
    id: GlobalVenueId,
    venue: &str,
    raw: &str,
    currency: &str,
    kind: InstrumentKind,
    bid: f64,
    ask: f64,
) -> Option<MarketQuote> {
    if !safe_symbol(currency) || !(bid.is_finite() && ask.is_finite() && bid > 0.0 && ask >= bid) {
        return None;
    }
    let asset = canonical_asset_from_cfg(raw, venue, cfg)?;
    Some(MarketQuote {
        venue_id: id,
        venue: venue.into(),
        raw_symbol: raw.into(),
        canonical_asset: asset.clone(),
        quote_currency: currency.to_ascii_uppercase(),
        asset_class: classify_asset(&asset),
        instrument_kind: kind,
        bid,
        ask,
        executable_top: kind != InstrumentKind::Oracle,
        mark_price: None,
        index_price: None,
        funding_rate_period: None,
        funding_interval_hours: None,
        maker_bps: None,
        taker_bps: None,
        market_id: None,
        market_open: None,
        has_l2_book: kind != InstrumentKind::Oracle,
        ts_ms: None,
        quote_volume_24h: None,
        open_interest: None,
    })
}

pub(super) fn snapshot(venue: &str, quotes: impl Iterator<Item = MarketQuote>) -> VenueSnapshot {
    VenueSnapshot {
        venue: venue.into(),
        quotes: quotes.collect(),
    }
}

fn parse_levels(rows: &[Value], px: &str, size: &str, descending: bool) -> Result<Vec<Level>> {
    let mut levels: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let (price, size) = if row.is_array() {
                (item(row, 0), item(row, 1))
            } else {
                (&row[px], &row[size])
            };
            Some(Level {
                px: positive(price)?,
                sz_base: positive(size)?,
            })
        })
        .collect();
    levels.sort_by(|a, b| {
        if descending {
            b.px.total_cmp(&a.px)
        } else {
            a.px.total_cmp(&b.px)
        }
    });
    let mut grouped: Vec<Level> = Vec::with_capacity(levels.len());
    for level in levels {
        if let Some(last) = grouped.last_mut().filter(|last| last.px == level.px) {
            last.sz_base += level.sz_base;
            ensure!(last.sz_base.is_finite(), "invalid aggregate level size");
        } else {
            grouped.push(level);
        }
    }
    Ok(grouped)
}

#[derive(Debug, Serialize)]
pub struct VwapFill {
    pub average_price: f64,
    pub base_quantity: f64,
    pub notional_usd: f64,
}

/// Fill a USD notional across ordered levels with USD-denominated prices.
/// Convert native quote prices to USD before calling if needed.
pub fn vwap_fill_price(levels: &[Level], notional_usd: f64) -> Option<VwapFill> {
    if !notional_usd.is_finite() || notional_usd <= 0.0 {
        return None;
    }
    let mut consumed_quote = 0.0;
    let mut base_quantity = 0.0;
    for level in levels {
        if !level.px.is_finite()
            || !level.sz_base.is_finite()
            || level.px <= 0.0
            || level.sz_base <= 0.0
        {
            return None;
        }
        let available = level.px * level.sz_base;
        // Compare against cumulative depth instead of repeatedly subtracting
        // from the request. Use the same sum as reported dollar depth.
        let cumulative_depth = consumed_quote + available;
        if notional_usd <= cumulative_depth {
            let fill = (notional_usd - consumed_quote).min(available);
            base_quantity += fill / level.px;
            let average_price = notional_usd / base_quantity;
            return (average_price > 0.0 && average_price.is_finite()).then_some(VwapFill {
                average_price,
                base_quantity,
                notional_usd,
            });
        }
        base_quantity += level.sz_base;
        consumed_quote = cumulative_depth;
    }
    None
}

pub(super) fn normalize_book(
    bids: &Value,
    asks: &Value,
    px: &str,
    size: &str,
    ts_ms: Option<i64>,
) -> Result<Book> {
    let bids = parse_levels(rows(bids), px, size, true)?;
    let asks = parse_levels(rows(asks), px, size, false)?;
    ensure!(
        bids.first()
            .zip(asks.first())
            .is_some_and(|(bid, ask)| bid.px <= ask.px),
        "empty or crossed L2 book"
    );
    Ok(Book {
        bids,
        asks,
        ts_ms,
        request_sent_ms: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vwap_requires_full_notional_and_valid_levels() {
        let levels = [
            Level {
                px: 10.,
                sz_base: 2.,
            },
            Level {
                px: 20.,
                sz_base: 3.,
            },
        ];
        let fill = vwap_fill_price(&levels, 40.0).unwrap();
        assert_eq!(fill.base_quantity, 3.0);
        assert_eq!(fill.average_price, 40.0 / 3.0);
        assert_eq!(vwap_fill_price(&levels, 80.0).unwrap().average_price, 16.0);
        for notional in [0., -1., 80.01, f64::NAN, f64::INFINITY] {
            assert!(vwap_fill_price(&levels, notional).is_none());
        }
        assert!(vwap_fill_price(&[], 1.0).is_none());
        assert!(vwap_fill_price(
            &[Level {
                px: 0.,
                sz_base: 2.
            }],
            1.0
        )
        .is_none());
    }
}
