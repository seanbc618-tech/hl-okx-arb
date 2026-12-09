//! Historical settled funding accounting on constant USD notional.

use super::model::is_spot_venue;
use crate::{
    download::report_directory,
    http::PublicClient,
    timeutil::DAY_MS,
    universe::{is_banned, is_banned_from_cfg},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FundingPoint {
    pub ts_ms: i64,
    pub rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarryArchive {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub days: u32,
    pub long_taker_bps: f64,
    pub short_taker_bps: f64,
    pub long_funding: Vec<FundingPoint>,
    pub short_funding: Vec<FundingPoint>,
}

#[derive(Debug, Clone, Copy)]
pub struct CarryEvalConfig {
    pub notional_usd: f64,
    pub extra_slip_bps: f64,
}

impl Default for CarryEvalConfig {
    fn default() -> Self {
        Self {
            notional_usd: 10_000.0,
            extra_slip_bps: 0.0,
        }
    }
}

impl CarryEvalConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.notional_usd.is_finite() && self.notional_usd > 0.0,
            "notional-usd must be finite and positive"
        );
        ensure!(
            self.extra_slip_bps.is_finite() && self.extra_slip_bps >= 0.0,
            "extra-slip-bps must be finite and nonnegative"
        );
        Ok(())
    }
}

#[derive(Debug, Default, Serialize)]
pub struct DailyCarryRow {
    pub utc_date: String,
    pub long_settlements: usize,
    pub short_settlements: usize,
    pub gross_funding_bps: f64,
    pub cumulative_net_carry_bps: f64,
}

#[derive(Debug, Serialize)]
pub struct CarryReport {
    pub report_dir: Option<PathBuf>,
    pub orders_submitted: bool,
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub actual_span_days: f64,
    pub notional_usd: f64,
    pub extra_slip_bps: f64,
    pub round_trip_cost_bps: f64,
    pub round_trip_cost_usd: f64,
    pub long_funding_usd: f64,
    pub short_funding_usd: f64,
    pub gross_funding_usd: f64,
    pub net_carry_usd: f64,
    pub gross_return_pct: f64,
    pub net_return_pct: f64,
    pub gross_apr_pct: f64,
    pub net_apr_pct: f64,
    pub max_carry_drawdown_bps: f64,
    pub first_breakeven_hours: Option<f64>,
    pub positive_days: usize,
    pub total_days: usize,
    pub daily_breakdown: Vec<DailyCarryRow>,
    pub return_scope: &'static str,
}

pub const SUPPORTED_CARRY_VENUES: &[&str] = &[
    "coinbase_spot",
    "mexc_spot",
    "bingx_spot",
    "woo_perp",
    "poloniex_spot",
    "xt_spot",
    "cryptocom_spot",
    "cryptocom_perp",
    "htx_spot",
    "htx_perp",
    "bitfinex_spot",
    "kraken_spot",
    "ondo_spot",
    "binance_spot",
    "okx_spot",
    "bybit_spot",
    "gate_spot",
    "bitget_spot",
    "kucoin_spot",
    "ondo_perp",
    "hl_hip3",
    "hl_perp",
    "aster",
    "binance_perp",
    "kucoin_perp",
    "mexc_perp",
    "bingx_perp",
    "extended_perp",
    "kraken_perp",
    "dydx_perp",
    "backpack_perp",
    "bitget_perp",
    "gate_perp",
    "lighter",
    "bybit_perp",
    "okx_perp",
    "deribit_perp",
];

pub(crate) fn venue_fee(venue: &str) -> Result<f64> {
    super::venues::VENUES
        .into_iter()
        .find(|id| id.as_str() == venue && SUPPORTED_CARRY_VENUES.contains(&venue))
        .map(super::GlobalVenueId::default_taker_fee_bps)
        .with_context(|| format!("unsupported carry venue {venue:?}"))
}

fn safe_token(value: &str, extra: &[u8]) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
}

fn date(ts: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ts).context("timestamp outside supported UTC range")
}

impl CarryArchive {
    pub(crate) fn round_trip_cost_bps(&self, extra_slip_bps: f64) -> f64 {
        2.0 * (self.long_taker_bps + self.short_taker_bps) + extra_slip_bps
    }

    pub(crate) fn validate(&self) -> Result<()> {
        venue_fee(&self.long_venue)?;
        venue_fee(&self.short_venue)?;
        ensure!(
            self.long_venue != self.short_venue,
            "long and short venues must differ"
        );
        ensure!(
            !is_spot_venue(&self.short_venue),
            "{} cannot be shorted",
            self.short_venue
        );
        ensure!(
            !is_spot_venue(&self.long_venue) || self.long_funding.is_empty(),
            "spot leg cannot have funding settlements"
        );
        ensure!((1..=90).contains(&self.days), "days must be in 1..=90");
        ensure!(safe_token(&self.canonical_asset, b"_"), "invalid asset");
        for symbol in [&self.long_symbol, &self.short_symbol] {
            ensure!(safe_token(symbol, b"_:-."), "invalid carry symbol");
        }
        for symbol in [&self.canonical_asset, &self.long_symbol, &self.short_symbol] {
            ensure!(
                !is_banned(symbol, None, None),
                "blacklisted carry symbol {symbol}"
            );
        }
        for (venue, symbol) in [
            (&self.long_venue, &self.long_symbol),
            (&self.short_venue, &self.short_symbol),
        ] {
            if is_spot_venue(venue) {
                ensure!(
                    super::canonical_asset(symbol, venue).is_some(),
                    "invalid or blacklisted spot symbol {symbol}"
                );
            }
        }
        let span = i128::from(self.end_ms) - i128::from(self.start_ms);
        ensure!(
            span > 0 && span <= i128::from(90 * DAY_MS),
            "archive window must be positive and at most 90 days"
        );
        date(self.start_ms)?;
        date(self.end_ms)?;
        for fee in [self.long_taker_bps, self.short_taker_bps] {
            ensure!(fee.is_finite() && fee >= 0.0, "invalid taker fee");
        }
        Ok(())
    }

    pub(crate) fn validate_blacklist(&self, cfg: &Config) -> Result<()> {
        for symbol in [&self.canonical_asset, &self.long_symbol, &self.short_symbol] {
            ensure!(
                !is_banned_from_cfg(symbol, cfg),
                "blacklisted carry symbol {symbol}"
            );
        }
        Ok(())
    }
}

pub(crate) fn points(input: &[FundingPoint], start: i64, end: i64) -> Result<BTreeMap<i64, f64>> {
    let mut result = BTreeMap::new();
    for p in input {
        ensure!(p.rate.is_finite(), "non-finite funding rate at {}", p.ts_ms);
        if (start..end).contains(&p.ts_ms) {
            if let Some(previous) = result.insert(p.ts_ms, p.rate) {
                ensure!(
                    previous == p.rate,
                    "conflicting funding rates at {}",
                    p.ts_ms
                );
            }
        }
    }
    Ok(result)
}

/// Complete 24-hour buckets anchored at the archive start, with half-open boundaries.
pub(super) fn daily_net_funding(a: &CarryArchive) -> Result<Vec<f64>> {
    let span = i128::from(a.end_ms) - i128::from(a.start_ms);
    ensure!(
        (1..=i128::from(90 * DAY_MS)).contains(&span),
        "invalid daily funding window"
    );
    let days = (span / i128::from(DAY_MS)) as usize;
    let mut buckets = vec![0.; days];
    if days == 0 {
        return Ok(buckets);
    }
    let end = a.start_ms + days as i64 * DAY_MS;
    for (events, sign) in [(&a.long_funding, -1.), (&a.short_funding, 1.)] {
        for (ts, rate) in points(events, a.start_ms, end)? {
            buckets[((ts - a.start_ms) / DAY_MS) as usize] += sign * rate;
        }
    }
    ensure!(
        buckets.iter().all(|v| v.is_finite()),
        "daily funding overflow"
    );
    Ok(buckets)
}

/// Evaluate settled funding only, with fees and slippage charged upfront.
pub fn evaluate_carry(input: &CarryArchive, cfg: &CarryEvalConfig) -> Result<CarryReport> {
    input.validate()?;
    cfg.validate()?;
    let start = input.start_ms;
    let end = input.end_ms;
    let long = points(&input.long_funding, start, end)?;
    let short = points(&input.short_funding, start, end)?;
    let times: BTreeSet<_> = long.keys().chain(short.keys()).copied().collect();
    let notional = cfg.notional_usd;
    let cost_bps = input.round_trip_cost_bps(cfg.extra_slip_bps);
    let cost = notional * cost_bps / 10_000.0;
    let to_bps = |usd: f64| usd / notional * 10_000.0;
    let mut long_usd = 0.0;
    let mut short_usd = 0.0;
    let mut peak = -cost;
    let mut drawdown = 0.0_f64;
    let mut breakeven = (cost == 0.0).then_some(0.0);
    let mut events = times.into_iter().peekable();
    let mut daily = Vec::new();
    let mut positive_days = 0;
    for day in start.div_euclid(DAY_MS)..=(end - 1).div_euclid(DAY_MS) {
        let mut row = DailyCarryRow {
            utc_date: date(day * DAY_MS)?.format("%Y-%m-%d").to_string(),
            ..DailyCarryRow::default()
        };
        let mut daily_usd = 0.0;
        while let Some(ts) = events.next_if(|ts| ts.div_euclid(DAY_MS) == day) {
            let lp = long.get(&ts);
            let sp = short.get(&ts);
            row.long_settlements += usize::from(lp.is_some());
            row.short_settlements += usize::from(sp.is_some());
            let l = -lp.copied().unwrap_or_default() * notional;
            let s = sp.copied().unwrap_or_default() * notional;
            long_usd += l;
            short_usd += s;
            daily_usd += l + s;
            let net = long_usd + short_usd - cost;
            ensure!(
                net.is_finite() && daily_usd.is_finite(),
                "carry accounting overflow"
            );
            peak = peak.max(net);
            drawdown = drawdown.max(to_bps(peak - net));
            if net >= 0.0 && breakeven.is_none() {
                breakeven = Some((ts - start) as f64 / 3_600_000.0);
            }
        }
        positive_days += usize::from(daily_usd > 0.0);
        row.gross_funding_bps = to_bps(daily_usd);
        row.cumulative_net_carry_bps = to_bps(long_usd + short_usd - cost);
        ensure!(
            row.gross_funding_bps.is_finite() && row.cumulative_net_carry_bps.is_finite(),
            "daily carry overflow"
        );
        daily.push(row);
    }
    let span_days = (end - start) as f64 / DAY_MS as f64;
    let gross = long_usd + short_usd;
    let net = gross - cost;
    let gross_return = gross / notional * 100.0;
    let net_return = net / notional * 100.0;
    let gross_apr = gross_return * (365.0 / span_days);
    let net_apr = net_return * (365.0 / span_days);
    ensure!(
        [gross_apr, net_apr, drawdown]
            .into_iter()
            .all(f64::is_finite),
        "carry report overflow"
    );
    Ok(CarryReport {
        report_dir: None,
        orders_submitted: false,
        canonical_asset: input.canonical_asset.clone(),
        long_venue: input.long_venue.clone(),
        short_venue: input.short_venue.clone(),
        long_symbol: input.long_symbol.clone(),
        short_symbol: input.short_symbol.clone(),
        start_ms: start,
        end_ms: end,
        actual_span_days: span_days,
        notional_usd: notional,
        extra_slip_bps: cfg.extra_slip_bps,
        round_trip_cost_bps: cost_bps,
        round_trip_cost_usd: cost,
        long_funding_usd: long_usd,
        short_funding_usd: short_usd,
        gross_funding_usd: gross,
        net_carry_usd: net,
        gross_return_pct: gross_return,
        net_return_pct: net_return,
        gross_apr_pct: gross_apr,
        net_apr_pct: net_apr,
        max_carry_drawdown_bps: drawdown,
        first_breakeven_hours: breakeven,
        positive_days,
        total_days: daily.len(),
        daily_breakdown: daily,
        return_scope:
            "Settled funding carry only, excluding price-basis MTM. APR is simple annualization.",
    })
}

pub struct CarryRequest {
    pub asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub hip3_dex: String,
    pub long_symbol: Option<String>,
    pub short_symbol: Option<String>,
    pub days: u32,
}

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

pub(super) fn backpack_time(value: &Value) -> Result<i64> {
    let time = value.as_str().context("missing Backpack UTC timestamp")?;
    Ok(
        chrono::NaiveDateTime::parse_from_str(&time.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")?
            .and_utc()
            .timestamp_millis(),
    )
}

fn parse_page(venue: &str, doc: &Value) -> Result<Vec<FundingPoint>> {
    let rows = match venue {
        "ondo_perp" => {
            ensure!(doc["success"] == true, "Ondo funding request failed");
            doc["result"].get("fundingRates").unwrap_or(&doc["result"])
        }
        "bitget_perp" => {
            ensure!(doc["code"] == "00000", "Bitget funding request failed");
            &doc["data"]
        }
        "lighter" => {
            ensure!(doc["code"] == 200, "Lighter funding request failed");
            &doc["fundings"]
        }
        "bybit_perp" => {
            ensure!(
                doc["retCode"] == 0,
                "Bybit funding request failed: {}",
                doc["retMsg"]
            );
            &doc["result"]["list"]
        }
        "okx_perp" => {
            ensure!(
                doc["code"] == "0",
                "OKX funding request failed: {}",
                doc["msg"]
            );
            &doc["data"]
        }
        "kucoin_perp" => {
            ensure!(doc["code"] == "200000", "KuCoin funding request failed");
            &doc["data"]
        }
        "woo_perp" => {
            ensure!(
                doc["success"] == true,
                "WOO X funding history request failed"
            );
            &doc["rows"]
        }
        "cryptocom_perp" => {
            ensure!(
                doc["code"] == 0,
                "Crypto.com historical funding request failed"
            );
            &doc["result"]["data"]
        }
        "htx_perp" => {
            ensure!(
                doc["status"] == "ok",
                "HTX historical funding request failed"
            );
            &doc["data"]["data"]
        }
        "mexc_perp" => {
            ensure!(
                doc["success"] == true && doc["code"] == 0,
                "MEXC funding request failed"
            );
            &doc["data"]["resultList"]
        }
        "bingx_perp" => {
            ensure!(
                doc["code"] == 0,
                "BingX funding request failed: {}",
                doc["msg"]
            );
            &doc["data"]
        }
        "extended_perp" => {
            ensure!(doc["status"] == "OK", "Extended funding request failed");
            &doc["data"]
        }
        "kraken_perp" => {
            ensure!(doc["result"] == "success", "Kraken funding request failed");
            &doc["rates"]
        }
        "dydx_perp" => &doc["historicalFunding"],
        "deribit_perp" => &doc["result"],
        _ => doc,
    };
    rows.as_array()
        .context("expected funding records array")?
        .iter()
        .map(|row| {
            let ts_ms = match venue {
                "ondo_perp" => DateTime::parse_from_rfc3339(
                    row["time"].as_str().context("missing Ondo funding time")?,
                )?
                .timestamp_millis(),
                "gate_perp" => integer(&row["t"])?
                    .checked_mul(1000)
                    .context("Gate timestamp overflow")?,
                "aster" | "bitget_perp" | "okx_perp" | "binance_perp" | "bingx_perp" => {
                    integer(&row["fundingTime"])?
                }
                "extended_perp" => integer(&row["T"])?,
                "dydx_perp" => DateTime::parse_from_rfc3339(
                    row["effectiveAt"]
                        .as_str()
                        .context("missing dYdX settlement time")?,
                )?
                .timestamp_millis(),
                "backpack_perp" => backpack_time(&row["intervalEndTimestamp"])?,

                "kraken_perp" => DateTime::parse_from_rfc3339(
                    row["timestamp"]
                        .as_str()
                        .context("missing Kraken funding time")?,
                )?
                .timestamp_millis(),
                "kucoin_perp" => integer(&row["timepoint"])?,

                "woo_perp" => integer(&row["funding_rate_timestamp"])?,
                "cryptocom_perp" => integer(&row["t"])?,
                "htx_perp" => integer(&row["funding_time"])?,
                "mexc_perp" => integer(&row["settleTime"])?,
                "bybit_perp" => integer(&row["fundingRateTimestamp"])?,
                "deribit_perp" => integer(&row["timestamp"])?,
                "lighter" => integer(&row["timestamp"])?
                    .checked_mul(1000)
                    .context("Lighter timestamp overflow")?,
                _ => integer(&row["time"])?,
            };
            let rate_value = match venue {
                "woo_perp" => &row["funding_rate"],
                "cryptocom_perp" => &row["v"],
                "htx_perp" => {
                    if row["realized_rate"].is_null() {
                        &row["funding_rate"]
                    } else {
                        &row["realized_rate"]
                    }
                }
                "gate_perp" => &row["r"],
                "extended_perp" => &row["f"],
                "dydx_perp" => &row["rate"],
                "kraken_perp" => &row["relativeFundingRate"],
                "lighter" => &row["rate"],
                "deribit_perp" => &row["interest_1h"],
                "okx_perp"
                    if !row["realizedRate"].is_null()
                        && row["realizedRate"].as_str() != Some("") =>
                {
                    &row["realizedRate"]
                }
                _ => &row["fundingRate"],
            };
            let mut rate = number(rate_value).context("missing or non-finite funding rate")?;
            if venue == "lighter" && rate != 0.0 {
                rate = match row["direction"].as_str() {
                    Some("long") => rate.abs() / 100.0,
                    Some("short") => -rate.abs() / 100.0,
                    _ => anyhow::bail!("unknown Lighter funding direction at {ts_ms}"),
                };
            }
            Ok(FundingPoint { ts_ms, rate })
        })
        .collect()
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

fn integer(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .context("invalid funding timestamp")
}

fn fetch_legacy_leg(
    client: &PublicClient,
    venue: &str,
    symbol: &str,
    start: i64,
    end: i64,
) -> Result<Vec<FundingPoint>> {
    fetch_legacy_pages(venue, symbol, start, end, |url, body| {
        let timeout = Duration::from_secs(15);
        match body {
            Some(body) => client.post_json(url, &body, timeout),
            None => client.get_json(url, timeout),
        }
    })
}

fn fetch_legacy_pages(
    venue: &str,
    symbol: &str,
    start: i64,
    end: i64,
    mut request: impl FnMut(&str, Option<Value>) -> Result<Value>,
) -> Result<Vec<FundingPoint>> {
    if is_spot_venue(venue) {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    let mut cursor = start;
    let mut next_cursor = String::new();
    let mut seen_cursors = BTreeSet::new();
    let mut previous_oldest = None;
    for page in 1..=500 {
        let gate_end = (cursor + 7 * DAY_MS).min(end);
        let doc = match venue {
            "hl_perp" | "hl_hip3" => request("https://api.hyperliquid.xyz/info", Some(json!({
                "type": "fundingHistory", "coin": symbol, "startTime": cursor, "endTime": end - 1,
            })))?,
            "binance_perp" => request(&format!("https://fapi.binance.com/fapi/v1/fundingRate?symbol={symbol}&startTime={cursor}&endTime={}&limit=1000", end - 1), None)?,
            "aster" => request(&format!("https://fapi.asterdex.com/fapi/v1/fundingRate?symbol={symbol}&startTime={cursor}&endTime={}&limit=1000", end - 1), None)?,
            "bitget_perp" => request(&format!("https://api.bitget.com/api/v2/mix/market/history-fund-rate?symbol={symbol}&productType=USDT-FUTURES&pageSize=100&pageNo={page}"), None)?,
            "gate_perp" => request(&format!("https://api.gateio.ws/api/v4/futures/usdt/funding_rate?contract={symbol}&from={}&to={}&limit=1000", cursor.div_euclid(1000), (gate_end - 1).div_euclid(1000)), None)?,
            "ondo_perp" => {
                let mut url = reqwest::Url::parse("https://api.ondoperps.xyz/v1/perps/funding_rate_history")?;
                let mut query = url.query_pairs_mut();
                query.append_pair("market", symbol).append_pair("limit", "1000");
                if !next_cursor.is_empty() {
                    query.append_pair("cursor", &next_cursor);
                }
                drop(query);
                request(url.as_str(), None)?
            }
            _ => anyhow::bail!("unsupported funding venue {venue}"),
        };
        let items =
            parse_page(venue, &doc).with_context(|| format!("{venue} funding page {page}"))?;
        let oldest = items.iter().map(|p| p.ts_ms).min();
        let latest = items.iter().map(|p| p.ts_ms).max();
        let count = items.len();
        result.extend(
            items
                .into_iter()
                .filter(|p| (start..end).contains(&p.ts_ms)),
        );
        match venue {
            "gate_perp" => {
                ensure!(count < 1000, "Gate funding page reached its limit");
                cursor = gate_end;
                if cursor >= end {
                    return Ok(result);
                }
            }
            "ondo_perp" | "bitget_perp" => {
                let Some(oldest) = oldest.filter(|ts| *ts >= start) else {
                    return Ok(result);
                };
                if venue == "ondo_perp" {
                    let page_info = doc
                        .get("pageInfo")
                        .or_else(|| doc["result"].get("pageInfo"));
                    let next = page_info.and_then(|info| info.get("nextCursor"));
                    match next {
                        None | Some(Value::Null) => return Ok(result),
                        Some(Value::String(s)) if s.is_empty() => return Ok(result),
                        Some(Value::String(s)) => {
                            ensure!(
                                seen_cursors.insert(s.clone()),
                                "Ondo funding cursor repeated"
                            );
                            next_cursor.clone_from(s);
                        }
                        _ => anyhow::bail!("invalid Ondo funding cursor"),
                    }
                } else {
                    ensure!(
                        previous_oldest.is_none_or(|prev| oldest < prev),
                        "Bitget funding pagination did not advance"
                    );
                    previous_oldest = Some(oldest);
                }
            }
            _ => {
                let Some(latest) = latest else {
                    return Ok(result);
                };
                ensure!(
                    (cursor..end).contains(&latest),
                    "{venue} funding pagination returned an out-of-window cursor"
                );
                cursor = latest + 1;
                if cursor >= end {
                    return Ok(result);
                }
            }
        }
    }
    anyhow::bail!("{venue} funding pagination exceeded 500 pages")
}

const LIGHTER_ROOT: &str = "https://mainnet.zklighter.elliot.ai/api/v1";

fn lighter_markets(doc: &Value) -> Result<BTreeMap<String, u64>> {
    ensure!(doc["code"] == 200, "Lighter market discovery failed");
    Ok(doc["order_book_details"]
        .as_array()
        .context("missing Lighter market list")?
        .iter()
        .filter(|row| row["market_type"] == "perp" && row["status"] == "active")
        .filter_map(|row| {
            Some((
                row["symbol"].as_str()?.to_ascii_uppercase(),
                row["market_id"].as_u64()?,
            ))
        })
        .collect())
}

pub(crate) struct FundingClient<'a> {
    client: &'a PublicClient,
    lighter: std::cell::OnceCell<Result<BTreeMap<String, u64>>>,
}

impl<'a> FundingClient<'a> {
    pub(crate) fn new(client: &'a PublicClient) -> Self {
        Self {
            client,
            lighter: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn lighter_market_id(&self, symbol: &str) -> Result<u64> {
        let markets = self.lighter.get_or_init(|| {
            self.client
                .get_json(
                    &format!("{LIGHTER_ROOT}/orderBookDetails"),
                    Duration::from_secs(15),
                )
                .and_then(|doc| lighter_markets(&doc))
        });
        markets
            .as_ref()
            .map_err(|err| anyhow::anyhow!("{err:#}"))?
            .get(&symbol.to_ascii_uppercase())
            .copied()
            .context("not listed on lighter")
    }

    pub(crate) fn fetch(
        &self,
        venue: &str,
        symbol: &str,
        start: i64,
        end: i64,
    ) -> Result<Vec<FundingPoint>> {
        let get = |url: &str| self.client.get_json(url, Duration::from_secs(15));
        let market_id = match venue {
            "lighter" => Some(self.lighter_market_id(symbol)?),
            "bybit_perp" | "okx_perp" | "deribit_perp" | "kucoin_perp" | "mexc_perp"
            | "bingx_perp" | "extended_perp" | "kraken_perp" | "dydx_perp" | "backpack_perp"
            | "woo_perp" | "cryptocom_perp" | "htx_perp" => None,
            _ => return fetch_legacy_leg(self.client, venue, symbol, start, end),
        };
        fetch_additional(venue, symbol, market_id, start..end, get)
    }
}

fn fetch_additional(
    venue: &str,
    symbol: &str,
    market_id: Option<u64>,
    window: std::ops::Range<i64>,
    mut get: impl FnMut(&str) -> Result<Value>,
) -> Result<Vec<FundingPoint>> {
    if venue == "kraken_perp" {
        // The public endpoint returns the settlement history without a pagination cursor.
        let url = format!(
            "https://futures.kraken.com/derivatives/api/v4/historicalfundingrates?symbol={symbol}"
        );
        return Ok(parse_page(venue, &get(&url)?)?
            .into_iter()
            .filter(|point| window.contains(&point.ts_ms))
            .collect());
    }
    const HOUR: i64 = crate::timeutil::HOUR_MS;
    let mut result = Vec::new();
    let mut cursor = window.start;
    let mut before = window.end;
    let mut after = None;
    let mut offset = 0;
    for page in 1..=500 {
        // Leave room below the 500-row limit even for inclusive endpoints.
        let chunk_end = (cursor
            + if venue == "lighter" {
                499 * HOUR
            } else if matches!(venue, "kucoin_perp" | "woo_perp") {
                3 * DAY_MS
            } else {
                7 * DAY_MS
            })
        .min(window.end);
        let url = match venue {
            "lighter" => {
                let id = market_id.context("missing Lighter market ID")?;
                let start_s = cursor.div_euclid(1000);
                let end_s = (chunk_end - 1).div_euclid(1000);
                let count = (end_s - start_s) / 3600 + 1;
                format!("{LIGHTER_ROOT}/fundings?market_id={id}&resolution=1h&start_timestamp={start_s}&end_timestamp={end_s}&count_back={count}")
            }
                "kucoin_perp" => format!("https://api-futures.kucoin.com/api/v1/contract/funding-rates?symbol={symbol}&from={cursor}&to={}", chunk_end - 1),
            "woo_perp" => format!("https://api.woo.org/v1/public/funding_rate_history?symbol={symbol}&start_t={cursor}&end_t={}&size=100", chunk_end-1),
            "cryptocom_perp" => format!("https://api.crypto.com/exchange/v1/public/get-valuations?instrument_name={symbol}&valuation_type=funding_hist&start_ts={cursor}&end_ts={}&count=300",chunk_end-1),
            "htx_perp" => format!("https://api.hbdm.com/linear-swap-api/v1/swap_historical_funding_rate?contract_code={symbol}&page_index={page}&page_size=50"),
            "mexc_perp" => format!("https://contract.mexc.com/api/v1/contract/funding_rate/history?symbol={symbol}&page_num={page}&page_size=100"),
            "dydx_perp" => {
                let cutoff = date(before - 1)?.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                format!("https://indexer.dydx.trade/v4/historicalFunding/{symbol}?effectiveBeforeOrAt={cutoff}&limit=100")
            }
            "backpack_perp" => format!("https://api.backpack.exchange/api/v1/fundingRates?symbol={symbol}&limit=1000&offset={offset}"),
            "extended_perp" => format!("https://api.starknet.extended.exchange/api/v1/info/{symbol}/funding?startTime={cursor}&endTime={}", chunk_end - 1),
            "bingx_perp" => format!("https://open-api.bingx.com/openApi/swap/v2/quote/fundingRate?symbol={symbol}&startTime={cursor}&endTime={}&limit=1000", chunk_end - 1),
            "deribit_perp" => format!("https://www.deribit.com/api/v2/public/get_funding_rate_history?instrument_name={symbol}&start_timestamp={cursor}&end_timestamp={}", chunk_end - 1),
            "bybit_perp" => format!("https://api.bybit.com/v5/market/funding/history?category=linear&symbol={symbol}&startTime={}&endTime={}&limit=200",window.start,before - 1),
            "okx_perp" => {
                let suffix = after.map_or_else(String::new, |ts| format!("&after={ts}"));
                format!("https://www.okx.com/api/v5/public/funding-rate-history?instId={symbol}&limit=100{suffix}")
            }
            _ => anyhow::bail!("unsupported funding venue {venue}"),
        };
        let events = parse_page(venue, &get(&url)?)
            .with_context(|| format!("{venue} funding page {page}"))?;
        offset += events.len();
        let oldest = events.iter().map(|point| point.ts_ms).min();
        let chunked = matches!(
            venue,
            "lighter"
                | "deribit_perp"
                | "kucoin_perp"
                | "bingx_perp"
                | "extended_perp"
                | "woo_perp"
                | "cryptocom_perp"
        );
        result.extend(events.into_iter().filter(|point| {
            if chunked {
                (cursor..chunk_end).contains(&point.ts_ms)
            } else {
                window.contains(&point.ts_ms)
            }
        }));
        if chunked {
            cursor = chunk_end;
            if cursor == window.end {
                return Ok(result);
            }
        } else {
            let Some(oldest) = oldest else {
                return Ok(result);
            };
            if oldest <= window.start {
                return Ok(result);
            }
            let upper = if matches!(venue, "bybit_perp" | "dydx_perp") {
                Some(before)
            } else {
                after
            };
            ensure!(
                upper.is_none_or(|prev| oldest < prev),
                "{venue} funding pagination did not advance"
            );
            before = oldest;
            after = Some(oldest);
        }
    }
    anyhow::bail!("{venue} funding pagination exceeded 500 pages")
}

/// Choose live public retrieval or offline archive replay.
pub enum CarrySource<'a> {
    Live(&'a CarryRequest),
    Archive(&'a Path),
}

pub fn run_carry(
    cfg: &Config,
    source: CarrySource<'_>,
    options: &CarryEvalConfig,
    reports_dir: Option<&Path>,
) -> Result<CarryReport> {
    options.validate()?;
    let destination = reports_dir
        .map(|p| resolve_output_dir(&cfg.repo_root, p, false))
        .transpose()?;
    let archive = match source {
        CarrySource::Archive(path) => {
            let archive: CarryArchive = serde_json::from_slice(
                &fs::read(path).with_context(|| format!("read {}", path.display()))?,
            )?;
            archive.validate_blacklist(cfg)?;
            archive
        }
        CarrySource::Live(request) => {
            let mut archive = request.prepare(cfg, Utc::now().timestamp_millis())?;
            let client = PublicClient::new()?;
            let funding = FundingClient::new(&client);
            archive.long_funding = funding.fetch(
                &archive.long_venue,
                &archive.long_symbol,
                archive.start_ms,
                archive.end_ms,
            )?;
            archive.short_funding = funding.fetch(
                &archive.short_venue,
                &archive.short_symbol,
                archive.start_ms,
                archive.end_ms,
            )?;
            archive
        }
    };
    let mut report = evaluate_carry(&archive, options)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        fs::write(
            dir.join("global_carry.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(
            dir.join("global_carry_archive.json"),
            serde_json::to_vec_pretty(&archive)?,
        )?;
        fs::write(dir.join("global_carry.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl CarryReport {
    fn markdown(&self) -> Result<String> {
        let mut md = format!(
            "# Global historical carry\n\n{} · Long {} ({}) / Short {} ({})\n\n{}\n\nUTC window `{}` to `{}` (exclusive).\n\n| Metric | Value |\n|---|---:|\n",
            self.canonical_asset, self.long_venue, self.long_symbol, self.short_venue, self.short_symbol,
            self.return_scope, date(self.start_ms)?, date(self.end_ms)?,
        );
        for (label, value) in [
            ("Gross funding USD", self.gross_funding_usd),
            ("Round-trip cost USD", self.round_trip_cost_usd),
            ("Net carry USD", self.net_carry_usd),
            ("Net return %", self.net_return_pct),
            ("Net carry-only APR %", self.net_apr_pct),
            ("Max carry drawdown bps", self.max_carry_drawdown_bps),
        ] {
            writeln!(md, "| {label} | {value:.6} |")?;
        }
        let breakeven = self
            .first_breakeven_hours
            .map_or_else(|| "—".into(), |h| format!("{h:.6}"));
        writeln!(md, "| First breakeven hours | {breakeven} |")?;
        md.push_str("\n## Daily Breakdown\n\n| UTC date | Long settlements | Short settlements | Gross funding bps | Cumulative net carry bps |\n|---|---:|---:|---:|---:|\n");
        for row in &self.daily_breakdown {
            writeln!(
                md,
                "| {} | {} | {} | {:.6} | {:.6} |",
                row.utc_date,
                row.long_settlements,
                row.short_settlements,
                row.gross_funding_bps,
                row.cumulative_net_carry_bps
            )?;
        }
        Ok(md)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> CarryRequest {
        CarryRequest {
            asset: "NVDA".into(),
            long_venue: "ondo_perp".into(),
            short_venue: "aster".into(),
            hip3_dex: "xyz".into(),
            long_symbol: None,
            short_symbol: None,
            days: 2,
        }
    }

    #[test]
    fn kucoin_and_mexc_funding_page_with_native_signed_millisecond_events() -> Result<()> {
        let mut kucoin_calls = 0;
        let kucoin = fetch_additional("kucoin_perp", "XBTUSDTM", None, 0..30 * DAY_MS, |url| {
            let ts = kucoin_calls * 3 * DAY_MS;
            assert!(url.contains(&format!("from={ts}&to={}", ts + 3 * DAY_MS - 1)));
            kucoin_calls += 1;
            Ok(json!({"code":"200000","data":[{"timepoint":ts,"fundingRate":-0.00001}]}))
        })?;
        assert_eq!(
            (kucoin_calls, kucoin.len(), kucoin[0].rate),
            (10, 10, -0.00001)
        );
        let mut calls = 0;
        let mut response = |url: &str| {
            calls += 1;
            assert!(url.contains(&format!("page_num={calls}&")));
            Ok(json!({"success":true,"code":0,"data":{"resultList":[
                {"settleTime":if calls==1 {DAY_MS} else {0},"fundingRate":"0.0002"}]}}))
        };
        let mexc = fetch_additional("mexc_perp", "BTC_USDT", None, 0..30 * DAY_MS, &mut response)?;
        assert_eq!(calls, 2);
        assert_eq!(
            mexc.iter().map(|p| (p.ts_ms, p.rate)).collect::<Vec<_>>(),
            [(DAY_MS, 0.0002), (0, 0.0002)]
        );
        let repeated = json!({"success":true,"code":0,"data":{"resultList":[{"settleTime":DAY_MS,"fundingRate":0.1}]}});
        assert!(
            fetch_additional("mexc_perp", "BTC_USDT", None, 0..30 * DAY_MS, |_| Ok(
                repeated.clone()
            ))
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn binance_funding_preserves_timestamp_and_signed_decimal() -> Result<()> {
        let points = parse_page(
            "binance_perp",
            &json!([{"symbol":"BTCUSDT","fundingTime":1796716800000_i64,"fundingRate":"-0.00002549"}]),
        )?;
        assert_eq!(points[0].ts_ms, 1796716800000);
        assert_eq!(points[0].rate, -0.00002549);
        Ok(())
    }

    #[test]
    fn carry_accounts_for_signed_settlements_once_in_utc_order() -> Result<()> {
        use crate::timeutil::HOUR_MS;
        let cfg = crate::config::load_config(None)?;
        let mut archive = request().prepare(&cfg, 2 * DAY_MS)?;
        let first = FundingPoint {
            ts_ms: HOUR_MS,
            rate: 0.004,
        };
        archive.long_funding = vec![FundingPoint {
            ts_ms: HOUR_MS,
            rate: 0.001,
        }];
        archive.short_funding = vec![
            FundingPoint {
                ts_ms: DAY_MS,
                rate: -0.001,
            },
            first,
            first,
            FundingPoint {
                ts_ms: 2 * DAY_MS,
                rate: 1.0,
            },
        ];
        let report = evaluate_carry(&archive, &CarryEvalConfig::default())?;
        assert_eq!(report.long_funding_usd, -10.0);
        assert_eq!(report.short_funding_usd, 30.0);
        assert_eq!(report.net_carry_usd, 2.0);
        assert_eq!(report.first_breakeven_hours, Some(1.0));
        assert_eq!(report.max_carry_drawdown_bps, 10.0);
        assert_eq!((report.positive_days, report.total_days), (1, 2));
        assert_eq!(report.daily_breakdown[0].short_settlements, 1);
        assert_eq!(report.daily_breakdown[1].utc_date, "1970-01-02");
        assert!((report.net_apr_pct - 3.65).abs() < 1e-12);
        assert!((report.gross_apr_pct - 36.5).abs() < 1e-12);

        archive.long_venue = "ondo_spot".into();
        assert!(evaluate_carry(&archive, &CarryEvalConfig::default()).is_err());
        archive.long_funding.clear();
        let report = evaluate_carry(&archive, &CarryEvalConfig::default())?;
        assert_eq!(report.long_funding_usd, 0.0);
        assert_eq!(report.net_carry_usd, 12.0);
        archive.short_funding.push(FundingPoint {
            rate: f64::NAN,
            ..first
        });
        assert!(evaluate_carry(&archive, &CarryEvalConfig::default()).is_err());
        Ok(())
    }

    #[test]
    fn historical_payloads_preserve_timestamp_and_rate() -> Result<()> {
        let hl = json!([{"time":1000,"fundingRate":"-0.001"}]);
        for (venue, doc) in [
            (
                "ondo_perp",
                json!({"success":true,"result":[{"time":"1970-01-01T00:00:01Z","fundingRate":"-0.001"}],"pageInfo":{"nextCursor":"next"}}),
            ),
            ("hl_hip3", hl.clone()),
            ("hl_perp", hl),
            (
                "aster",
                json!([{"fundingTime":1000,"fundingRate":"-0.001"}]),
            ),
            (
                "bitget_perp",
                json!({"code":"00000","data":[{"fundingTime":"1000","fundingRate":"-0.001"}]}),
            ),
            ("gate_perp", json!([{"t":1,"r":"-0.001"}])),
        ] {
            let points = parse_page(venue, &doc)?;
            assert_eq!(points.len(), 1, "{venue}");
            assert_eq!(points[0].ts_ms, 1000, "{venue}");
            assert_eq!(points[0].rate, -0.001, "{venue}");
        }
        assert!(parse_page("aster", &json!([{"fundingTime":1000,"fundingRate":"NaN"}])).is_err());
        Ok(())
    }

    #[test]
    fn new_venue_rates_use_settlement_units_and_direction() -> Result<()> {
        let lighter = json!({"code":200,"fundings":[
            {"timestamp":1,"rate":"-0.0037","direction":"long"},
            {"timestamp":2,"rate":"0.0037","direction":"short"},
            {"timestamp":3,"rate":0}
        ]});
        let points = parse_page("lighter", &lighter)?;
        assert_eq!(
            points.iter().map(|p| p.ts_ms).collect::<Vec<_>>(),
            [1000, 2000, 3000]
        );
        assert_eq!(
            points.iter().map(|p| p.rate).collect::<Vec<_>>(),
            [0.0037 / 100., -0.0037 / 100., 0.]
        );
        assert!(parse_page(
            "lighter",
            &json!({"code":200,"fundings":[{"timestamp":1,"rate":"1","direction":"unknown"}]})
        )
        .is_err());
        assert_eq!(venue_fee("lighter")?, 0.);
        let markets = lighter_markets(&json!({"code":200,"order_book_details":[
            {"symbol":"Nvda","market_id":110,"market_type":"perp","status":"active"},
            {"symbol":"BTC","market_id":9,"market_type":"spot","status":"active"}
        ]}))?;
        assert_eq!(markets, BTreeMap::from([("NVDA".into(), 110)]));
        for (venue, doc, expected) in [
            (
                "bybit_perp",
                json!({"retCode":0,"result":{"list":[{"fundingRateTimestamp":"1000","fundingRate":"0.0000247"}]}}),
                0.0000247,
            ),
            (
                "okx_perp",
                json!({"code":"0","data":[{"fundingTime":"1000","realizedRate":"-0.0000067","fundingRate":"0.1"}]}),
                -0.0000067,
            ),
            (
                "okx_perp",
                json!({"code":"0","data":[{"fundingTime":"1000","realizedRate":"","fundingRate":"0.1"}]}),
                0.1,
            ),
            (
                "deribit_perp",
                json!({"result":[{"timestamp":1000,"interest_1h":-2.06978e-6,"interest_8h":-2.32228e-6}]}),
                -2.06978e-6,
            ),
        ] {
            let points = parse_page(venue, &doc)?;
            assert_eq!((points[0].ts_ms, points[0].rate), (1000, expected));
        }
        Ok(())
    }

    #[test]
    fn new_venue_pagination_covers_long_windows_and_rejects_repeated_cursors() -> Result<()> {
        let hour = crate::timeutil::HOUR_MS;
        for (venue, hours, id, pages) in [
            ("lighter", 499, Some(110), 2),
            ("deribit_perp", 168, None, 5),
        ] {
            let mut calls = 0;
            let result = fetch_additional(venue, "NVDA", id, 0..720 * hour, |url| {
                let start = calls * hours * hour;
                calls += 1;
                if venue == "lighter" {
                    assert!(url.contains(&format!("start_timestamp={}&", start / 1000)));
                    Ok(
                        json!({"code":200,"fundings":[{"timestamp":start/1000,"rate":"0","direction":null}]}),
                    )
                } else {
                    assert!(url.contains(&format!("start_timestamp={start}&")));
                    Ok(json!({"result":[{"timestamp":start,"interest_1h":0}]}))
                }
            })?;
            assert_eq!(calls, pages);
            assert_eq!(result.len() as i64, pages);
        }
        for venue in ["bybit_perp", "okx_perp"] {
            let mut calls = 0;
            let response = |timestamp| {
                if venue == "bybit_perp" {
                    json!({"retCode":0,"result":{"list":[{"fundingRateTimestamp":timestamp,"fundingRate":"0.1"}]}})
                } else {
                    json!({"code":"0","data":[{"fundingTime":timestamp,"fundingRate":"0.1"}]})
                }
            };
            let points = fetch_additional(venue, "BTC", None, 0..100, |url| {
                calls += 1;
                if calls == 2 {
                    assert!(url.contains(if venue == "bybit_perp" {
                        "endTime=49"
                    } else {
                        "after=50"
                    }));
                }
                Ok(response(if calls == 1 { 50 } else { 0 }))
            })?;
            assert_eq!(points.iter().map(|p| p.ts_ms).collect::<Vec<_>>(), [50, 0]);
            assert!(fetch_additional(venue, "BTC", None, 0..100, |_| Ok(response(50))).is_err());
        }
        Ok(())
    }

    #[test]
    fn all_funding_paginators_cover_ninety_days() -> Result<()> {
        let hour = crate::timeutil::HOUR_MS;
        let end = 2160 * hour;
        let rate = "-0.000051";
        for &venue in SUPPORTED_CARRY_VENUES {
            let mut next = 0;
            let mut request = |url: &str, body: Option<Value>| -> Result<Value> {
                let url = reqwest::Url::parse(url)?;
                let query: BTreeMap<_, _> = url.query_pairs().collect();
                let param = |key: &str| -> Result<i64> {
                    Ok(query
                        .get(key)
                        .with_context(|| format!("missing {key}"))?
                        .parse()?)
                };
                let times: Vec<i64> = match venue {
                    "gate_perp" | "lighter" | "deribit_perp" | "kucoin_perp" | "bingx_perp"
                    | "extended_perp" | "cryptocom_perp" | "woo_perp" => {
                        let (start, last) = match venue {
                            "gate_perp" => (1000 * param("from")?, 1000 * param("to")?),
                            "lighter" => (
                                1000 * param("start_timestamp")?,
                                1000 * param("end_timestamp")?,
                            ),
                            "kucoin_perp" => (param("from")?, param("to")?),
                            "woo_perp" => (param("start_t")?, param("end_t")?),
                            "cryptocom_perp" => (param("start_ts")?, param("end_ts")?),
                            "bingx_perp" | "extended_perp" => {
                                (param("startTime")?, param("endTime")?)
                            }
                            _ => (param("start_timestamp")?, param("end_timestamp")?),
                        };
                        (start / hour..=last / hour)
                            .rev()
                            .map(|i| i * hour)
                            .collect()
                    }
                    "kraken_perp" => (-1..=2160).map(|i| i * hour).collect(),
                    "hl_perp" | "hl_hip3" | "aster" | "binance_perp" => {
                        let start = if let Some(body) = body {
                            integer(&body["startTime"])?
                        } else {
                            param("startTime")?
                        };
                        let first = ((start + hour - 1) / hour) * hour;
                        let limit = if venue.starts_with("hl_") { 500 } else { 1000 };
                        (first..end).step_by(hour as usize).take(limit).collect()
                    }
                    _ => {
                        let limit = match venue {
                            "bybit_perp" => 200,
                            "backpack_perp" => 1000,
                            "htx_perp" => 50,
                            _ => 100,
                        };
                        let upper = end - next * hour;
                        match venue {
                            "bybit_perp" => assert_eq!(param("endTime")?, upper - 1),
                            "dydx_perp" => {
                                let cutoff = DateTime::parse_from_rfc3339(
                                    query.get("effectiveBeforeOrAt").context("missing cutoff")?,
                                )?;
                                assert_eq!(
                                    cutoff.timestamp_millis(),
                                    upper - 1 + if next == 0 { 0 } else { 430 }
                                );
                            }
                            "backpack_perp" => assert_eq!(param("offset")?, next),
                            "okx_perp" if next > 0 => assert_eq!(param("after")?, upper),
                            "bitget_perp" => assert_eq!(param("pageNo")?, next / limit + 1),
                            "htx_perp" => assert_eq!(param("page_index")?, next / limit + 1),
                            "mexc_perp" => assert_eq!(param("page_num")?, next / limit + 1),
                            "ondo_perp" if next > 0 => assert_eq!(param("cursor")?, next),
                            _ => {}
                        }
                        next += if venue == "dydx_perp" {
                            limit.min(upper / hour)
                        } else {
                            limit
                        };
                        (0..upper / hour)
                            .rev()
                            .map(|i| i * hour)
                            .take(limit as usize)
                            .collect()
                    }
                };
                let rows: Vec<_> = times.into_iter().map(|t| match venue {
                    "ondo_perp" => json!({"time":date(t).expect("fixture time").to_rfc3339(),"fundingRate":rate}),
                    "gate_perp" => json!({"t":t/1000,"r":rate}),
                    "lighter" => json!({"timestamp":t/1000,"rate":"0.0051","direction":"short"}),
                    "deribit_perp" => json!({"timestamp":t,"interest_1h":rate,"interest_8h":0.5}),
                    "kucoin_perp" => json!({"timepoint":t,"fundingRate":rate}),
                    "extended_perp" => json!({"T":t+673,"f":rate}),
                    "dydx_perp" => json!({"effectiveAt":date(t+430).expect("fixture time").to_rfc3339(),"rate":rate}),
                    "backpack_perp" => json!({"intervalEndTimestamp":date(t).expect("fixture time").format("%Y-%m-%dT%H:%M:%S").to_string(),"fundingRate":rate}),
                    "kraken_perp" => json!({"timestamp":date(t).expect("fixture time").to_rfc3339(),"fundingRate":17.0,"relativeFundingRate":rate}),
                    "woo_perp" => json!({"funding_rate_timestamp":t,"funding_rate":rate}),
                    "cryptocom_perp" => json!({"t":t,"v":rate}),
                    "htx_perp" => json!({"funding_time":t.to_string(),"funding_rate":rate,"realized_rate":null}),
                    "mexc_perp" => json!({"settleTime":t,"fundingRate":rate}),
                    "bybit_perp" => json!({"fundingRateTimestamp":t,"fundingRate":rate}),
                    "hl_perp" | "hl_hip3" => json!({"time":t,"fundingRate":rate}),
                    _ => json!({"fundingTime":t,"fundingRate":rate}),
                }).collect();
                Ok(match venue {
                    "ondo_perp" => {
                        json!({"success":true,"result":rows,"pageInfo":{"nextCursor":(next < 2160).then(|| next.to_string())}})
                    }
                    "bitget_perp" => json!({"code":"00000","data":rows}),
                    "okx_perp" => json!({"code":"0","data":rows}),
                    "bingx_perp" => json!({"code":0,"data":rows}),
                    "extended_perp" => json!({"status":"OK","data":rows}),
                    "dydx_perp" => json!({"historicalFunding":rows}),
                    "kraken_perp" => json!({"result":"success","rates":rows}),
                    "lighter" => json!({"code":200,"fundings":rows}),
                    "deribit_perp" => json!({"result":rows}),
                    "kucoin_perp" => json!({"code":"200000","data":rows}),
                    "woo_perp" => json!({"success":true,"rows":rows}),
                    "cryptocom_perp" => json!({"code":0,"result":{"data":rows}}),
                    "htx_perp" => json!({"status":"ok","data":{"data":rows}}),
                    "mexc_perp" => json!({"success":true,"code":0,"data":{"resultList":rows}}),
                    "bybit_perp" => json!({"retCode":0,"result":{"list":rows}}),
                    _ => json!(rows),
                })
            };
            let mut events = match venue {
                "lighter" | "deribit_perp" | "kucoin_perp" | "mexc_perp" | "bybit_perp"
                | "woo_perp" | "htx_perp" | "cryptocom_perp" | "okx_perp" | "bingx_perp"
                | "extended_perp" | "kraken_perp" | "dydx_perp" | "backpack_perp" => {
                    fetch_additional(venue, "BTC", Some(1), 0..end, |url| request(url, None))?
                }
                _ => fetch_legacy_pages(venue, "BTC", 0, end, |url, body| {
                    assert!(!is_spot_venue(venue), "spot must never request funding");
                    request(url, body)
                })?,
            };
            if is_spot_venue(venue) {
                assert!(events.is_empty());
                continue;
            }
            events.sort_by_key(|point| point.ts_ms);
            assert_eq!(events.len(), 2160, "{venue}");
            for (i, point) in events.iter().enumerate() {
                assert_eq!(
                    point.ts_ms,
                    i as i64 * hour
                        + match venue {
                            "extended_perp" => 673,
                            "dydx_perp" => 430,
                            _ => 0,
                        },
                    "{venue}"
                );
                assert!((point.rate - (-0.000051)).abs() < 1e-15, "{venue}");
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_requests_fail_validation() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        for request in [
            CarryRequest {
                short_venue: "ondo_perp".into(),
                ..request()
            },
            CarryRequest {
                short_venue: "ondo_spot".into(),
                ..request()
            },
            CarryRequest {
                asset: "SKHYNIX".into(),
                ..request()
            },
            CarryRequest {
                days: 0,
                ..request()
            },
            CarryRequest {
                days: 91,
                ..request()
            },
        ] {
            assert!(request.prepare(&cfg, 2 * DAY_MS).is_err());
        }
        for (venue, symbol) in [("poloniex_spot", "BTC_USDT"), ("xt_spot", "btc_usdt")] {
            let cash_and_carry = CarryRequest {
                long_venue: venue.into(),
                short_venue: "hl_perp".into(),
                asset: "BTC".into(),
                ..request()
            };
            assert_eq!(
                cash_and_carry.prepare(&cfg, 2 * DAY_MS)?.long_symbol,
                symbol
            );
            let reversed = CarryRequest {
                short_venue: venue.into(),
                long_venue: "hl_perp".into(),
                ..cash_and_carry
            };
            assert!(reversed.prepare(&cfg, 2 * DAY_MS).is_err());
        }
        for notional_usd in [0.0, -1.0, f64::INFINITY] {
            assert!(CarryEvalConfig {
                notional_usd,
                ..CarryEvalConfig::default()
            }
            .validate()
            .is_err());
        }
        Ok(())
    }
}
