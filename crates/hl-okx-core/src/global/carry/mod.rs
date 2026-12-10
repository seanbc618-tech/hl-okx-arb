//! Historical settled funding accounting on constant USD notional.

mod history;
mod symbols;

pub(super) use history::backpack_time;
pub(crate) use history::FundingClient;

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
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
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
mod tests;
