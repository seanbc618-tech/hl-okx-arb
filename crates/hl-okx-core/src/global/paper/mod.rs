//! Pure paper execution and accounting using observed public L2 prices.
mod engine;
mod ledger;

use super::preflight::PreflightReport;
use anyhow::{ensure, Result};
pub use engine::GlobalPaperEngine;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GlobalPaperConfig {
    pub capital_usd: f64,
    pub max_long_venue_pct: f64,
    pub max_short_venue_pct: f64,
    pub max_per_asset_pct: f64,
    pub max_quote_mismatch_pct: f64,
    pub min_live_apr_pct: f64,
    pub min_live_exec_spread_bps: f64,
    pub exit_live_apr_pct: f64,
    pub max_hold_dd_bps: f64,
    pub soft_drawdown_pct: f64,
    pub hard_drawdown_pct: f64,
    pub max_funding_gap_secs: u64,
    pub extra_slip_bps: f64,
}

impl Default for GlobalPaperConfig {
    fn default() -> Self {
        Self {
            capital_usd: 100_000.,
            max_long_venue_pct: 35.,
            max_short_venue_pct: 25.,
            max_per_asset_pct: 25.,
            max_quote_mismatch_pct: 80.,
            min_live_apr_pct: 2.,
            min_live_exec_spread_bps: -3.,
            exit_live_apr_pct: -2.,
            max_hold_dd_bps: 80.,
            soft_drawdown_pct: 5.,
            hard_drawdown_pct: 8.,
            max_funding_gap_secs: 1800,
            extra_slip_bps: 2.,
        }
    }
}

impl GlobalPaperConfig {
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("capital", self.capital_usd),
            ("position drawdown", self.max_hold_dd_bps),
        ] {
            ensure!(value.is_finite() && value > 0., "invalid {name}");
        }
        for (name, value) in [
            ("long cap", self.max_long_venue_pct),
            ("short cap", self.max_short_venue_pct),
            ("asset cap", self.max_per_asset_pct),
        ] {
            ensure!(value > 0. && value <= 100., "invalid {name}");
        }
        ensure!(
            (0. ..=100.).contains(&self.max_quote_mismatch_pct),
            "invalid quote mismatch cap"
        );
        ensure!(
            self.min_live_apr_pct.is_finite()
                && self.exit_live_apr_pct.is_finite()
                && self.exit_live_apr_pct <= self.min_live_apr_pct
                && self.min_live_exec_spread_bps.is_finite(),
            "invalid entry or exit thresholds"
        );
        ensure!(
            self.soft_drawdown_pct > 0.
                && self.soft_drawdown_pct < self.hard_drawdown_pct
                && self.hard_drawdown_pct < 100.,
            "invalid circuit thresholds"
        );
        ensure!(
            self.max_funding_gap_secs > 0
                && self.extra_slip_bps.is_finite()
                && self.extra_slip_bps >= 0.,
            "invalid gap or slippage"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaperTarget {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub target_notional_usd: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaperLegObservation {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub ready: bool,
    pub l2_verified: bool,
    pub long_entry_vwap: Option<f64>,
    pub short_entry_vwap: Option<f64>,
    pub long_exit_vwap: Option<f64>,
    pub short_exit_vwap: Option<f64>,
    pub live_exec_spread_bps: Option<f64>,
    pub live_funding_apr_pct: Option<f64>,
    pub long_fee_bps: Option<f64>,
    pub short_fee_bps: Option<f64>,
    pub warnings: Vec<String>,
    pub issues: Vec<String>,
}

/// Preserve missing observations as missing, including reverse-side fills.
pub fn observations_from_preflight(report: &PreflightReport) -> Vec<PaperLegObservation> {
    let verified: BTreeMap<_, _> = report
        .l2_verified_opportunities
        .iter()
        .map(|v| {
            let op = &v.opportunity;
            (
                (
                    op.canonical_asset.as_str(),
                    op.long_venue.as_str(),
                    op.short_venue.as_str(),
                ),
                v,
            )
        })
        .collect();
    report
        .target_checks
        .iter()
        .map(|r| {
            let v = verified.get(&(
                r.canonical_asset.as_str(),
                r.long_venue.as_str(),
                r.short_venue.as_str(),
            ));
            PaperLegObservation {
                canonical_asset: r.canonical_asset.clone(),
                long_venue: r.long_venue.clone(),
                short_venue: r.short_venue.clone(),
                ready: r.ready && !report.orders_submitted,
                l2_verified: r.l2_verified,
                long_entry_vwap: v.and_then(|v| v.l2_long_vwap),
                short_entry_vwap: v.and_then(|v| v.l2_short_vwap),
                long_exit_vwap: r.long_exit_vwap,
                short_exit_vwap: r.short_exit_vwap,
                live_exec_spread_bps: r.l2_exec_spread_bps,
                live_funding_apr_pct: r.indicative_funding_apr_pct,
                long_fee_bps: v.and_then(|v| v.opportunity.long_leg.taker_bps),
                short_fee_bps: v.and_then(|v| v.opportunity.short_leg.taker_bps),
                warnings: r.comparability_warnings.clone(),
                issues: r
                    .issues
                    .iter()
                    .chain(&r.funding_warnings)
                    .cloned()
                    .collect(),
            }
        })
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GlobalPaperPosition {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    #[serde(with = "ledger::decimal")]
    pub notional_usd: f64,
    pub entry_ts_ms: i64,
    #[serde(with = "ledger::decimal")]
    pub entry_long_price: f64,
    #[serde(with = "ledger::decimal")]
    pub entry_short_price: f64,
    pub last_mark_ts_ms: i64,
    #[serde(with = "ledger::decimal")]
    pub last_long_exit_price: f64,
    #[serde(with = "ledger::decimal")]
    pub last_short_exit_price: f64,
    #[serde(with = "ledger::decimal")]
    pub unrealized_spread_pnl_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub accrued_funding_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub entry_fees_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub peak_unrealized_pnl_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub current_dd_bps: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GlobalPaperState {
    pub schema_version: u32,
    pub orders_submitted: bool,
    #[serde(with = "ledger::decimal")]
    pub initial_capital_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub realized_spread_pnl_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub realized_funding_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub total_fees_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub unrealized_spread_pnl_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub equity_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub high_water_mark_usd: f64,
    #[serde(with = "ledger::decimal")]
    pub drawdown_pct: f64,
    #[serde(with = "ledger::decimal")]
    pub max_drawdown_pct: f64,
    pub soft_circuit: bool,
    pub hard_circuit: bool,
    pub hard_circuit_reason: Option<String>,
    pub last_ts_ms: Option<i64>,
    pub poll_count: u64,
    pub positions: BTreeMap<String, GlobalPaperPosition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaperActionKind {
    Open,
    Increase,
    Reduce,
    Close,
    FundingAccrual,
    SoftCircuit,
    HardCircuit,
    Blocked,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GlobalPaperEvent {
    pub ts_ms: i64,
    pub kind: PaperActionKind,
    pub pair_key: Option<String>,
    pub notional_delta_usd: f64,
    pub pnl_usd: f64,
    pub fee_usd: f64,
    pub reason: String,
    pub equity_usd: f64,
    pub orders_submitted: bool,
}

#[cfg(test)]
mod tests;

pub mod report;
pub mod runtime;
mod storage;
