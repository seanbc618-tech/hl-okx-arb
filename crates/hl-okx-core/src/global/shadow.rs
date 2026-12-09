//! Offline indicative funding and L2 spread replay.

use super::watch::{GlobalWatchObservation, GlobalWatchSample, OpportunityKey};
use crate::{
    download::report_directory,
    paper::runtime::csv_row,
    timeutil::HOUR_MS,
    universe::{is_banned, is_banned_from_cfg},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Write as _},
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize)]
pub struct ShadowConfig {
    pub capital_usd: f64,
    pub extra_slip_bps: f64,
    pub max_per_asset_pct: f64,
    pub max_per_venue_pct: f64,
    pub max_long_venue_pct: Option<f64>,
    pub max_short_venue_pct: Option<f64>,
    pub max_positions: usize,
    pub min_entry_apr_pct: f64,
    pub exit_apr_pct: f64,
    pub max_breakeven_hours: f64,
    pub max_drawdown_pct: f64,
    pub allow_market_hours_warning: bool,
    pub export_csv: bool,
}

impl Default for ShadowConfig {
    fn default() -> Self {
        Self {
            capital_usd: 100_000.,
            extra_slip_bps: 4.,
            max_per_asset_pct: 25.,
            max_per_venue_pct: 40.,
            max_long_venue_pct: None,
            max_short_venue_pct: None,
            max_positions: 8,
            min_entry_apr_pct: 5.,
            exit_apr_pct: 0.,
            max_breakeven_hours: 168.,
            max_drawdown_pct: 2.,
            allow_market_hours_warning: false,
            export_csv: false,
        }
    }
}

impl ShadowConfig {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.capital_usd.is_finite() && self.capital_usd > 0.,
            "capital-usd must be finite and positive"
        );
        ensure!(
            self.extra_slip_bps.is_finite() && self.extra_slip_bps >= 0.,
            "extra-slip-bps must be finite and nonnegative"
        );
        for (name, value) in [
            ("max-per-asset-pct", self.max_per_asset_pct),
            ("max-per-venue-pct", self.max_per_venue_pct),
            (
                "max-long-venue-pct",
                self.max_long_venue_pct.unwrap_or(self.max_per_venue_pct),
            ),
            (
                "max-short-venue-pct",
                self.max_short_venue_pct.unwrap_or(self.max_per_venue_pct),
            ),
            ("max-drawdown-pct", self.max_drawdown_pct),
        ] {
            ensure!(value > 0. && value <= 100., "{name} must be in (0, 100]");
        }
        ensure!(self.max_positions >= 1, "max-positions must be at least 1");
        ensure!(
            self.min_entry_apr_pct.is_finite()
                && self.exit_apr_pct.is_finite()
                && self.exit_apr_pct <= self.min_entry_apr_pct,
            "APR gates must be finite and exit-apr-pct must not exceed min-entry-apr-pct"
        );
        ensure!(
            self.max_breakeven_hours.is_finite() && self.max_breakeven_hours > 0.,
            "max-breakeven-hours must be finite and positive"
        );
        Ok(())
    }
}

#[derive(Serialize)]
pub struct ShadowPosition {
    pub key: OpportunityKey,
    pub notional_usd: f64,
    pub entry_ts_ms: i64,
    pub last_ts_ms: i64,
    pub entry_exec_spread_bps: f64,
    pub last_exec_spread_bps: f64,
    pub last_funding_edge_bps: f64,
    pub last_indicative_apr_pct: f64,
    pub round_trip_fee_bps: f64,
    pub entry_cost_usd: f64,
    pub accrued_funding_usd: f64,
    pub unrealized_spread_usd: f64,
}

#[derive(Serialize)]
pub struct ShadowClosedPosition {
    #[serde(flatten)]
    pub position: ShadowPosition,
    pub exit_ts_ms: i64,
    pub exit_cost_usd: f64,
    pub realized_pnl_usd: f64,
    pub reason: &'static str,
}

#[derive(Serialize)]
pub struct ShadowEvent {
    pub ts_ms: i64,
    pub event_type: &'static str,
    pub key: Option<OpportunityKey>,
    pub reason: Option<&'static str>,
    pub notional_usd: Option<f64>,
}

#[derive(Serialize)]
pub struct ShadowEquityPoint {
    pub ts_ms: i64,
    pub equity_usd: f64,
    pub peak_equity_usd: f64,
    pub drawdown_pct: f64,
    pub realized_pnl_usd: f64,
    pub unrealized_open_pnl_usd: f64,
    pub open_positions: usize,
    pub open_notional_usd: f64,
    pub circuit_tripped: bool,
}

#[derive(Serialize)]
pub struct GlobalShadowReport {
    pub report_dir: Option<PathBuf>,
    pub orders_submitted: bool,
    pub config: ShadowConfig,
    pub samples: usize,
    pub final_equity_usd: f64,
    pub realized_pnl_usd: f64,
    pub total_fees_slip_usd: f64,
    pub total_accrued_funding_usd: f64,
    pub total_spread_pnl_usd: f64,
    pub skipped_gap_hours: f64,
    pub max_drawdown_pct: f64,
    pub circuit_tripped: bool,
    pub circuit_tripped_ts_ms: Option<i64>,
    pub open_positions: Vec<ShadowPosition>,
    pub closed_positions: Vec<ShadowClosedPosition>,
    pub events: Vec<ShadowEvent>,
    pub equity_curve: Vec<ShadowEquityPoint>,
    pub return_scope: &'static str,
}

fn finite(value: Option<f64>) -> Option<f64> {
    value.filter(|x| x.is_finite())
}

fn exit_reason(obs: &GlobalWatchObservation, cfg: &ShadowConfig) -> Option<&'static str> {
    if super::risk::has_hard_comparability_hazard(&obs.comparability_warnings) {
        Some("comparability_hazard")
    } else if !cfg.allow_market_hours_warning && obs.market_hours_warning {
        Some("market_hours_warning")
    } else if finite(obs.indicative_funding_apr_pct).is_some_and(|apr| apr < cfg.exit_apr_pct) {
        Some("funding_below_exit")
    } else {
        None
    }
}

fn available(
    key: &OpportunityKey,
    open: &BTreeMap<OpportunityKey, ShadowPosition>,
    cfg: &ShadowConfig,
) -> f64 {
    let mut total = 0.;
    let mut asset = 0.;
    let mut long = 0.;
    let mut short = 0.;
    let split = cfg.max_long_venue_pct.is_some() || cfg.max_short_venue_pct.is_some();
    for (k, p) in open {
        total += p.notional_usd;
        if key.canonical_asset == k.canonical_asset {
            asset += p.notional_usd;
        }
        if key.long_venue == k.long_venue || (!split && key.long_venue == k.short_venue) {
            long += p.notional_usd;
        }
        if key.short_venue == k.short_venue || (!split && key.short_venue == k.long_venue) {
            short += p.notional_usd;
        }
    }
    let cap = |pct: f64| cfg.capital_usd * (pct / 100.);
    (cfg.capital_usd - total)
        .min(cap(cfg.max_per_asset_pct) - asset)
        .min(cap(cfg.max_long_venue_pct.unwrap_or(cfg.max_per_venue_pct)) - long)
        .min(cap(cfg.max_short_venue_pct.unwrap_or(cfg.max_per_venue_pct)) - short)
}

struct Entry {
    spread: f64,
    net: f64,
    apr: f64,
    rate: f64,
    fee: f64,
    depth: f64,
}

impl Entry {
    fn from_observation(o: &GlobalWatchObservation, cfg: &ShadowConfig) -> Option<Self> {
        if !o.l2_verified
            || exit_reason(o, cfg).is_some()
            || o.long_venue
                .trim()
                .eq_ignore_ascii_case(o.short_venue.trim())
        {
            return None;
        }
        let apr = finite(o.indicative_funding_apr_pct).filter(|x| *x >= cfg.min_entry_apr_pct)?;
        let fee = finite(o.round_trip_fee_bps).filter(|x| *x >= 0.)?;
        finite(o.l2_fee_breakeven_hours).filter(|x| *x >= 0. && *x <= cfg.max_breakeven_hours)?;
        Some(Self {
            spread: finite(o.l2_exec_spread_bps)?,
            net: finite(o.l2_net_spread_bps)?,
            apr,
            rate: finite(o.funding_edge_per_hour_bps)?,
            fee,
            depth: finite(o.l2_long_depth_usd)?.min(finite(o.l2_short_depth_usd)?),
        })
    }
}

struct State {
    open: BTreeMap<OpportunityKey, ShadowPosition>,
    closed: Vec<ShadowClosedPosition>,
    events: Vec<ShadowEvent>,
    realized: f64,
    peak: f64,
    max_dd: f64,
    tripped: Option<i64>,
}

impl State {
    fn mark(
        &mut self,
        ts: i64,
        observations: &BTreeMap<OpportunityKey, &GlobalWatchObservation>,
        cfg: &ShadowConfig,
    ) {
        self.open.retain(|key, p| {
            let dt = (i128::from(ts) - i128::from(p.last_ts_ms)) as f64 / HOUR_MS as f64;
            if dt > 0. && dt <= 1. {
                p.accrued_funding_usd += p.notional_usd * (p.last_funding_edge_bps / 10_000.) * dt;
            }
            p.last_ts_ms = ts;
            let Some(obs) = observations.get(key) else {
                return true;
            };
            if let Some(spread) = finite(obs.l2_exec_spread_bps) {
                p.last_exec_spread_bps = spread;
                p.unrealized_spread_usd =
                    p.notional_usd * ((p.entry_exec_spread_bps - spread) / 10_000.);
            }
            if let Some(rate) = finite(obs.funding_edge_per_hour_bps) {
                p.last_funding_edge_bps = rate;
            }
            if let Some(apr) = finite(obs.indicative_funding_apr_pct) {
                p.last_indicative_apr_pct = apr;
            }
            let Some(reason) = exit_reason(obs, cfg) else {
                return true;
            };
            let exit_cost = p.entry_cost_usd;
            let realized =
                p.accrued_funding_usd + p.unrealized_spread_usd - p.entry_cost_usd - exit_cost;
            self.realized += realized;
            self.events.push(ShadowEvent {
                ts_ms: ts,
                event_type: "exit",
                key: Some(key.clone()),
                reason: Some(reason),
                notional_usd: Some(p.notional_usd),
            });
            self.closed.push(ShadowClosedPosition {
                position: ShadowPosition {
                    key: key.clone(),
                    ..*p
                },
                exit_ts_ms: ts,
                exit_cost_usd: exit_cost,
                realized_pnl_usd: realized,
                reason,
            });
            false
        });
    }

    fn equity(&mut self, ts: i64, cfg: &ShadowConfig) -> Result<ShadowEquityPoint> {
        let unrealized: f64 = self
            .open
            .values()
            .map(|p| p.accrued_funding_usd + p.unrealized_spread_usd - p.entry_cost_usd)
            .sum();
        let equity = cfg.capital_usd + self.realized + unrealized;
        self.peak = self.peak.max(equity);
        let dd = (self.peak - equity) / self.peak * 100.;
        ensure!(
            equity.is_finite() && dd.is_finite(),
            "shadow equity overflow"
        );
        self.max_dd = self.max_dd.max(dd);
        if self.tripped.is_none() && dd >= cfg.max_drawdown_pct {
            self.tripped = Some(ts);
            self.events.push(ShadowEvent {
                ts_ms: ts,
                event_type: "circuit_tripped",
                key: None,
                reason: Some("max_drawdown"),
                notional_usd: None,
            });
        }
        Ok(ShadowEquityPoint {
            ts_ms: ts,
            equity_usd: equity,
            peak_equity_usd: self.peak,
            drawdown_pct: dd,
            realized_pnl_usd: self.realized,
            unrealized_open_pnl_usd: unrealized,
            open_positions: self.open.len(),
            open_notional_usd: self.open.values().map(|p| p.notional_usd).sum(),
            circuit_tripped: self.tripped.is_some(),
        })
    }
}

pub fn simulate_global_shadow(
    samples: &[GlobalWatchSample],
    cfg: &ShadowConfig,
) -> Result<GlobalShadowReport> {
    cfg.validate()?;
    ensure!(!samples.is_empty(), "no watch samples");
    for sample in samples {
        for o in &sample.verified {
            ensure!(
                !is_banned(&o.canonical_asset, None, None),
                "blacklisted asset {}",
                o.canonical_asset
            );
            ensure!(
                !o.canonical_asset.trim().is_empty()
                    && !o.long_venue.trim().is_empty()
                    && !o.short_venue.trim().is_empty(),
                "empty observation key"
            );
        }
    }
    ensure!(
        samples.windows(2).all(|w| w[0].ts_ms <= w[1].ts_ms),
        "watch timestamps must be non-decreasing"
    );
    let mut state = State {
        open: BTreeMap::new(),
        closed: Vec::new(),
        events: Vec::new(),
        realized: 0.,
        peak: cfg.capital_usd,
        max_dd: 0.,
        tripped: None,
    };
    let mut curve = Vec::with_capacity(samples.len());
    let mut previous = None;
    let mut gap_hours = 0.;
    for sample in samples {
        let ts = sample.ts_ms;
        if let Some(prev) = previous {
            let hours = (i128::from(ts) - i128::from(prev)) as f64 / HOUR_MS as f64;
            if hours > 1. && !state.open.is_empty() {
                gap_hours += hours;
            }
        }
        previous = Some(ts);
        // For duplicate canonical keys, prefer risk warnings, then verified depth
        // observations and better finite net spreads. Preserve file order on ties.
        let mut observed = BTreeMap::<OpportunityKey, &GlobalWatchObservation>::new();
        let quality = |o: &GlobalWatchObservation| {
            (
                exit_reason(o, cfg).is_some(),
                o.l2_verified,
                finite(o.l2_net_spread_bps),
            )
        };
        for o in &sample.verified {
            let key = OpportunityKey {
                canonical_asset: o.canonical_asset.trim().to_ascii_uppercase(),
                long_venue: o.long_venue.trim().to_ascii_lowercase(),
                short_venue: o.short_venue.trim().to_ascii_lowercase(),
                kind: o.kind,
            };
            let slot = observed.entry(key).or_insert(o);
            if quality(o) > quality(slot) {
                *slot = o;
            }
        }
        state.mark(ts, &observed, cfg);
        let mut point = state.equity(ts, cfg)?;
        if sample.ok && state.tripped.is_none() {
            let mut candidates: Vec<_> = observed
                .into_iter()
                .filter_map(|(key, o)| {
                    if state.open.contains_key(&key) {
                        return None;
                    }
                    Some((key, Entry::from_observation(o, cfg)?))
                })
                .collect();
            candidates.sort_by(|(a, x), (b, y)| {
                y.apr
                    .total_cmp(&x.apr)
                    .then_with(|| y.net.total_cmp(&x.net))
                    .then_with(|| a.cmp(b))
            });
            for (key, e) in candidates {
                if state.open.len() >= cfg.max_positions || state.tripped.is_some() {
                    break;
                }
                let notional = available(&key, &state.open, cfg).min(e.depth);
                if notional <= 1e-6 {
                    continue;
                }
                let cost = notional * ((e.fee / 2. + cfg.extra_slip_bps / 2.) / 10_000.);
                state.events.push(ShadowEvent {
                    ts_ms: ts,
                    event_type: "entry",
                    key: Some(key.clone()),
                    reason: None,
                    notional_usd: Some(notional),
                });
                state.open.insert(
                    key.clone(),
                    ShadowPosition {
                        key,
                        notional_usd: notional,
                        entry_ts_ms: ts,
                        last_ts_ms: ts,
                        entry_exec_spread_bps: e.spread,
                        last_exec_spread_bps: e.spread,
                        last_funding_edge_bps: e.rate,
                        last_indicative_apr_pct: e.apr,
                        round_trip_fee_bps: e.fee,
                        entry_cost_usd: cost,
                        accrued_funding_usd: 0.,
                        unrealized_spread_usd: 0.,
                    },
                );
                point = state.equity(ts, cfg)?;
            }
        }
        curve.push(point);
    }
    let final_equity = curve.last().context("no replay equity")?.equity_usd;
    let mut fees = state.closed.iter().map(|p| p.exit_cost_usd).sum::<f64>();
    let mut funding = 0.;
    let mut spread = 0.;
    for p in state
        .open
        .values()
        .chain(state.closed.iter().map(|p| &p.position))
    {
        fees += p.entry_cost_usd;
        funding += p.accrued_funding_usd;
        spread += p.unrealized_spread_usd;
    }
    ensure!(
        (final_equity - (cfg.capital_usd + funding + spread - fees)).abs() < 1e-6,
        "shadow equity conservation failed"
    );
    Ok(GlobalShadowReport {report_dir:None,orders_submitted:false,config:cfg.clone(),samples:samples.len(),
        final_equity_usd:final_equity,realized_pnl_usd:state.realized,total_fees_slip_usd:fees,
        total_accrued_funding_usd:funding,total_spread_pnl_usd:spread,skipped_gap_hours:gap_hours,
        max_drawdown_pct:state.max_dd,circuit_tripped:state.tripped.is_some(),circuit_tripped_ts_ms:state.tripped,
        open_positions:state.open.into_values().collect(),closed_positions:state.closed,
        events:state.events,equity_curve:curve,
        return_scope:"Offline L2 shadow replay using observed L2 execution spreads and time-proportioned indicative funding rates (gaps >1h skipped). Not exchange settlement receipts; zero live orders."})
}

pub fn run_global_shadow(
    config: &Config,
    inputs: &[PathBuf],
    cfg: &ShadowConfig,
    reports_dir: Option<&Path>,
) -> Result<GlobalShadowReport> {
    cfg.validate()?;
    ensure!(!inputs.is_empty(), "at least one --input is required");
    ensure!(
        !cfg.export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let mut samples = Vec::new();
    for input in inputs {
        let path = if input.is_dir() {
            let events = input.join("global_watch_events.jsonl");
            if events.exists() {
                events
            } else {
                input.join("global_watch_samples.jsonl")
            }
        } else {
            input.clone()
        };
        let mut previous = None;
        let file = File::open(&path).with_context(|| format!("open {}", path.display()))?;
        for (line, text) in BufReader::new(file).lines().enumerate() {
            let sample: GlobalWatchSample = serde_json::from_str(&text?)
                .with_context(|| format!("{} line {}", path.display(), line + 1))?;
            ensure!(
                previous.is_none_or(|ts| ts <= sample.ts_ms),
                "{} line {}: decreasing timestamp",
                path.display(),
                line + 1
            );
            previous = Some(sample.ts_ms);
            for o in &sample.verified {
                ensure!(
                    !is_banned_from_cfg(&o.canonical_asset, config),
                    "blacklisted asset {}",
                    o.canonical_asset
                );
            }
            samples.push(sample);
        }
        ensure!(previous.is_some(), "empty watch session {}", path.display());
    }
    samples.sort_by_key(|sample| sample.ts_ms);
    let mut report = simulate_global_shadow(&samples, cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        fs::write(
            dir.join("global_shadow_summary.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_shadow_report.md"), report.markdown()?)?;
        let mut events = BufWriter::new(File::create(dir.join("global_shadow_events.jsonl"))?);
        for event in &report.events {
            serde_json::to_writer(&mut events, event)?;
            writeln!(events)?;
        }
        events.flush()?;
        if cfg.export_csv {
            fs::write(dir.join("global_shadow_equity.csv"), report.csv())?;
        }
    }
    Ok(report)
}

impl GlobalShadowReport {
    fn csv(&self) -> String {
        let mut out=String::from("ts_ms,equity_usd,peak_equity_usd,drawdown_pct,realized_pnl_usd,unrealized_open_pnl_usd,open_positions,open_notional_usd,circuit_tripped\r\n");
        for p in &self.equity_curve {
            out.push_str(&csv_row([
                p.ts_ms.to_string(),
                p.equity_usd.to_string(),
                p.peak_equity_usd.to_string(),
                p.drawdown_pct.to_string(),
                p.realized_pnl_usd.to_string(),
                p.unrealized_open_pnl_usd.to_string(),
                p.open_positions.to_string(),
                p.open_notional_usd.to_string(),
                p.circuit_tripped.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    fn markdown(&self) -> Result<String> {
        let mut out = format!(
            "# Global shadow replay\n\n{}\n\n| Metric | Value |\n|---|---:|\n",
            self.return_scope
        );
        writeln!(
            out,
            "| Samples | {} |\n| Open / closed positions | {} / {} |\n| Circuit tripped | {} |",
            self.samples,
            self.open_positions.len(),
            self.closed_positions.len(),
            self.circuit_tripped
        )?;
        for (label, value) in [
            ("Final equity USD", self.final_equity_usd),
            ("Indicative funding USD", self.total_accrued_funding_usd),
            ("Spread PnL USD", self.total_spread_pnl_usd),
            ("Fees and slippage USD", self.total_fees_slip_usd),
            ("Max drawdown %", self.max_drawdown_pct),
            ("Skipped gap hours while exposed", self.skipped_gap_hours),
        ] {
            writeln!(out, "| {label} | {value:.6} |")?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::{scoring::OpportunityKind, AssetClass};

    fn obs(asset: &str, short: &str, depth: f64, spread: f64) -> GlobalWatchObservation {
        GlobalWatchObservation {
            canonical_asset: asset.into(),
            asset_class: AssetClass::Crypto,
            kind: OpportunityKind::PerpPerp,
            long_venue: "lighter".into(),
            short_venue: short.into(),
            l2_verified: true,
            l2_exec_spread_bps: Some(spread),
            round_trip_fee_bps: Some(6.),
            l2_net_spread_bps: Some(spread - 6.),
            l2_long_depth_usd: Some(depth + 100.),
            l2_short_depth_usd: Some(depth),
            funding_edge_per_hour_bps: Some(2.),
            indicative_funding_apr_pct: Some(10.),
            market_hours_warning: false,
            comparability_warnings: vec![],
            index_divergence_bps: None,
            fee_breakeven_hours: Some(0.),
            l2_fee_breakeven_hours: Some(0.),
        }
    }

    fn sample(hours: i64, verified: Vec<GlobalWatchObservation>) -> GlobalWatchSample {
        GlobalWatchSample {
            ts_ms: hours * HOUR_MS,
            ok: true,
            error: None,
            venues_ok: 2,
            venues_total: 2,
            verified,
        }
    }

    #[test]
    fn informational_quote_mismatch_allows_entry_but_hard_warning_exits() -> Result<()> {
        let mut entry = obs("BTC", "aster", 10_000., 20.);
        entry
            .comparability_warnings
            .push("quote_currency_mismatch".into());
        let mut hazard = obs("BTC", "aster", 10_000., 19.);
        hazard
            .comparability_warnings
            .push("missing_reference_price".into());
        let mut blocked = obs("ETH", "aster", 10_000., 22.);
        blocked
            .comparability_warnings
            .push("reference_price_diverged".into());
        let r = simulate_global_shadow(
            &[sample(0, vec![entry, blocked]), sample(1, vec![hazard])],
            &ShadowConfig::default(),
        )?;
        assert_eq!(
            r.events.iter().map(|e| e.event_type).collect::<Vec<_>>(),
            ["entry", "exit"]
        );
        assert_eq!(r.closed_positions[0].reason, "comparability_hazard");
        Ok(())
    }

    #[test]
    fn lifecycle_conserves_equity_and_skips_long_gaps() -> Result<()> {
        let mut hazard = obs("BTC", "aster", 10_000., 0.);
        hazard
            .comparability_warnings
            .push("index_oracle_diverged".into());
        let r = simulate_global_shadow(
            &[
                sample(0, vec![obs("BTC", "aster", 10_000., 20.)]),
                sample(1, vec![obs("BTC", "aster", 10_000., 10.)]),
                sample(4, vec![hazard]),
            ],
            &ShadowConfig::default(),
        )?;
        assert!(r.open_positions.is_empty());
        assert_eq!(r.closed_positions[0].reason, "comparability_hazard");
        assert_eq!(r.closed_positions[0].position.notional_usd, 10_000.);
        assert_eq!(r.skipped_gap_hours, 3.);
        assert_eq!(r.total_accrued_funding_usd, 2.);
        assert_eq!(r.total_spread_pnl_usd, 20.);
        assert_eq!(r.total_fees_slip_usd, 10.);
        assert_eq!(r.final_equity_usd, 100_012.);
        Ok(())
    }

    #[test]
    fn split_caps_and_sticky_drawdown_block_later_entries() -> Result<()> {
        let cfg = ShadowConfig {
            max_long_venue_pct: Some(100.),
            max_short_venue_pct: Some(35.),
            max_drawdown_pct: 1.,
            ..ShadowConfig::default()
        };
        let r = simulate_global_shadow(
            &[
                sample(
                    0,
                    vec![
                        obs("BTC", "aster", 90_000., 20.),
                        obs("ETH", "aster", 90_000., 20.),
                        obs("SOL", "okx_perp", 90_000., 20.),
                    ],
                ),
                sample(1, vec![obs("BTC", "aster", 90_000., 1000.)]),
                sample(
                    2,
                    vec![
                        obs("BTC", "aster", 90_000., 20.),
                        obs("NVDA", "bitget_perp", 90_000., 50.),
                    ],
                ),
            ],
            &cfg,
        )?;
        assert_eq!(r.equity_curve[0].open_notional_usd, 60_000.);
        assert_eq!(
            r.open_positions
                .iter()
                .filter(|p| p.key.short_venue == "aster")
                .map(|p| p.notional_usd)
                .sum::<f64>(),
            35_000.
        );
        assert_eq!(r.circuit_tripped_ts_ms, Some(HOUR_MS));
        assert!(r.equity_curve[2].drawdown_pct < 1. && r.equity_curve[2].circuit_tripped);
        assert_eq!(
            r.events.iter().filter(|e| e.event_type == "entry").count(),
            3
        );
        assert!(simulate_global_shadow(
            &[sample(0, vec![obs("SKHYNIX", "aster", 100., 20.)])],
            &cfg
        )
        .is_err());
        Ok(())
    }
}
