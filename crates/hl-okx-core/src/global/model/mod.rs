//! Read-only public market data for global crypto and RWA venues.

use crate::Config;
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    Crypto,
    Equity,
    PreIpo,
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

macro_rules! domain_venue_ids {
    ($($module:ident => [$($id:ident($name:literal, $dex:ident, $fee:literal) => $adapter:expr),+ $(,)?]),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
        pub enum GlobalVenueId {
            $($(#[serde(rename = $name)] $id),+),+
        }

        impl GlobalVenueId {
            pub fn as_str(self) -> &'static str {
                match self {
                    $($(Self::$id => $name),+),+
                }
            }
        }
        impl GlobalVenueId {
            /// Baseline taker fee for historical accounting or static quotes.
            /// Venues with instrument-specific fees can publish different quote fees.
            pub const fn default_taker_fee_bps(self) -> f64 {
                match self { $($(Self::$id => $fee),+),+ }
            }
        }
    };
}
// Only the IDs and their stable wire names are expanded into the domain model.
super::venues::venue_registry!(domain_venue_ids);

/// Native quote for the venue's default historical instrument.
pub fn venue_settlement_quote(venue: &str) -> Option<&'static str> {
    let venue = venue.trim().to_ascii_lowercase();
    if venue
        .strip_prefix("hl_hip3_")
        .is_some_and(|dex| !dex.is_empty())
    {
        return Some("USD");
    }
    let id = super::venues::VENUES
        .iter()
        .copied()
        .find(|id| id.as_str() == venue)?;
    use GlobalVenueId::*;
    Some(match id {
        CoinbaseSpot | BitfinexSpot | KrakenSpot | CryptocomSpot | CryptocomPerp | KrakenPerp
        | HlHip3 | ExtendedPerp | OndoPerp | Paradex | Ostium => "USD",
        HlPerp | Lighter | BackpackPerp | DydxPerp | DeribitPerp | OndoSpot => "USDC",
        BinanceSpot | BinancePerp | OkxSpot | OkxPerp | BybitSpot | BybitPerp | GateSpot
        | GatePerp | BitgetSpot | BitgetPerp | KucoinSpot | KucoinPerp | MexcSpot | MexcPerp
        | BingxSpot | BingxPerp | HtxSpot | HtxPerp | WooPerp | Aster | BitfinexPerp
        | WhitebitPerp | WeexPerp | PoloniexSpot | XtSpot => "USDT",
    })
}

pub(super) fn instrument_settlement_quote(venue: &str, symbol: &str) -> Option<&'static str> {
    let symbol = symbol.to_ascii_uppercase();
    let known = |q: &str| ["USD", "USDC", "USDT"].into_iter().find(|c| *c == q);
    let quote = match venue {
        "kucoin_perp" => ["USDC", "USDT"]
            .into_iter()
            .find(|q| symbol.ends_with(&format!("{q}M"))),
        "bybit_perp" | "binance_perp" | "aster" | "ondo_spot" => ["USDC", "USDT", "USD"]
            .into_iter()
            .find(|q| symbol.ends_with(q)),
        "lighter" | "ostium" => symbol.rsplit_once('/').and_then(|(_, q)| known(q)),
        "backpack_perp" => symbol
            .strip_suffix("_PERP")
            .and_then(|s| s.rsplit_once('_'))
            .and_then(|(_, q)| known(q)),
        "paradex" | "ondo_perp" => symbol
            .strip_suffix("-PERP")
            .or_else(|| symbol.strip_suffix(".P"))
            .and_then(|s| s.rsplit_once('-'))
            .and_then(|(_, q)| known(q)),
        _ => None,
    };
    quote.or_else(|| venue_settlement_quote(venue))
}

impl GlobalVenueId {
    pub const fn instrument_kind(self) -> InstrumentKind {
        match self {
            Self::OndoSpot
            | Self::BinanceSpot
            | Self::OkxSpot
            | Self::BybitSpot
            | Self::BitgetSpot
            | Self::KucoinSpot
            | Self::BingxSpot
            | Self::PoloniexSpot
            | Self::XtSpot
            | Self::CryptocomSpot
            | Self::HtxSpot
            | Self::MexcSpot
            | Self::BitfinexSpot
            | Self::CoinbaseSpot
            | Self::KrakenSpot
            | Self::GateSpot => InstrumentKind::Spot,
            Self::Ostium => InstrumentKind::Oracle,
            _ => InstrumentKind::Perpetual,
        }
    }
}

pub fn is_spot_venue(venue: &str) -> bool {
    super::venues::VENUES
        .iter()
        .any(|id| id.as_str() == venue && id.instrument_kind() == InstrumentKind::Spot)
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

#[derive(Clone)]
pub struct GlobalScanConfig {
    pub venues: Vec<GlobalVenueId>,
    pub hip3_dexs: Vec<String>,
    pub asset_classes: Vec<AssetClass>,
    pub assets: Vec<String>,
    pub notional_usd: f64,
    pub verify_top: usize,
    pub depth_levels: usize,
    pub min_quote_volume_usd: f64,
    pub max_index_diverge_bps: f64,
    pub clean_only: bool,
}

impl GlobalScanConfig {
    pub(super) fn venue_count(&self) -> usize {
        self.venues
            .iter()
            .map(|id| {
                if *id == GlobalVenueId::HlHip3 {
                    self.hip3_dexs.len()
                } else {
                    1
                }
            })
            .sum()
    }

    pub(crate) fn validate(&self, cfg: &Config) -> anyhow::Result<()> {
        anyhow::ensure!(!self.venues.is_empty(), "at least one venue is required");
        anyhow::ensure!(
            self.venues
                .iter()
                .map(|v| v.as_str())
                .collect::<BTreeSet<_>>()
                .len()
                == self.venues.len(),
            "duplicate --venue"
        );
        if self.venues.contains(&GlobalVenueId::HlHip3) {
            anyhow::ensure!(
                !self.hip3_dexs.is_empty(),
                "at least one --hip3-dex is required"
            );
            let mut seen = BTreeSet::new();
            for dex in &self.hip3_dexs {
                anyhow::ensure!(
                    !dex.is_empty() && dex.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "invalid --hip3-dex {dex:?}"
                );
                anyhow::ensure!(
                    seen.insert(dex.to_ascii_lowercase()),
                    "duplicate --hip3-dex {dex:?}"
                );
            }
        }
        anyhow::ensure!(
            self.notional_usd.is_finite() && self.notional_usd > 0.,
            "--notional-usd must be finite and positive"
        );
        anyhow::ensure!(
            (1..=1000).contains(&self.depth_levels),
            "depth_levels must be between 1 and 1000"
        );
        anyhow::ensure!(
            self.min_quote_volume_usd.is_finite() && self.min_quote_volume_usd >= 0.,
            "invalid minimum quote volume"
        );
        anyhow::ensure!(
            self.max_index_diverge_bps.is_finite() && self.max_index_diverge_bps >= 0.0,
            "--max-index-diverge-bps must be finite and non-negative"
        );
        for asset in &self.assets {
            anyhow::ensure!(
                canonical_asset_from_cfg(asset, "", cfg)
                    .is_some_and(|a| a.eq_ignore_ascii_case(asset)),
                "invalid or blacklisted --asset {asset:?}"
            );
        }
        Ok(())
    }
}

mod identity;
pub(super) use identity::bitfinex_spot_base;
pub use identity::{canonical_asset, canonical_asset_from_cfg, classify_asset, is_rwa_class};
#[cfg(test)]
#[path = "tests.rs"]
mod live_identity_tests;
