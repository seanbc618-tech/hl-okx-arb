//! Offline, risk-reducing-first portfolio rebalance planning.

use super::{risk::has_hard_comparability_hazard, venues::VENUES, GlobalVenueId};
use crate::{
    config::Config,
    download::report_directory,
    paper::runtime::csv_row,
    universe::{is_banned, is_banned_from_cfg},
    venues::paths::resolve_output_dir,
};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

pub type PairKey = (String, String, String);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PositionSpec {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub notional_usd: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RebalanceAction {
    Close,
    Decrease,
    Open,
    Increase,
    Hold,
    Blocked,
}

impl RebalanceAction {
    fn label(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::Decrease => "decrease",
            Self::Open => "open",
            Self::Increase => "increase",
            Self::Hold => "hold",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RebalanceConfig {
    pub min_trade_usd: f64,
    pub max_turnover_usd: Option<f64>,
    pub extra_slip_bps: f64,
    pub allow_market_hours_warning: bool,
    pub require_live_l2: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_live_apr_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_live_breakeven_hours: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_live_exec_spread_bps: Option<f64>,
    pub export_csv: bool,
}

impl Default for RebalanceConfig {
    fn default() -> Self {
        Self {
            min_trade_usd: 500.,
            max_turnover_usd: None,
            extra_slip_bps: 4.,
            allow_market_hours_warning: false,
            require_live_l2: true,
            min_live_apr_pct: None,
            max_live_breakeven_hours: None,
            min_live_exec_spread_bps: None,
            export_csv: false,
        }
    }
}

impl RebalanceConfig {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.min_trade_usd.is_finite() && self.min_trade_usd >= 0.,
            "invalid min-trade-usd"
        );
        ensure!(
            self.extra_slip_bps.is_finite() && self.extra_slip_bps >= 0.,
            "invalid extra-slip-bps"
        );
        ensure!(
            self.max_turnover_usd
                .is_none_or(|v| v.is_finite() && v > 0.),
            "invalid max-turnover-usd"
        );
        ensure!(
            self.min_live_apr_pct.is_none_or(f64::is_finite),
            "invalid min-live-apr-pct"
        );
        ensure!(
            self.max_live_breakeven_hours
                .is_none_or(|v| v.is_finite() && v > 0.),
            "invalid max-live-breakeven-hours"
        );
        ensure!(
            self.min_live_exec_spread_bps.is_none_or(f64::is_finite),
            "invalid min-live-exec-spread-bps"
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct LiveGate {
    pub l2_verified: bool,
    pub min_depth_usd: Option<f64>,
    pub has_hard_hazard: bool,
    pub market_hours_warning: bool,
    pub round_trip_fee_bps: Option<f64>,
    pub indicative_funding_apr_pct: Option<f64>,
    pub l2_exec_spread_bps: Option<f64>,
    pub l2_fee_breakeven_hours: Option<f64>,
}

impl LiveGate {
    fn merge(&mut self, other: &Self) {
        self.l2_verified &= other.l2_verified;
        self.min_depth_usd = self
            .min_depth_usd
            .zip(other.min_depth_usd)
            .map(|(a, b)| a.min(b));
        self.indicative_funding_apr_pct = self
            .indicative_funding_apr_pct
            .zip(other.indicative_funding_apr_pct)
            .filter(|(a, b)| a.is_finite() && b.is_finite())
            .map(|(a, b)| a.min(b));
        self.l2_fee_breakeven_hours = self
            .l2_fee_breakeven_hours
            .zip(other.l2_fee_breakeven_hours)
            .filter(|(a, b)| a.is_finite() && b.is_finite())
            .map(|(a, b)| a.max(b));
        self.l2_exec_spread_bps = self
            .l2_exec_spread_bps
            .zip(other.l2_exec_spread_bps)
            .filter(|(a, b)| a.is_finite() && b.is_finite())
            .map(|(a, b)| a.min(b));
        self.has_hard_hazard |= other.has_hard_hazard;
        self.market_hours_warning |= other.market_hours_warning;
        self.round_trip_fee_bps = match (self.round_trip_fee_bps, other.round_trip_fee_bps) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
    }
}

#[derive(Debug, Serialize)]
pub struct RebalanceInstruction {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub action: RebalanceAction,
    pub current_usd: f64,
    pub target_usd: f64,
    pub raw_delta_usd: f64,
    pub planned_delta_usd: f64,
    pub post_notional_usd: f64,
    pub one_way_cost_bps: f64,
    pub estimated_cost_usd: f64,
    pub reasons: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct RebalanceReport {
    pub report_dir: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub config: RebalanceConfig,
    pub live_gates_supplied: bool,
    pub total_turnover_usd: f64,
    pub planned_post_notional_usd: f64,
    pub total_estimated_cost_usd: f64,
    pub instructions: Vec<RebalanceInstruction>,
}

pub(super) fn key(asset: &str, long: &str, short: &str) -> Result<PairKey> {
    let asset = asset.trim().to_ascii_uppercase();
    let long = long.trim().to_ascii_lowercase();
    let short = short.trim().to_ascii_lowercase();
    ensure!(
        !asset.is_empty()
            && asset
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "invalid canonical asset {asset:?}"
    );
    ensure!(
        !is_banned(&asset, None, None)
            && !(asset.starts_with("CSOP")
                && ["2L", "2S"].iter().any(|suffix| asset
                    .strip_prefix("CSOP")
                    .and_then(|s| s.strip_suffix(suffix))
                    .is_some_and(|s| is_banned(s, None, None)))),
        "blacklisted canonical asset {asset}"
    );
    for venue in [&long, &short] {
        ensure!(
            !venue.is_empty()
                && venue
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "invalid venue {venue:?}"
        );
    }
    Ok((asset, long, short))
}

pub(super) fn positions(input: &[PositionSpec]) -> Result<BTreeMap<PairKey, f64>> {
    let mut result = BTreeMap::new();
    for p in input {
        let key = key(&p.canonical_asset, &p.long_venue, &p.short_venue)?;
        ensure!(
            p.notional_usd.is_finite() && p.notional_usd >= 0.,
            "invalid position notional"
        );
        ensure!(
            p.notional_usd == 0. || key.1 != key.2,
            "positive position requires distinct venues"
        );
        ensure!(
            result.insert(key, p.notional_usd).is_none(),
            "duplicate position key"
        );
    }
    Ok(result)
}

fn fee(venue: &str) -> Option<f64> {
    VENUES
        .iter()
        .copied()
        .find(|id| {
            id.as_str() == venue || (*id == GlobalVenueId::HlHip3 && venue.starts_with("hl_hip3_"))
        })
        .map(GlobalVenueId::default_taker_fee_bps)
}

fn blockers(gate: Option<&LiveGate>, delta: f64, cfg: &RebalanceConfig) -> Vec<&'static str> {
    let apr_blocked = cfg.min_live_apr_pct.is_some_and(|min| {
        gate.and_then(|g| g.indicative_funding_apr_pct)
            .is_none_or(|v| !v.is_finite() || v < min)
    });
    let breakeven_blocked = cfg.max_live_breakeven_hours.is_some_and(|max| {
        gate.and_then(|g| g.l2_fee_breakeven_hours)
            .is_none_or(|v| !v.is_finite() || v > max)
    });
    [
        (
            cfg.require_live_l2 && gate.is_none(),
            "missing_in_live_scan",
        ),
        (
            cfg.require_live_l2 && gate.is_some_and(|g| !g.l2_verified),
            "l2_not_verified",
        ),
        (
            gate.is_some_and(|g| g.has_hard_hazard),
            "comparability_hazard",
        ),
        (
            !cfg.allow_market_hours_warning && gate.is_some_and(|g| g.market_hours_warning),
            "market_hours_warning",
        ),
        (
            cfg.require_live_l2
                && gate
                    .is_some_and(|g| g.min_depth_usd.is_none_or(|d| !d.is_finite() || d < delta)),
            "insufficient_l2_depth",
        ),
        (apr_blocked, "live_apr_below_min"),
        (breakeven_blocked, "live_breakeven_above_max"),
        (
            cfg.min_live_exec_spread_bps.is_some_and(|min| {
                gate.and_then(|g| g.l2_exec_spread_bps)
                    .is_none_or(|v| !v.is_finite() || v < min)
            }),
            "live_exec_spread_below_min",
        ),
    ]
    .into_iter()
    .filter_map(|(blocked, reason)| blocked.then_some(reason))
    .collect()
}

pub fn plan_rebalance(
    current: &[PositionSpec],
    target: &[PositionSpec],
    live_gates: Option<&BTreeMap<PairKey, LiveGate>>,
    cfg: &RebalanceConfig,
) -> Result<RebalanceReport> {
    cfg.validate()?;
    let mut pairs = BTreeMap::<PairKey, (f64, f64)>::new();
    for (key, size) in positions(current)? {
        pairs.entry(key).or_default().0 = size;
    }
    for (key, size) in positions(target)? {
        ensure!(
            size == 0. || !super::model::is_spot_venue(&key.2),
            "spot short is unsupported in rebalance targets"
        );
        pairs.entry(key).or_default().1 = size;
    }
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort_by(|(ak, (ac, at)), (bk, (bc, bt))| {
        let a = at - ac;
        let b = bt - bc;
        (a >= 0.)
            .cmp(&(b >= 0.))
            .then_with(|| b.abs().total_cmp(&a.abs()))
            .then_with(|| ak.cmp(bk))
    });
    let mut turnover = 0.;
    let mut instructions = Vec::with_capacity(pairs.len());
    for (key, (current, target)) in pairs {
        let delta = target - current;
        let gate = live_gates.and_then(|g| g.get(&key));
        let mut planned = delta;
        let mut reasons = Vec::new();
        let mut blocked = false;
        if delta != 0. && target != 0. && delta.abs() < cfg.min_trade_usd {
            planned = 0.;
            reasons.push("below_min_trade_deadband");
        } else if delta > 0.
            && (live_gates.is_some()
                || cfg.min_live_apr_pct.is_some()
                || cfg.max_live_breakeven_hours.is_some()
                || cfg.min_live_exec_spread_bps.is_some())
        {
            reasons = blockers(gate, delta, cfg);
            blocked = !reasons.is_empty();
            if blocked {
                planned = 0.;
            }
        }
        if let Some(cap) = cfg.max_turnover_usd {
            let remaining = (cap - turnover).max(0.);
            if planned.abs() > remaining {
                if remaining > 0. && remaining >= cfg.min_trade_usd {
                    planned = remaining.copysign(planned);
                    reasons.push("clipped_by_max_turnover");
                } else {
                    planned = 0.;
                    reasons.push("max_turnover_exhausted");
                }
            }
        }
        let post = current + planned;
        let action = if blocked {
            RebalanceAction::Blocked
        } else if planned == 0. {
            RebalanceAction::Hold
        } else if planned < 0. && post == 0. {
            RebalanceAction::Close
        } else if planned < 0. {
            RebalanceAction::Decrease
        } else if current == 0. {
            RebalanceAction::Open
        } else {
            RebalanceAction::Increase
        };
        let long_fee = fee(&key.1);
        let short_fee = fee(&key.2);
        let fallback = gate
            .and_then(|g| g.round_trip_fee_bps)
            .filter(|v| v.is_finite() && *v >= 0.);
        let taker = match (long_fee, short_fee, fallback) {
            (Some(l), Some(s), _) => l + s,
            (_, _, Some(round_trip)) => round_trip / 2.,
            _ => long_fee.unwrap_or(5.) + short_fee.unwrap_or(5.),
        };
        let one_way_cost_bps = taker + cfg.extra_slip_bps / 2.;
        let estimated_cost_usd = planned.abs() * (one_way_cost_bps / 10_000.);
        ensure!(
            post.is_finite()
                && post >= 0.
                && one_way_cost_bps.is_finite()
                && estimated_cost_usd.is_finite(),
            "rebalance instruction exceeds numeric range"
        );
        turnover += planned.abs();
        instructions.push(RebalanceInstruction {
            canonical_asset: key.0,
            long_venue: key.1,
            short_venue: key.2,
            action,
            current_usd: current,
            target_usd: target,
            raw_delta_usd: delta,
            planned_delta_usd: planned,
            post_notional_usd: post,
            one_way_cost_bps,
            estimated_cost_usd,
            reasons,
        });
    }
    let planned_post_notional_usd: f64 = instructions.iter().map(|r| r.post_notional_usd).sum();
    let total_estimated_cost_usd: f64 = instructions.iter().map(|r| r.estimated_cost_usd).sum();
    ensure!(
        turnover.is_finite()
            && planned_post_notional_usd.is_finite()
            && total_estimated_cost_usd.is_finite(),
        "rebalance totals exceed numeric range"
    );
    ensure!(
        cfg.max_turnover_usd
            .is_none_or(|cap| turnover <= cap + 1e-6),
        "turnover exceeds cap"
    );
    Ok(RebalanceReport {
        report_dir: None,
        csv_path: None,
        orders_submitted: false,
        config: cfg.clone(),
        live_gates_supplied: live_gates.is_some(),
        total_turnover_usd: turnover,
        planned_post_notional_usd,
        total_estimated_cost_usd,
        instructions,
    })
}

mod io;
pub(super) use io::parse_live_gates;
pub use io::{load_live_gates, load_positions, run_rebalance};
#[cfg(test)]
mod tests;
