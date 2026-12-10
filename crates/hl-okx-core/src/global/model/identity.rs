//! Symbol normalization, blacklist enforcement and asset identity.
use super::AssetClass;
use crate::{
    universe::{is_banned, is_banned_from_cfg},
    Config,
};

pub(in crate::global) fn bitfinex_spot_base(symbol: &str) -> Option<&str> {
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
