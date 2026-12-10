//! Historical venue symbols and request preparation.

use super::{safe_token, venue_fee, CarryArchive, CarryRequest};
use crate::{timeutil::DAY_MS, Config};
use anyhow::{ensure, Result};

impl CarryRequest {
    pub(crate) fn prepare(&self, cfg: &Config, end_ms: i64) -> Result<CarryArchive> {
        ensure!((1..=90).contains(&self.days), "days must be in 1..=90");
        ensure!(safe_token(&self.hip3_dex, b"_"), "invalid HIP-3 dex");
        let asset = self.asset.trim().to_ascii_uppercase();
        let symbol = |venue: &str, override_symbol: &Option<String>| {
            override_symbol.clone().unwrap_or_else(|| match venue {
                "bitfinex_spot" => {
                    let code = match asset.as_str() {
                        "IOTA" => "IOT",
                        "DASH" => "DSH",
                        "ALGO" => "ALG",
                        "WBTC" => "WBT",
                        "WBT" => "WHBT",
                        a => a,
                    };
                    let separator = if code.len() > 3 { ":" } else { "" };
                    format!("t{code}{separator}USD")
                }
                "coinbase_spot" => format!("{asset}-USD"),
                "kraken_spot" => format!(
                    "{}USD",
                    match asset.as_str() {
                        "BTC" => "XBT",
                        "DOGE" => "XDG",
                        _ => asset.as_str(),
                    }
                ),
                "ondo_spot" => format!("{asset}-USDC"),
                "binance_spot" | "bybit_spot" | "bitget_spot" | "mexc_spot" => {
                    format!("{asset}USDT")
                }
                "gate_spot" => format!("{asset}_USDT"),
                "poloniex_spot" | "xt_spot" => {
                    let base = asset.strip_suffix(".CRYPTO").unwrap_or(&asset);
                    if venue == "xt_spot" {
                        format!("{}_usdt", base.to_ascii_lowercase())
                    } else {
                        format!("{base}_USDT")
                    }
                }
                "okx_spot" | "kucoin_spot" => format!("{asset}-USDT"),
                "ondo_perp" => format!("{asset}-USD.P"),
                "hl_hip3" => {
                    let base = if self.hip3_dex == "xyz" && asset == "STX.SEAGATE" {
                        "STX"
                    } else {
                        &asset
                    };
                    format!("{}:{base}", self.hip3_dex)
                }
                "aster" | "bitget_perp" | "bybit_perp" | "binance_perp" => format!("{asset}USDT"),
                "kucoin_perp" => format!("{}USDTM", if asset == "BTC" { "XBT" } else { &asset }),
                "cryptocom_spot" | "cryptocom_perp" => {
                    let base = match asset.as_str() {
                        "EDGE.DEFINITIVE" => "EDGE",
                        "WEN.CRYPTO" if venue == "cryptocom_spot" => "WEN",
                        "ADI.NETWORK" if venue == "cryptocom_spot" => "ADI",
                        a => a,
                    };
                    if venue == "cryptocom_spot" {
                        format!("{base}_USD")
                    } else {
                        format!("{base}USD-PERP")
                    }
                }
                "htx_spot" => format!("{}usdt", asset.to_ascii_lowercase()),
                "htx_perp" => format!("{asset}-USDT"),
                "mexc_perp" => format!("{asset}_USDT"),
                "woo_perp" => format!("PERP_{asset}_USDT"),
                "bingx_spot" => {
                    let base = match asset.as_str() {
                        "ACN.AITECH" => "ACN",
                        "RIO.REALIO" => "RIO",
                        "XP.XPHERE" => "XP",
                        "BNC.BIFROST" => "BNC",
                        "ADI.NETWORK" => "ADI",
                        a => a,
                    };
                    format!("{base}-USDT")
                }
                "bingx_perp" => format!("{asset}-USDT"),
                "extended_perp" | "dydx_perp" => format!("{asset}-USD"),
                "backpack_perp" => format!("{asset}_USDC_PERP"),
                "kraken_perp" => format!(
                    "PF_{}USD",
                    match asset.as_str() {
                        "BTC" => "XBT",
                        "DOGE" => "XDG",
                        _ => &asset,
                    }
                ),
                "okx_perp" => format!("{asset}-USDT-SWAP"),
                "deribit_perp" => format!("{asset}_USDC-PERPETUAL"),
                "gate_perp" => format!("{asset}_USDT"),
                _ => asset.clone(),
            })
        };
        let archive = CarryArchive {
            long_symbol: symbol(&self.long_venue, &self.long_symbol),
            short_symbol: symbol(&self.short_venue, &self.short_symbol),
            canonical_asset: asset,
            long_venue: self.long_venue.clone(),
            short_venue: self.short_venue.clone(),
            start_ms: end_ms - i64::from(self.days) * DAY_MS,
            end_ms,
            days: self.days,
            long_taker_bps: venue_fee(&self.long_venue)?,
            short_taker_bps: venue_fee(&self.short_venue)?,
            long_funding: Vec::new(),
            short_funding: Vec::new(),
        };
        archive.validate()?;
        archive.validate_blacklist(cfg)?;
        Ok(archive)
    }
}
