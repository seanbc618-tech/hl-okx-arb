//! Read-only public market data for global crypto and RWA venues.

pub mod adapters;
pub mod scan;

use crate::{
    universe::{is_banned, is_banned_from_cfg},
    Config,
};
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    Crypto,
    Equity,
    Etf,
    Commodity,
    Fx,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstrumentKind {
    Spot,
    Perpetual,
    Oracle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalVenueId {
    OndoPerp,
    OndoSpot,
    HlHip3,
    Lighter,
    Paradex,
    Aster,
    Ostium,
}

impl GlobalVenueId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OndoPerp => "ondo_perp",
            Self::OndoSpot => "ondo_spot",
            Self::HlHip3 => "hl_hip3",
            Self::Lighter => "lighter",
            Self::Paradex => "paradex",
            Self::Aster => "aster",
            Self::Ostium => "ostium",
        }
    }
}

/// Public quote in native quote currency. Fees are bps and funding is decimal per settlement.
#[derive(Clone, Debug, Serialize)]
pub struct MarketQuote {
    pub venue_id: GlobalVenueId,
    pub venue: String,
    pub raw_symbol: String,
    pub canonical_asset: String,
    pub quote_currency: String,
    pub asset_class: AssetClass,
    pub instrument_kind: InstrumentKind,
    pub bid: f64,
    pub ask: f64,
    /// False when the quote is derived from impact prices, a mid, or an oracle.
    pub executable_top: bool,
    pub mark_price: Option<f64>,
    pub index_price: Option<f64>,
    pub funding_rate_period: Option<f64>,
    pub funding_interval_hours: Option<f64>,
    pub maker_bps: Option<f64>,
    pub taker_bps: Option<f64>,
    pub market_id: Option<u64>,
    pub market_open: Option<bool>,
    pub has_l2_book: bool,
    pub ts_ms: Option<i64>,
    pub quote_volume_24h: Option<f64>,
    pub open_interest: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct VenueSnapshot {
    pub venue: String,
    pub quotes: Vec<MarketQuote>,
}

/// Normalize an instrument symbol and enforce the built-in symbol blacklist.
pub fn canonical_asset(raw_symbol: &str, venue: &str) -> Option<String> {
    normalize_checked(raw_symbol, venue, None)
}

/// Normalize a symbol and check both the built-in and configured blacklists.
pub fn canonical_asset_from_cfg(raw_symbol: &str, venue: &str, cfg: &Config) -> Option<String> {
    normalize_checked(raw_symbol, venue, Some(cfg))
}

fn normalize_checked(raw: &str, venue: &str, cfg: Option<&Config>) -> Option<String> {
    let banned = |symbol: &str| {
        is_banned(symbol, None, None)
            || cfg.is_some_and(|cfg| {
                is_banned_from_cfg(symbol, cfg)
                    || cfg
                        .blacklist
                        .exact_tokens
                        .iter()
                        .any(|entry| entry.eq_ignore_ascii_case(symbol.trim()))
                    || cfg.blacklist.prefixes.iter().any(|prefix| {
                        !prefix.is_empty() && symbol.trim().to_ascii_uppercase().starts_with(prefix)
                    })
            })
    };
    if banned(raw) {
        return None;
    }
    let venue = venue.to_ascii_lowercase();
    let upper = raw.trim().to_ascii_uppercase();
    let mut base = upper
        .rsplit_once(':')
        .map_or(upper.as_str(), |(_, rhs)| rhs);
    if let Some((left, right)) = base.split_once('/') {
        if currency(left) && currency(right) {
            base = base.trim();
            let pair = base.replace('/', "");
            return (!banned(left) && !banned(right) && !banned(&pair)).then_some(pair);
        }
        base = left;
    }
    if let Some((left, _)) = base.split_once('-') {
        base = left;
    } else if matches!(
        venue.as_str(),
        "aster" | "paradex" | "ondo_perp" | "ondo_spot" | "okx" | "ostium"
    ) && !(venue == "ostium" && classify_asset(base) == AssetClass::Fx)
    {
        base = ["USDT", "USDC", "USD"]
            .into_iter()
            .find_map(|quote| base.strip_suffix(quote).filter(|s| !s.is_empty()))
            .unwrap_or(base);
    }
    if venue == "ondo_spot" {
        if let Some(ticker) = base.strip_suffix("ON") {
            if matches!(
                classify_asset(ticker),
                AssetClass::Equity | AssetClass::Etf | AssetClass::Commodity
            ) || banned(ticker)
            {
                base = ticker;
            }
        }
    }
    if banned(base) {
        return None;
    }
    // These venue symbols collide with unrelated instruments in live snapshots.
    base = match (venue.as_str(), base) {
        ("aster", "BB") => "BB.CRYPTO",
        ("aster" | "lighter", "SPX") => "SPX.CRYPTO",
        ("lighter", "PRL") => "LIGHTER.PRL",
        ("hl_hip3_xyz", "QNT") => "XYZ.QNT",
        _ => base,
    };
    (!base.is_empty()
        && base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
        && !banned(base))
    .then(|| base.to_owned())
}

fn currency(symbol: &str) -> bool {
    matches!(
        symbol,
        "USD" | "EUR" | "GBP" | "JPY" | "CHF" | "AUD" | "CAD" | "NZD" | "CNH" | "SGD"
    )
}

/// Classify recognized tickers. Unrecognized tickers retain an unknown class.
pub fn classify_asset(asset: &str) -> AssetClass {
    let upper = asset.to_ascii_uppercase();
    match upper.as_str() {
        "BB" | "OPENAI" | "SNDK" | "BMNR" | "NVDA" | "AAPL" | "MSFT" | "TSLA" | "AMZN" | "GOOG"
        | "GOOGL" | "META" | "AMD" | "COIN" | "MSTR" | "PLTR" | "HOOD" | "INTC" | "AVGO"
        | "BRK.B" => AssetClass::Equity,
        "SPY" | "QQQ" | "IWM" | "DIA" | "VOO" | "VTI" | "GLD" | "SLV" | "TLT" | "USO" => {
            AssetClass::Etf
        }
        "XAU" | "XAG" | "GOLD" | "SILVER" | "WTI" | "BRENT" | "BRENTOIL" | "OIL" | "NATGAS"
        | "COPPER" => AssetClass::Commodity,
        "BB.CRYPTO" | "SPX.CRYPTO" | "QNT" | "BTC" | "ETH" | "SOL" | "HYPE" | "AAVE" | "XRP"
        | "BNB" | "DOGE" | "SUI" | "ADA" | "AVAX" | "LINK" | "LTC" | "ARB" | "OP" | "ONDO"
        | "USDC" | "USDT" => AssetClass::Crypto,
        pair if pair
            .split_at_checked(3)
            .is_some_and(|(base, quote)| currency(base) && currency(quote)) =>
        {
            AssetClass::Fx
        }
        _ => AssetClass::Unknown,
    }
}

pub fn is_rwa_class(class: AssetClass) -> bool {
    matches!(
        class,
        AssetClass::Equity | AssetClass::Etf | AssetClass::Commodity | AssetClass::Fx
    )
}

#[cfg(test)]
mod tests;
