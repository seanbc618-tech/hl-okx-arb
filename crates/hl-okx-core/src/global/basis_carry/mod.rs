//! Unit-matched historical price-basis and settled-funding simulation.

mod candles;

pub(crate) use candles::fetch_leg_history;
use candles::validate_htx_spot_span;

use super::carry::{
    evaluate_carry, points, CarryArchive, CarryEvalConfig, CarryRequest, FundingClient,
};
use crate::{
    download::report_directory,
    http::PublicClient,
    paper::runtime::csv_row,
    timeutil::{DAY_MS, HOUR_MS},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

pub const SUPPORTED_BASIS_CARRY_VENUES: &[&str] = &[
    "hl_hip3",
    "hl_perp",
    "aster",
    "binance_perp",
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
    "binance_spot",
    "okx_spot",
    "bybit_spot",
    "gate_spot",
    "bitget_spot",
    "kucoin_spot",
    "kucoin_perp",
    "mexc_perp",
    "bingx_perp",
    "extended_perp",
    "kraken_perp",
    "dydx_perp",
    "backpack_perp",
    "bitget_perp",
    "bybit_perp",
    "okx_perp",
    "gate_perp",
    "lighter",
    "deribit_perp",
];

/// Timestamp of the completed candle's close, in Unix milliseconds.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct CandlePoint {
    pub ts_ms: i64,
    pub close: f64,
}

#[derive(Serialize, Deserialize)]
pub struct BasisCarryArchive {
    pub carry: CarryArchive,
    pub long_candles: Vec<CandlePoint>,
    pub short_candles: Vec<CandlePoint>,
}

#[derive(Serialize, Deserialize)]
pub struct BasisCarryHourlyRow {
    pub ts_ms: i64,
    pub utc_time: String,
    pub long_close: f64,
    pub short_close: f64,
    pub basis_bps: f64,
    pub cum_funding_usd: f64,
    pub unrealized_basis_usd: f64,
    pub combined_net_usd: f64,
    pub combined_net_pct: f64,
}

#[derive(Default)]
pub struct BasisCarryConfig {
    pub eval: CarryEvalConfig,
    pub min_entry_basis_bps: Option<f64>,
}

pub(super) fn validate_entry_basis(minimum: Option<f64>) -> Result<()> {
    ensure!(
        minimum.is_none_or(f64::is_finite),
        "min-entry-basis-bps must be finite"
    );
    Ok(())
}

fn basis_bps(long: f64, short: f64) -> f64 {
    (short - long) / (long / 2. + short / 2.) * 10_000.
}

#[derive(Serialize)]
pub struct EntryTiming {
    pub entered: bool,
    pub entry_ts_ms: Option<i64>,
    pub entry_wait_hours: usize,
}

#[derive(Serialize)]
pub struct BasisCarryReport {
    pub report_dir: Option<PathBuf>,
    pub archive_path: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub held_start_ms: i64,
    pub held_end_ms: i64,
    pub actual_span_days: f64,
    pub notional_usd: f64,
    pub unit_qty: f64,
    pub extra_slip_bps: f64,
    pub long_taker_bps: f64,
    pub short_taker_bps: f64,
    pub round_trip_cost_bps: f64,
    pub round_trip_cost_usd: f64,
    pub aligned_bars: usize,
    pub long_candle_count: usize,
    pub short_candle_count: usize,
    pub coverage_pct: f64,
    pub entry_long_price: f64,
    pub entry_short_price: f64,
    pub exit_long_price: f64,
    pub exit_short_price: f64,
    pub entry_basis_bps: Option<f64>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub entry_timing: Option<EntryTiming>,
    pub exit_basis_bps: f64,
    pub min_basis_bps: f64,
    pub max_basis_bps: f64,
    pub basis_std_bps: f64,
    pub long_settlements: usize,
    pub short_settlements: usize,
    pub funding_gross_usd: f64,
    pub funding_net_usd: f64,
    pub funding_net_apr_pct: f64,
    pub funding_max_dd_bps: f64,
    pub basis_pnl_usd: f64,
    pub combined_net_usd: f64,
    pub combined_net_return_pct: f64,
    pub combined_net_apr_pct: f64,
    pub combined_max_dd_usd: f64,
    pub combined_max_dd_bps: f64,
    pub hourly_curve: Vec<BasisCarryHourlyRow>,
    pub return_scope: &'static str,
}

pub(crate) fn candles(points: &[CandlePoint], start: i64, end: i64) -> Result<BTreeMap<i64, f64>> {
    let mut out = BTreeMap::new();
    for p in points {
        ensure!(
            p.close.is_finite() && p.close > 0.,
            "invalid close at {}",
            p.ts_ms
        );
        ensure!(
            p.ts_ms.rem_euclid(HOUR_MS) == 0,
            "unaligned hourly close timestamp {}",
            p.ts_ms
        );
        ensure!(
            out.insert(p.ts_ms, p.close).is_none(),
            "duplicate candle timestamp {}",
            p.ts_ms
        );
    }
    out.retain(|ts, _| (start..end).contains(ts));
    Ok(out)
}

pub fn evaluate_basis_carry(
    archive: &BasisCarryArchive,
    cfg: &CarryEvalConfig,
) -> Result<BasisCarryReport> {
    evaluate_basis_carry_with_entry(archive, cfg, None)
}

/// Evaluate an optional entry threshold against completed closes in chronological order.
pub fn evaluate_basis_carry_with_entry(
    archive: &BasisCarryArchive,
    cfg: &CarryEvalConfig,
    minimum: Option<f64>,
) -> Result<BasisCarryReport> {
    validate_entry_basis(minimum)?;
    let a = &archive.carry;
    let carry = evaluate_carry(a, cfg)?;
    let long = candles(&archive.long_candles, a.start_ms, a.end_ms)?;
    let short = candles(&archive.short_candles, a.start_ms, a.end_ms)?;
    let bars: Vec<_> = long
        .iter()
        .filter_map(|(&ts, &l)| Some((ts, l, *short.get(&ts)?)))
        .collect();
    ensure!(
        bars.len() >= 2,
        "at least two aligned hourly closes are required"
    );
    let entry = match minimum {
        None => Some(0),
        Some(threshold) => bars[..bars.len() - 1]
            .iter()
            .position(|&(_, l, s)| basis_bps(l, s) >= threshold),
    };
    let first_ts = bars[0].0;
    let (start, l0, s0) = entry.map_or((first_ts, 0., 0.), |i| bars[i]);
    let &(end, lf, sf) = bars.last().context("missing exit close")?;
    let span = if entry.is_some() {
        (end - start) as f64 / DAY_MS as f64
    } else {
        0.
    };
    let (unit_qty, cost) = if entry.is_some() {
        (
            cfg.notional_usd / (l0 / 2. + s0 / 2.),
            carry.round_trip_cost_usd,
        )
    } else {
        (0., 0.)
    };
    let bps = |usd: f64| usd / cfg.notional_usd * 10_000.;
    let mut events = BTreeMap::<i64, f64>::new();
    let mut counts = [0; 2];
    for ((stream, sign), count) in [(&a.long_funding, -1.), (&a.short_funding, 1.)]
        .into_iter()
        .zip(&mut counts)
    {
        if entry.is_none() {
            break;
        }
        let settled = points(stream, start + i64::from(minimum.is_some()), end + 1)?;
        *count = settled.len();
        for (ts, rate) in settled {
            *events.entry(ts).or_default() += rate * cfg.notional_usd * sign;
        }
    }
    let mut events = events.into_iter().peekable();
    let mut funding = 0.;
    let (mut funding_peak, mut peak) = (-cost, -cost);
    let (mut funding_dd, mut dd) = (0_f64, 0_f64);
    let mut curve = Vec::with_capacity(bars.len());
    for (ts, l, s) in bars {
        while let Some((_, payment)) = events.next_if(|(time, _)| *time <= ts) {
            funding += payment;
            funding_peak = funding_peak.max(funding - cost);
            funding_dd = funding_dd.max(funding_peak - (funding - cost));
        }
        let basis = basis_bps(l, s);
        let (mtm, net) = if entry.is_some() && ts >= start {
            let mtm = unit_qty * ((l - l0) - (s - s0));
            (mtm, funding + mtm - cost)
        } else {
            (0., 0.)
        };
        if entry.is_some() && ts >= start {
            peak = peak.max(net);
            dd = dd.max(peak - net);
        }
        ensure!(
            [basis, mtm, net, bps(net)].into_iter().all(f64::is_finite),
            "non-finite hourly accounting"
        );
        curve.push(BasisCarryHourlyRow {
            ts_ms: ts,
            utc_time: DateTime::<Utc>::from_timestamp_millis(ts)
                .context("invalid UTC close")?
                .to_rfc3339(),
            long_close: l,
            short_close: s,
            basis_bps: basis,
            cum_funding_usd: funding,
            unrealized_basis_usd: mtm,
            combined_net_usd: net,
            combined_net_pct: bps(net) / 100.,
        });
    }
    let held = &curve[entry.unwrap_or_default()..];
    let last = curve.last().context("empty curve")?;
    let mean = held.iter().map(|r| r.basis_bps).sum::<f64>() / held.len() as f64;
    let std = (held
        .iter()
        .map(|r| (r.basis_bps - mean).powi(2))
        .sum::<f64>()
        / curve.len() as f64)
        .sqrt();
    let funding_net = funding - cost;
    let annualize = |usd| {
        if span > 0. {
            bps(usd) / 100. * (365. / span)
        } else {
            0.
        }
    };
    let funding_apr = annualize(funding_net);
    let combined_apr = annualize(last.combined_net_usd);
    ensure!(
        [
            unit_qty,
            std,
            funding_apr,
            combined_apr,
            bps(dd),
            bps(funding_dd)
        ]
        .into_iter()
        .all(f64::is_finite)
            && (entry.is_none() || unit_qty > 0.),
        "non-finite basis carry summary"
    );
    let expected = (a.end_ms - 1).div_euclid(HOUR_MS) - (a.start_ms - 1).div_euclid(HOUR_MS);
    Ok(BasisCarryReport {
        report_dir:None,archive_path:None,csv_path:None,orders_submitted:false,
        canonical_asset:a.canonical_asset.clone(),long_venue:a.long_venue.clone(),short_venue:a.short_venue.clone(),
        long_symbol:a.long_symbol.clone(),short_symbol:a.short_symbol.clone(),
        start_ms:a.start_ms,end_ms:a.end_ms,held_start_ms:start,held_end_ms:end,actual_span_days:span,
        notional_usd:cfg.notional_usd,unit_qty,extra_slip_bps:cfg.extra_slip_bps,long_taker_bps:a.long_taker_bps,short_taker_bps:a.short_taker_bps,
        round_trip_cost_bps:carry.round_trip_cost_bps,round_trip_cost_usd:cost,
        aligned_bars:curve.len(),long_candle_count:long.len(),short_candle_count:short.len(),coverage_pct:curve.len() as f64 / expected as f64 *100.,
        entry_long_price:l0,entry_short_price:s0,exit_long_price:lf,exit_short_price:sf,
        entry_basis_bps:entry.map(|i| curve[i].basis_bps),exit_basis_bps:last.basis_bps,
        entry_timing:minimum.map(|_| EntryTiming {
            entered:entry.is_some(), entry_ts_ms:entry.map(|_| start),
            entry_wait_hours:entry.map_or(curve.len(), |_| ((start - first_ts) / HOUR_MS) as usize),
        }),
        min_basis_bps:held.iter().map(|r|r.basis_bps).fold(f64::INFINITY,f64::min),
        max_basis_bps:held.iter().map(|r|r.basis_bps).fold(f64::NEG_INFINITY,f64::max),basis_std_bps:std,
        long_settlements:counts[0],short_settlements:counts[1],funding_gross_usd:funding,funding_net_usd:funding_net,
        funding_net_apr_pct:funding_apr,funding_max_dd_bps:bps(funding_dd),
        basis_pnl_usd:last.unrealized_basis_usd,combined_net_usd:last.combined_net_usd,
        combined_net_return_pct:last.combined_net_pct,combined_net_apr_pct:combined_apr,
        combined_max_dd_usd:dd,combined_max_dd_bps:bps(dd),hourly_curve:curve,
        return_scope:"Combined settled funding and hourly close price-basis mark-to-market, unit-matched and net of fees and slippage. Excludes intrabar liquidation, margin dynamics and borrow costs.",
    })
}

pub enum BasisCarrySource<'a> {
    Live(&'a CarryRequest),
    Archive(&'a Path),
}

pub fn run_basis_carry(
    config: &Config,
    source: BasisCarrySource<'_>,
    cfg: &BasisCarryConfig,
    reports_dir: Option<&Path>,
    export_csv: bool,
) -> Result<BasisCarryReport> {
    cfg.eval.validate()?;
    validate_entry_basis(cfg.min_entry_basis_bps)?;
    ensure!(
        !export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let archive = match source {
        BasisCarrySource::Archive(path) => serde_json::from_slice(
            &fs::read(path).with_context(|| format!("read {}", path.display()))?,
        )?,
        BasisCarrySource::Live(request) => {
            let mut carry = request.prepare(config, Utc::now().timestamp_millis())?;
            for venue in [&carry.long_venue, &carry.short_venue] {
                if venue == "htx_spot" {
                    validate_htx_spot_span(carry.start_ms, carry.end_ms)?;
                }
                ensure!(
                    SUPPORTED_BASIS_CARRY_VENUES.contains(&venue.as_str()),
                    "unsupported public hourly candle venue {venue}"
                );
            }
            let client = PublicClient::new()?;
            let funding = FundingClient::new(&client);
            let mut legs = Vec::new();
            for (venue, symbol, settlements) in [
                (
                    &carry.long_venue,
                    &carry.long_symbol,
                    &mut carry.long_funding,
                ),
                (
                    &carry.short_venue,
                    &carry.short_symbol,
                    &mut carry.short_funding,
                ),
            ] {
                let (candles, history) = fetch_leg_history(
                    &client,
                    &funding,
                    venue,
                    symbol,
                    carry.start_ms,
                    carry.end_ms,
                )?;
                legs.push(candles);
                *settlements = history;
            }
            let short_candles = legs.pop().context("missing short candles")?;
            let long_candles = legs.pop().context("missing long candles")?;
            BasisCarryArchive {
                carry,
                long_candles,
                short_candles,
            }
        }
    };
    archive.carry.validate_blacklist(config)?;
    let mut report = evaluate_basis_carry_with_entry(&archive, &cfg.eval, cfg.min_entry_basis_bps)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        let path = dir.join("global_basis_carry_archive.json");
        fs::write(&path, serde_json::to_vec_pretty(&archive)?)?;
        report.archive_path = Some(path);
        report.report_dir = Some(dir.clone());
        if export_csv {
            let path = dir.join("global_basis_carry_hourly.csv");
            fs::write(&path, report.csv())?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_basis_carry.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_basis_carry.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl BasisCarryReport {
    fn csv(&self) -> String {
        let mut out=String::from("ts_ms,utc_time,long_close,short_close,basis_bps,cum_funding_usd,unrealized_basis_usd,combined_net_usd,combined_net_pct\r\n");
        for r in &self.hourly_curve {
            out.push_str(&csv_row([
                r.ts_ms.to_string(),
                r.utc_time.clone(),
                r.long_close.to_string(),
                r.short_close.to_string(),
                r.basis_bps.to_string(),
                r.cum_funding_usd.to_string(),
                r.unrealized_basis_usd.to_string(),
                r.combined_net_usd.to_string(),
                r.combined_net_pct.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    fn markdown(&self) -> Result<String> {
        let mut out=format!("# Global basis and funding carry\n\n{} · {} → {}\n\n{}\n\nHeld window (UTC milliseconds, inclusive) {} to {}. Aligned closes {} ({:.2}% coverage).\n\n| Metric | Value |\n|---|---:|\n",self.canonical_asset,self.long_venue,self.short_venue,self.return_scope,self.held_start_ms,self.held_end_ms,self.aligned_bars,self.coverage_pct);
        if let Some(timing) = &self.entry_timing {
            writeln!(out, "| Entry triggered | {} |", timing.entered)?;
            writeln!(out, "| Entry wait hours | {} |", timing.entry_wait_hours)?;
        }
        for (label, value) in [
            ("Matched base units", self.unit_qty),
            ("Round-trip costs USD", self.round_trip_cost_usd),
            ("Gross funding USD", self.funding_gross_usd),
            ("Basis PnL USD", self.basis_pnl_usd),
            ("Combined net USD", self.combined_net_usd),
            ("Combined net APR %", self.combined_net_apr_pct),
            ("Combined max drawdown USD", self.combined_max_dd_usd),
            ("Combined max drawdown bps", self.combined_max_dd_bps),
            ("Funding-only net APR %", self.funding_net_apr_pct),
            ("Funding-only max drawdown bps", self.funding_max_dd_bps),
        ] {
            writeln!(out, "| {label} | {value:.6} |")?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
