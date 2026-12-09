//! Read-only public market data for global crypto and RWA venues.

use crate::{
    universe::{is_banned, is_banned_from_cfg},
    Config,
};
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

pub(super) fn bitfinex_spot_base(symbol: &str) -> Option<&str> {
    let pair = symbol.strip_prefix(['t', 'T'])?;
    let base = if let Some((base, quote)) = pair.split_once(':') {
        (quote == "USD").then_some(base)?
    } else {
        pair.strip_suffix("USD")?
    };
    (!base.is_empty()
        && !base.starts_with("TEST")
        && !base.ends_with("F0")
        && base
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
    .then_some(base)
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
    if venue == "kraken_spot" && upper.ends_with(".D") {
        return None;
    }
    let mut base = if venue == "bitfinex_spot" {
        bitfinex_spot_base(&upper)?
    } else {
        upper
            .rsplit_once(':')
            .map_or(upper.as_str(), |(_, rhs)| rhs)
    };
    if let Some((left, right)) = base.split_once('/') {
        if venue != "kraken_spot" && currency(left) && currency(right) {
            base = base.trim();
            let pair = base.replace('/', "");
            return (!banned(left) && !banned(right) && !banned(&pair)).then_some(pair);
        }
        base = left;
    }
    if venue == "kraken_spot" && !upper.contains('/') {
        base = match base {
            "XXBTZUSD" => "XBT",
            "XXDGZUSD" => "XDG",
            _ => base
                .strip_suffix("USD")
                .filter(|b| !b.ends_with('-'))
                .unwrap_or(base),
        };
    }
    if venue == "whitebit_perp" {
        base = upper.strip_suffix("_PERP").unwrap_or(base);
    }
    if venue == "bitfinex_perp" {
        base = upper.strip_prefix('T')?.strip_suffix("F0:USTF0")?;
    }
    if venue == "woo_perp" {
        base = upper.strip_prefix("PERP_")?.strip_suffix("_USDT")?;
    }
    if venue == "cryptocom_spot" {
        base = upper.strip_suffix("_USD").unwrap_or(base);
    }
    if venue == "cryptocom_perp" {
        base = upper.strip_suffix("USD-PERP").unwrap_or(base);
    }
    if venue == "kraken_perp" {
        base = upper.strip_prefix("PF_")?.strip_suffix("USD")?;
    }
    if venue == "kucoin_perp" {
        base = base
            .strip_suffix("USDTM")
            .or_else(|| base.strip_suffix("USDCM"))
            .unwrap_or(base);
    } else if matches!(
        venue.as_str(),
        "gate_perp" | "gate_spot" | "mexc_perp" | "poloniex_spot" | "xt_spot"
    ) {
        base = base.strip_suffix("_USDT").unwrap_or(base);
    } else if venue == "deribit_perp" {
        base = base.strip_suffix("_USDC-PERPETUAL").unwrap_or(base);
    } else if venue == "backpack_perp" {
        if let Some((underlying, _)) = base
            .strip_suffix("_PERP")
            .and_then(|symbol| symbol.rsplit_once('_'))
        {
            base = underlying;
        }
    }
    if let Some((left, _)) = base.split_once('-') {
        base = left;
    } else if matches!(
        venue.as_str(),
        "aster"
            | "paradex"
            | "ondo_perp"
            | "ondo_spot"
            | "okx"
            | "ostium"
            | "bybit_perp"
            | "bitget_perp"
            | "binance_perp"
            | "binance_spot"
            | "htx_spot"
            | "mexc_spot"
            | "bybit_spot"
            | "bitget_spot"
            | "weex_perp"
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
                AssetClass::Equity | AssetClass::PreIpo | AssetClass::Etf | AssetClass::Commodity
            ) || banned(ticker)
            {
                base = ticker;
            }
        }
    }
    if matches!(
        venue.as_str(),
        "kraken_spot" | "coinbase_spot" | "bitfinex_spot" | "mexc_spot"
    ) && ["2L", "2S", "3L", "3S", "5L", "5S"].iter().any(|suffix| {
        base.strip_suffix(suffix)
            .is_some_and(|root| !root.is_empty())
    }) {
        return None;
    }
    if venue == "bitfinex_spot"
        && ["2X", "3X", "5X"]
            .iter()
            .any(|suffix| base.ends_with(suffix))
    {
        return None;
    }
    // Venue namespaces and product suffixes can conceal a banned underlying.
    // Use the underlying only for the blacklist check, preserving product identity.
    let leveraged_underlying = base.strip_prefix("CSOP").and_then(|ticker| {
        ticker
            .strip_suffix("2L")
            .or_else(|| ticker.strip_suffix("2S"))
    });
    let ncsk_underlying = || {
        base.strip_prefix("NCSK").and_then(|ticker| {
            ticker
                .strip_suffix("2USD")
                .or_else(|| ticker.strip_suffix("2JPY"))
        })
    };
    let wrapped_underlying = match venue.as_str() {
        "mexc_perp" => base.strip_suffix("STOCK"),
        "bingx_perp" => ncsk_underlying(),
        "bybit_spot" | "gate_spot" | "bitget_spot" | "kucoin_spot" | "coinbase_spot"
        | "kraken_spot" | "bitfinex_spot" | "mexc_spot" | "poloniex_spot" | "xt_spot" => {
            base.strip_suffix("STOCK").or_else(ncsk_underlying)
        }
        _ => None,
    };
    if leveraged_underlying.is_some_and(&banned) || wrapped_underlying.is_some_and(&banned) {
        return None;
    }
    let banned_alias_prefix =
        |ticker: &str| ticker.starts_with("SKHY") || ticker.starts_with("SKHX");
    if banned(base)
        || (matches!(
            venue.as_str(),
            "whitebit_perp" | "weex_perp" | "poloniex_spot" | "xt_spot"
        ) && (banned_alias_prefix(base)
            || leveraged_underlying.is_some_and(banned_alias_prefix)))
    {
        return None;
    }
    // These venue symbols collide with unrelated instruments in live snapshots.
    base = match (venue.as_str(), base) {
        ("cryptocom_spot" | "cryptocom_perp", "AI") => "CRYPTOCOM.AI",
        ("cryptocom_spot" | "cryptocom_perp", "ON") => "CRYPTOCOM.ON",
        ("cryptocom_spot" | "cryptocom_perp", "CAT") => "CAT.CRYPTO",
        ("cryptocom_spot" | "cryptocom_perp", "BB") => "BB.CRYPTO",
        ("cryptocom_spot" | "cryptocom_perp", "SPX") => "SPX.CRYPTO",
        ("cryptocom_spot" | "cryptocom_perp", "CVX") => "CVX.CRYPTO",
        ("bingx_spot" | "woo_perp" | "poloniex_spot" | "xt_spot", "AI") => "AI.CRYPTO",
        ("bingx_spot" | "woo_perp" | "poloniex_spot" | "xt_spot", "ON") => "ON.CRYPTO",
        ("bingx_spot" | "woo_perp" | "poloniex_spot" | "xt_spot", "CAT") => "CAT.CRYPTO",
        ("bingx_spot" | "woo_perp" | "poloniex_spot" | "xt_spot", "SPX") => "SPX.CRYPTO",
        ("bingx_spot" | "woo_perp" | "poloniex_spot" | "xt_spot", "CVX") => "CVX.CRYPTO",
        ("bingx_spot" | "woo_perp" | "poloniex_spot" | "xt_spot", "BB") => "BB.CRYPTO",
        ("htx_spot", "AI") => "HTX.AI.SPOT",
        ("htx_spot", "ON") => "HTX.ON.SPOT",
        ("htx_spot", "CAT") => "CAT.CRYPTO",
        ("htx_spot" | "htx_perp", "SPX") => "SPX.CRYPTO",
        ("htx_spot" | "htx_perp", "CVX") => "CVX.CRYPTO",
        ("htx_spot" | "htx_perp", "BB") => "BB.CRYPTO",
        ("bitfinex_spot", "IOT") => "IOTA",
        ("bitfinex_spot", "DSH") => "DASH",
        ("bitfinex_spot", "ALG") => "ALGO",
        ("bitfinex_spot", "WBT") => "WBTC",
        ("bitfinex_spot", "WHBT") => "WBT",
        ("mexc_spot", "COP") => "COP.MEXC",
        ("mexc_spot" | "bingx_spot", "XP") => "XP.XPHERE",
        ("mexc_spot" | "cryptocom_spot", "WEN") => "WEN.CRYPTO",
        ("bitfinex_spot" | "mexc_spot", "CAT") => "CAT.CRYPTO",
        ("bitfinex_spot" | "mexc_spot", "CVX") => "CVX.CRYPTO",
        ("bitfinex_spot" | "mexc_spot", "SPX") => "SPX.CRYPTO",
        ("bitfinex_spot" | "mexc_spot", "BB") => "BB.CRYPTO",
        ("mexc_spot", "AI") => "MEXC.AI.SPOT",
        ("mexc_spot", "ON") => "MEXC.ON.SPOT",
        ("kraken_spot", "LIT") => "LIT.LITENTRY",
        ("kraken_spot", "LUNA") => "LUNC",
        ("kraken_spot", "EWT") => "EWT.ENERGYWEB",
        ("kraken_spot", "EDGE") => "EDGE.DEFINITIVE",
        ("kraken_spot", "ONE") => "ONE.ONECHAIN",
        ("kraken_spot" | "mexc_spot", "PEP") => "PEP.PEPECOIN",
        ("kraken_spot", "TCS") => "TCS.BLOCKCHAIN",
        ("kraken_spot", "ADI") => "ADI.NETWORK",
        ("kraken_spot", "XBT") => "BTC",
        ("kraken_spot", "XDG") => "DOGE",
        ("kraken_spot" | "coinbase_spot", "CAT") => "CAT.CRYPTO",
        ("kraken_spot" | "coinbase_spot", "SPX") => "SPX.CRYPTO",
        ("kraken_spot" | "coinbase_spot", "CVX") => "CVX.CRYPTO",
        ("kraken_spot" | "coinbase_spot", "BB") => "BB.CRYPTO",
        ("kraken_spot", "AI") => "KRAKEN.AI.SPOT",
        ("kraken_spot", "ON") => "KRAKEN.ON.SPOT",
        (
            "okx_spot" | "bybit_spot" | "gate_spot" | "bitget_spot" | "kucoin_spot" | "mexc_perp"
            | "weex_perp",
            "CAT",
        ) => "CAT.CRYPTO",
        ("kraken_perp", "SPX") => "SPX.CRYPTO",
        ("kraken_perp", "CVX") => "CVX.CRYPTO",
        ("bybit_spot", "AI") => "BYBIT.AI.SPOT",
        ("bitget_spot", "AI") => "BITGET.AI.SPOT",
        ("kucoin_spot", "AI") => "KUCOIN.AI.SPOT",
        ("bitget_spot", "ON") => "BITGET.ON.SPOT",
        ("kucoin_spot", "ON") => "KUCOIN.ON.SPOT",
        ("gate_spot", "AI") => "GATE.AI.SPOT",
        ("bybit_spot", "ON") => "BYBIT.ON.SPOT",
        ("gate_spot", "ON") => "GATE.ON.SPOT",
        // The same tickers also identify unrelated equity or crypto perpetuals.
        ("bitget_spot" | "kucoin_spot" | "mexc_spot" | "htx_spot" | "bingx_spot", "ACN") => {
            "ACN.AITECH"
        }
        ("kucoin_spot" | "mexc_spot" | "cryptocom_spot" | "bingx_spot", "ADI") => "ADI.NETWORK",
        ("kucoin_spot" | "mexc_spot" | "htx_spot", "ETN") => "ETN.ELECTRONEUM",
        ("kucoin_spot" | "mexc_spot", "EWT") => "EWT.ENERGYWEB",
        ("kucoin_spot" | "mexc_spot" | "bingx_spot", "RIO") => "RIO.REALIO",
        ("kucoin_spot" | "mexc_spot", "NXT") => "NXT.NEXST",
        ("bitget_spot", "RAIN") => "AIN.REALITY",
        ("bitget_spot", "RON") => "ON.REALITY",
        ("bitget_spot", "RT") => "T.REALITY",
        ("gate_spot" | "bingx_spot", "BNC") => "BNC.BIFROST",
        ("gate_spot" | "cryptocom_spot" | "cryptocom_perp", "EDGE") => "EDGE.DEFINITIVE",
        ("gate_spot", "FLY") => "FLY.FLYTRADE",
        ("gate_spot", "MA") => "MA.MINDAI",
        ("gate_spot", "VT") => "VT.VTRADING",
        ("binance_spot", "AI") => "BINANCE.AI",
        ("okx_spot", "AI") => "OKX.AI.SPOT",
        ("gate_perp", "HK50") => "GATE.HK50",
        ("mexc_perp", "JPY") => "JPYUSD",
        ("hl_hip3_xyz", "JPY") => "USDJPY",

        (
            "binance_spot" | "okx_spot" | "bybit_spot" | "gate_spot" | "bitget_spot"
            | "kucoin_spot",
            "BB",
        ) => "BB.CRYPTO",
        (
            "binance_spot" | "okx_spot" | "bybit_spot" | "gate_spot" | "bitget_spot"
            | "kucoin_spot",
            "SPX",
        ) => "SPX.CRYPTO",
        (
            "binance_spot" | "okx_spot" | "bybit_spot" | "gate_spot" | "bitget_spot"
            | "kucoin_spot",
            "CVX",
        ) => "CVX.CRYPTO",

        ("whitebit_perp" | "weex_perp", "BB") => "BB.CRYPTO",
        ("whitebit_perp" | "weex_perp", "CVX") => "CVX.CRYPTO",
        ("weex_perp", "SPX") => "SPX.CRYPTO",
        ("weex_perp", "ON") => "WEEX.ON",
        ("weex_perp", "PRL") => "WEEX.PRL",
        ("weex_perp", "OPENAI") => "WEEX.OPENAI",
        ("weex_perp", "PURR") => "WEEX.PURR",

        (
            "aster" | "bybit_perp" | "bitget_perp" | "gate_perp" | "binance_perp" | "kucoin_perp"
            | "mexc_perp" | "bingx_perp",
            "BB",
        ) => "BB.CRYPTO",
        (
            "aster" | "lighter" | "hl_perp" | "okx_perp" | "bybit_perp" | "bitget_perp"
            | "gate_perp" | "binance_perp" | "kucoin_perp" | "mexc_perp" | "bingx_perp",
            "SPX",
        ) => "SPX.CRYPTO",
        (
            "okx_perp" | "bybit_perp" | "bitget_perp" | "gate_perp" | "binance_perp"
            | "kucoin_perp" | "mexc_perp" | "bingx_perp",
            "CVX",
        ) => "CVX.CRYPTO",
        ("extended_perp", "SPX") => "SPX.CRYPTO",
        ("bitfinex_perp", "IOT") => "IOTA",
        ("hl_perp" | "mexc_spot", "PURR") => "PURR.CRYPTO",
        (
            "aster" | "gate_perp" | "mexc_perp" | "bingx_perp" | "binance_perp" | "kucoin_perp",
            "ON",
        ) => "ON.CRYPTO",
        ("gate_perp", "KR200") => "GATE.KR200",
        ("bitget_perp", "BP") => "BITGET.BP",
        ("bybit_perp", "ANTA") => "BYBIT.ANTA",
        ("hl_hip3_xyz", "STX") => "STX.SEAGATE",
        ("htx_perp", "OPENAI") => "HTX.OPENAI",
        ("okx_perp", "OPENAI") => "OKX.OPENAI",
        ("okx_perp", "QNT") => "OKX.QNT",
        ("okx_perp", "AI") => "OKX.AI",
        ("lighter", "PRL") => "LIGHTER.PRL",
        ("kraken_perp" | "kucoin_perp", "XBT") => "BTC",
        ("kraken_perp", "XDG") => "DOGE",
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
        "OPENAI" | "HTX.OPENAI" | "OKX.OPENAI" | "OURA" | "SPACEX" | "ANTHROPIC" | "STRIPE"
        | "DATABRICKS" | "ANDURIL" | "XAI" | "MINIMAX" | "CXMT" => AssetClass::PreIpo,
        "CAT" | "BB" | "SNDK" | "BMNR" | "NVDA" | "AAPL" | "MSFT" | "TSLA" | "AMZN" | "GOOG"
        | "GOOGL" | "META" | "AMD" | "COIN" | "MSTR" | "PLTR" | "HOOD" | "INTC" | "AVGO"
        | "BRK.B" | "STX.SEAGATE" => AssetClass::Equity,
        "SPY" | "QQQ" | "IWM" | "DIA" | "VOO" | "VTI" | "GLD" | "SLV" | "TLT" | "USO" => {
            AssetClass::Etf
        }
        "XAU" | "XAG" | "GOLD" | "SILVER" | "WTI" | "BRENT" | "BRENTOIL" | "OIL" | "NATGAS"
        | "COPPER" => AssetClass::Commodity,
        "CAT.CRYPTO" | "BB.CRYPTO" | "SPX.CRYPTO" | "CVX.CRYPTO" | "PURR.CRYPTO" | "ON.CRYPTO"
        | "BNC.BIFROST" | "EDGE.DEFINITIVE" | "FLY.FLYTRADE" | "MA.MINDAI" | "VT.VTRADING"
        | "QNT" | "BTC" | "ETH" | "SOL" | "HYPE" | "AAVE" | "XRP" | "BNB" | "DOGE" | "SUI"
        | "ADA" | "AVAX" | "LINK" | "LTC" | "ARB" | "OP" | "ONDO" | "USDC" | "USDT" => {
            AssetClass::Crypto
        }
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
        AssetClass::Equity
            | AssetClass::PreIpo
            | AssetClass::Etf
            | AssetClass::Commodity
            | AssetClass::Fx
    )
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

#[cfg(test)]
mod live_identity_tests {
    #[test]
    fn bingx_tokens_and_hip3_seagate_use_distinct_keys() {
        for (raw, venue, expected) in [
            ("ACN-USDT", "bingx_spot", "ACN.AITECH"),
            ("RIO-USDT", "bingx_spot", "RIO.REALIO"),
            ("XP-USDT", "bingx_spot", "XP.XPHERE"),
            ("BNC-USDT", "bingx_spot", "BNC.BIFROST"),
            ("ADI-USDT", "bingx_spot", "ADI.NETWORK"),
            ("STX-USDT", "bingx_spot", "STX"),
            ("PERP_STX_USDT", "woo_perp", "STX"),
            ("xyz:STX", "hl_hip3_xyz", "STX.SEAGATE"),
            ("ACN_USDT", "gate_perp", "ACN"),
            ("RIO_USDT", "gate_perp", "RIO"),
            ("XPUSDT", "bybit_perp", "XP"),
            ("BNCUSDT", "bybit_perp", "BNC"),
            ("ADI-USDT-SWAP", "okx_perp", "ADI"),
        ] {
            assert_eq!(
                super::canonical_asset(raw, venue).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            super::classify_asset("STX.SEAGATE"),
            super::AssetClass::Equity
        );
    }

    #[test]
    fn cryptocom_tokens_do_not_match_unrelated_markets() {
        for (raw, venue, expected) in [
            ("WEN_USD", "cryptocom_spot", "WEN.CRYPTO"),
            ("ADI_USD", "cryptocom_spot", "ADI.NETWORK"),
            ("EDGE_USD", "cryptocom_spot", "EDGE.DEFINITIVE"),
            ("EDGEUSD-PERP", "cryptocom_perp", "EDGE.DEFINITIVE"),
            ("WEN-USDT-SWAP", "okx_perp", "WEN"),
            ("ADI-USDT", "htx_perp", "ADI"),
            ("EDGEUSDT", "binance_perp", "EDGE"),
        ] {
            assert_eq!(
                super::canonical_asset(raw, venue).as_deref(),
                Some(expected)
            );
        }
    }

    use super::*;

    #[test]
    fn audited_symbols_keep_distinct_identities_and_units() {
        for (raw, venue, expected) in [
            ("BBUSDT", "bybit_perp", "BB.CRYPTO"),
            ("BBUSDT", "bitget_perp", "BB.CRYPTO"),
            ("BB_USDT", "gate_perp", "BB.CRYPTO"),
            ("BB-USDT-SWAP", "okx_perp", "BB"),
            ("SPX-USDT-SWAP", "okx_perp", "SPX.CRYPTO"),
            ("SPX", "hl_perp", "SPX.CRYPTO"),
            ("SPX/USD", "ostium", "SPX"),
            ("CVX_USDT", "gate_perp", "CVX.CRYPTO"),
            ("xyz:CVX", "hl_hip3_xyz", "CVX"),
            ("PURR", "hl_perp", "PURR.CRYPTO"),
            ("PURR-USD.P", "ondo_perp", "PURR"),
            ("ON_USDT", "gate_perp", "ON.CRYPTO"),
            ("ONUSDT", "bybit_perp", "ON"),
            ("KR200_USDT", "gate_perp", "GATE.KR200"),
            ("KR200USDT", "bitget_perp", "KR200"),
            ("BPUSDT", "bitget_perp", "BITGET.BP"),
            ("ANTAUSDT", "bybit_perp", "BYBIT.ANTA"),
            ("OPENAI-USDT-SWAP", "okx_perp", "OKX.OPENAI"),
            ("QNT-USDT-SWAP", "okx_perp", "OKX.QNT"),
            ("AI-USDT-SWAP", "okx_perp", "OKX.AI"),
            ("PF_SPXUSD", "kraken_perp", "SPX.CRYPTO"),
            ("PF_CVXUSD", "kraken_perp", "CVX.CRYPTO"),
            ("ONUSDT", "binance_perp", "ON.CRYPTO"),
            ("ONUSDTM", "kucoin_perp", "ON.CRYPTO"),
            ("AIUSDT", "binance_spot", "BINANCE.AI"),
            ("AI-USDT", "okx_spot", "OKX.AI.SPOT"),
            ("HK50_USDT", "gate_perp", "GATE.HK50"),
            ("LITUSD", "kraken_spot", "LIT.LITENTRY"),
            ("LUNAUSD", "kraken_spot", "LUNC"),
            ("EWTUSD", "kraken_spot", "EWT.ENERGYWEB"),
            ("EDGEUSD", "kraken_spot", "EDGE.DEFINITIVE"),
            ("ONEUSD", "kraken_spot", "ONE.ONECHAIN"),
            ("PEPUSD", "kraken_spot", "PEP.PEPECOIN"),
            ("TCSUSD", "kraken_spot", "TCS.BLOCKCHAIN"),
            ("ADIUSD", "kraken_spot", "ADI.NETWORK"),
            ("PEPUSDT", "bybit_perp", "PEP"),
            ("LIT_USDC_PERP", "backpack_perp", "LIT"),
            ("LUNA_USDT", "gate_perp", "LUNA"),
            ("XXBTZUSD", "kraken_spot", "BTC"),
            ("XBT/USD", "kraken_spot", "BTC"),
            ("XDG/USD", "kraken_spot", "DOGE"),
            ("XDGUSD", "kraken_spot", "DOGE"),
            ("CVXUSD", "kraken_spot", "CVX.CRYPTO"),
            ("CATUSDT", "bybit_spot", "CAT.CRYPTO"),
            ("CAT_USDT", "gate_spot", "CAT.CRYPTO"),
            ("ACN-USDT", "kucoin_spot", "ACN.AITECH"),
            ("ADI-USDT", "kucoin_spot", "ADI.NETWORK"),
            ("ETN-USDT", "kucoin_spot", "ETN.ELECTRONEUM"),
            ("EWT-USDT", "kucoin_spot", "EWT.ENERGYWEB"),
            ("RIO-USDT", "kucoin_spot", "RIO.REALIO"),
            ("NXT-USDT", "kucoin_spot", "NXT.NEXST"),
            ("rAINUSDT", "bitget_spot", "AIN.REALITY"),
            ("rONUSDT", "bitget_spot", "ON.REALITY"),
            ("rTUSDT", "bitget_spot", "T.REALITY"),
            ("ACNUSDT", "mexc_spot", "ACN.AITECH"),
            ("acnusdt", "htx_spot", "ACN.AITECH"),
            ("etnusdt", "htx_spot", "ETN.ELECTRONEUM"),
            ("OPENAI-USDT", "htx_perp", "HTX.OPENAI"),
            ("OPENAI_USDT", "gate_spot", "OPENAI"),
            ("ADIUSDT", "mexc_spot", "ADI.NETWORK"),
            ("EWTUSDT", "mexc_spot", "EWT.ENERGYWEB"),
            ("ETNUSDT", "mexc_spot", "ETN.ELECTRONEUM"),
            ("RIOUSDT", "mexc_spot", "RIO.REALIO"),
            ("NXTUSDT", "mexc_spot", "NXT.NEXST"),
            ("COPUSDT", "mexc_spot", "COP.MEXC"),
            ("XPUSDT", "mexc_spot", "XP.XPHERE"),
            ("WENUSDT", "mexc_spot", "WEN.CRYPTO"),
            ("PEPUSDT", "mexc_spot", "PEP.PEPECOIN"),
            ("PURRUSDT", "mexc_spot", "PURR.CRYPTO"),
            ("tWBTUSD", "bitfinex_spot", "WBTC"),
            ("tWHBT:USD", "bitfinex_spot", "WBT"),
            ("ACNUSDT", "bitget_spot", "ACN.AITECH"),
            ("ACNUSDT", "bybit_perp", "ACN"),
            ("ETNUSDT", "bybit_perp", "ETN"),
            ("EWT_USDT", "mexc_perp", "EWT"),
            ("RIOUSDT", "bitget_perp", "RIO"),
            ("NXT_USDT", "gate_perp", "NXT"),
            ("ADI-USDT-SWAP", "okx_perp", "ADI"),
            ("BNC_USDT", "gate_spot", "BNC.BIFROST"),
            ("BNCUSDT", "bybit_perp", "BNC"),
            ("EDGE_USDT", "gate_spot", "EDGE.DEFINITIVE"),
            ("EDGEUSDT", "binance_perp", "EDGE"),
            ("FLY_USDT", "gate_spot", "FLY.FLYTRADE"),
            ("FLY-USDT-SWAP", "okx_perp", "FLY"),
            ("MA_USDT", "gate_spot", "MA.MINDAI"),
            ("MAUSDT", "bybit_perp", "MA"),
            ("VT_USDT", "gate_spot", "VT.VTRADING"),
            ("VT_USDT", "mexc_perp", "VT"),
            ("SPX_USDT", "gate_spot", "SPX.CRYPTO"),
            ("BBUSDT", "bybit_spot", "BB.CRYPTO"),
            ("CVX_USDT", "gate_spot", "CVX.CRYPTO"),
            ("AIUSDT", "bybit_spot", "BYBIT.AI.SPOT"),
            ("ON_USDT", "gate_spot", "GATE.ON.SPOT"),
            ("CAT-USDT", "okx_spot", "CAT.CRYPTO"),
            ("CAT_USDT", "mexc_perp", "CAT.CRYPTO"),
            ("CATUSDT", "weex_perp", "CAT.CRYPTO"),
            ("CAT_PERP", "whitebit_perp", "CAT"),
            ("CAT/USD", "ostium", "CAT"),
            ("JPY_USDT", "mexc_perp", "JPYUSD"),
            ("xyz:JPY", "hl_hip3_xyz", "USDJPY"),
            ("1000PEPE_USDT", "gate_perp", "1000PEPE"),
            ("PEPE_USDT", "gate_perp", "PEPE"),
        ] {
            assert_eq!(canonical_asset(raw, venue).as_deref(), Some(expected));
        }
    }
}
