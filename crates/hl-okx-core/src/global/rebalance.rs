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

fn key(asset: &str, long: &str, short: &str) -> Result<PairKey> {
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

fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path).with_context(|| format!("read {}", path.display()))?)
        .with_context(|| format!("parse {}", path.display()))
}

pub fn load_positions(path: &Path) -> Result<Vec<PositionSpec>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Input {
        Positions(Vec<PositionSpec>),
        Portfolio { allocations: Vec<PositionSpec> },
    }
    Ok(match load(path)? {
        Input::Positions(positions)
        | Input::Portfolio {
            allocations: positions,
        } => positions,
    })
}

pub fn load_live_gates(path: &Path) -> Result<BTreeMap<PairKey, LiveGate>> {
    parse_live_gates(load(path)?).with_context(|| format!("parse {}", path.display()))
}

pub(super) fn parse_live_gates(doc: serde_json::Value) -> Result<BTreeMap<PairKey, LiveGate>> {
    #[derive(Deserialize)]
    struct Scan {
        #[serde(alias = "verified")]
        l2_verified_opportunities: Vec<Row>,
    }
    #[derive(Deserialize)]
    struct Row {
        canonical_asset: String,
        long_venue: String,
        short_venue: String,
        l2_verified: bool,
        l2_long_depth_usd: Option<f64>,
        l2_short_depth_usd: Option<f64>,
        market_hours_warning: bool,
        comparability_warnings: Vec<String>,
        round_trip_fee_bps: Option<f64>,
        indicative_funding_apr_pct: Option<f64>,
        l2_exec_spread_bps: Option<f64>,
        l2_fee_breakeven_hours: Option<f64>,
    }
    let scan: Scan = serde_json::from_value(doc)?;
    let mut gates: BTreeMap<PairKey, LiveGate> = BTreeMap::new();
    for mut row in scan.l2_verified_opportunities {
        let key = key(&row.canonical_asset, &row.long_venue, &row.short_venue)?;
        // The separate market-hours flag has its own explicit override.
        row.market_hours_warning |= row
            .comparability_warnings
            .iter()
            .any(|w| w == "rwa_market_hours");
        row.comparability_warnings
            .retain(|w| w != "rwa_market_hours");
        let gate = LiveGate {
            l2_verified: row.l2_verified,
            min_depth_usd: row
                .l2_long_depth_usd
                .zip(row.l2_short_depth_usd)
                .map(|(a, b)| a.min(b)),
            has_hard_hazard: has_hard_comparability_hazard(&row.comparability_warnings),
            market_hours_warning: row.market_hours_warning,
            round_trip_fee_bps: row.round_trip_fee_bps,
            indicative_funding_apr_pct: row.indicative_funding_apr_pct,
            l2_exec_spread_bps: row.l2_exec_spread_bps,
            l2_fee_breakeven_hours: row.l2_fee_breakeven_hours,
        };
        gates
            .entry(key)
            .and_modify(|prior| prior.merge(&gate))
            .or_insert(gate);
    }
    Ok(gates)
}

pub fn run_rebalance(
    config: &Config,
    target: &Path,
    current: Option<&Path>,
    scan: Option<&Path>,
    cfg: &RebalanceConfig,
    reports_dir: Option<&Path>,
) -> Result<RebalanceReport> {
    cfg.validate()?;
    ensure!(
        !cfg.export_csv || reports_dir.is_some(),
        "--export-csv requires --reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let target = load_positions(target)?;
    let current = current.map(load_positions).transpose()?.unwrap_or_default();
    for p in current.iter().chain(&target) {
        ensure!(
            !is_banned_from_cfg(&p.canonical_asset, config),
            "blacklisted canonical asset {}",
            p.canonical_asset
        );
    }
    let gates = scan.map(load_live_gates).transpose()?;
    let mut report = plan_rebalance(&current, &target, gates.as_ref(), cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        let md = report.markdown()?;
        let headers = [
            "canonical_asset",
            "long_venue",
            "short_venue",
            "action",
            "current_usd",
            "target_usd",
            "raw_delta_usd",
            "planned_delta_usd",
            "post_notional_usd",
            "one_way_cost_bps",
            "estimated_cost_usd",
            "reasons",
        ];
        let mut csv = csv_row(headers.map(str::to_owned));
        csv.push_str("\r\n");
        for r in &report.instructions {
            if cfg.export_csv {
                csv.push_str(&csv_row([
                    r.canonical_asset.clone(),
                    r.long_venue.clone(),
                    r.short_venue.clone(),
                    r.action.label().to_owned(),
                    r.current_usd.to_string(),
                    r.target_usd.to_string(),
                    r.raw_delta_usd.to_string(),
                    r.planned_delta_usd.to_string(),
                    r.post_notional_usd.to_string(),
                    r.one_way_cost_bps.to_string(),
                    r.estimated_cost_usd.to_string(),
                    r.reasons.join(", "),
                ]));
                csv.push_str("\r\n");
            }
        }
        if cfg.export_csv {
            let path = dir.join("global_rebalance_plan.csv");
            fs::write(&path, csv)?;
            report.csv_path = Some(path);
        }
        fs::write(dir.join("global_rebalance_plan.md"), md)?;
        fs::write(
            dir.join("global_rebalance_plan.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
    }
    Ok(report)
}

impl RebalanceReport {
    pub(super) fn markdown(&self) -> Result<String> {
        let mut md = format!("# Offline rebalance plan\n\nTurnover ${:.2} · Estimated one-way costs ${:.2}\n\n| Asset | Long | Short | Action | Current USD | Target USD | Delta USD | Post USD | Cost USD | Reasons |\n|---|---|---|---|---:|---:|---:|---:|---:|---|\n", self.total_turnover_usd, self.total_estimated_cost_usd);
        for r in &self.instructions {
            writeln!(
                md,
                "| {} | {} | {} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {} |",
                r.canonical_asset,
                r.long_venue,
                r.short_venue,
                r.action.label(),
                r.current_usd,
                r.target_usd,
                r.planned_delta_usd,
                r.post_notional_usd,
                r.estimated_cost_usd,
                r.reasons.join(", ")
            )?;
        }
        Ok(md)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(asset: &str, usd: f64) -> PositionSpec {
        PositionSpec {
            canonical_asset: asset.into(),
            long_venue: " OKX_PERP ".into(),
            short_venue: "lighter".into(),
            notional_usd: usd,
        }
    }

    #[test]
    fn spot_short_target_rejected_but_existing_short_can_close() -> Result<()> {
        let p = PositionSpec {
            canonical_asset: "BTC".into(),
            long_venue: "hl_perp".into(),
            short_venue: "bingx_spot".into(),
            notional_usd: 10_000.,
        };
        let cfg = RebalanceConfig::default();
        assert!(plan_rebalance(&[], std::slice::from_ref(&p), None, &cfg).is_err());
        let report = plan_rebalance(&[p], &[], None, &cfg)?;
        assert_eq!(report.instructions[0].action, RebalanceAction::Close);
        Ok(())
    }

    #[test]
    fn live_carry_gates_only_block_increased_risk() -> Result<()> {
        let current = [pos("NVDA", 1000.)];
        let target = [pos("ETH", 1000.), pos("BTC", 1000.)];
        let gate = LiveGate {
            l2_verified: true,
            min_depth_usd: Some(2000.),
            has_hard_hazard: false,
            market_hours_warning: false,
            round_trip_fee_bps: None,
            indicative_funding_apr_pct: Some(-9.21),
            l2_exec_spread_bps: Some(2.),
            l2_fee_breakeven_hours: Some(24.),
        };
        let gates = BTreeMap::from([
            (key("NVDA", "okx_perp", "lighter")?, gate.clone()),
            (key("BTC", "okx_perp", "lighter")?, gate.clone()),
            (
                key("ETH", "okx_perp", "lighter")?,
                LiveGate {
                    indicative_funding_apr_pct: Some(5.),
                    l2_exec_spread_bps: Some(-50.),
                    l2_fee_breakeven_hours: Some(240.),
                    ..gate
                },
            ),
        ]);
        let cfg = RebalanceConfig {
            min_live_apr_pct: Some(2.),
            max_live_breakeven_hours: Some(168.),
            ..Default::default()
        };
        let r = plan_rebalance(&current, &target, Some(&gates), &cfg)?;
        assert_eq!(r.instructions[0].action, RebalanceAction::Close);
        assert_eq!(r.instructions[1].reasons, ["live_apr_below_min"]);
        assert_eq!(r.instructions[2].reasons, ["live_breakeven_above_max"]);
        assert_eq!(
            plan_rebalance(&[], &target, None, &cfg)?.instructions[0].action,
            RebalanceAction::Blocked
        );
        Ok(())
    }
    #[test]
    fn entry_spread_gate_blocks_only_risk_increases() -> Result<()> {
        let cfg = RebalanceConfig {
            min_live_exec_spread_bps: Some(-2.),
            ..Default::default()
        };
        for (spread, expected) in [
            (Some(-50.), RebalanceAction::Blocked),
            (None, RebalanceAction::Blocked),
            (Some(-2.), RebalanceAction::Open),
            (Some(0.), RebalanceAction::Open),
        ] {
            let gates = BTreeMap::from([(
                key("BTC", "okx_perp", "lighter")?,
                LiveGate {
                    l2_verified: true,
                    min_depth_usd: Some(5000.),
                    has_hard_hazard: false,
                    market_hours_warning: false,
                    round_trip_fee_bps: None,
                    indicative_funding_apr_pct: None,
                    l2_fee_breakeven_hours: None,
                    l2_exec_spread_bps: spread,
                },
            )]);
            let report = plan_rebalance(&[], &[pos("BTC", 2000.)], Some(&gates), &cfg)?;
            assert_eq!(report.instructions[0].action, expected);
            if expected == RebalanceAction::Blocked {
                assert_eq!(
                    report.instructions[0].reasons,
                    ["live_exec_spread_below_min"]
                );
                assert_eq!(report.total_turnover_usd, 0.);
                assert_eq!(report.total_estimated_cost_usd, 0.);
            }
            for (target, action) in [
                (0., RebalanceAction::Close),
                (1000., RebalanceAction::Decrease),
            ] {
                assert_eq!(
                    plan_rebalance(
                        &[pos("BTC", 2000.)],
                        &[pos("BTC", target)],
                        Some(&gates),
                        &cfg
                    )?
                    .instructions[0]
                        .action,
                    action
                );
            }
        }
        let report = plan_rebalance(&[], &[pos("BTC", 2000.)], None, &cfg)?;
        assert!(report.instructions[0]
            .reasons
            .contains(&"live_exec_spread_below_min"));
        Ok(())
    }

    #[test]
    fn duplicate_scan_rows_merge_conservatively_in_either_order() {
        let good = LiveGate {
            l2_verified: true,
            min_depth_usd: Some(25_000.),
            has_hard_hazard: false,
            market_hours_warning: false,
            round_trip_fee_bps: Some(10.),
            indicative_funding_apr_pct: Some(5.),
            l2_exec_spread_bps: Some(2.),
            l2_fee_breakeven_hours: Some(24.),
        };
        let risky = LiveGate {
            l2_verified: false,
            min_depth_usd: Some(5_000.),
            has_hard_hazard: true,
            market_hours_warning: true,
            round_trip_fee_bps: Some(18.),
            indicative_funding_apr_pct: Some(-9.21),
            l2_exec_spread_bps: Some(-50.),
            l2_fee_breakeven_hours: Some(240.),
        };
        for (mut first, second) in [(good.clone(), risky.clone()), (risky, good)] {
            first.merge(&second);
            assert!(!first.l2_verified && first.has_hard_hazard && first.market_hours_warning);
            assert_eq!(first.min_depth_usd, Some(5_000.));
            assert_eq!(first.round_trip_fee_bps, Some(18.));
            assert_eq!(first.indicative_funding_apr_pct, Some(-9.21));
            assert_eq!(first.l2_fee_breakeven_hours, Some(240.));
            assert_eq!(first.l2_exec_spread_bps, Some(-50.));
            first.merge(&LiveGate {
                min_depth_usd: None,
                indicative_funding_apr_pct: None,
                l2_exec_spread_bps: None,
                l2_fee_breakeven_hours: None,
                ..second
            });
            assert_eq!(first.min_depth_usd, None);
            assert_eq!(first.indicative_funding_apr_pct, None);
            assert_eq!(first.l2_fee_breakeven_hours, None);
            assert_eq!(first.l2_exec_spread_bps, None);
        }
    }

    #[test]
    fn prioritizes_reductions_and_preserves_exact_costs() -> Result<()> {
        let cfg = RebalanceConfig {
            max_turnover_usd: Some(900.),
            ..Default::default()
        };
        let current = [pos("btc", 300.), pos("ETH", 800.)];
        let target = [pos("eth", 600.), pos("SOL", 1000.)];
        let report = plan_rebalance(&current, &target, None, &cfg)?;
        let rows = &report.instructions;
        assert_eq!(rows[0].action, RebalanceAction::Close);
        assert_eq!(rows[1].reasons, ["below_min_trade_deadband"]);
        assert_eq!(rows[2].action, RebalanceAction::Open);
        assert_eq!(rows[2].planned_delta_usd, 600.);
        assert_eq!(rows[2].reasons, ["clipped_by_max_turnover"]);
        assert_eq!(report.total_turnover_usd, 900.);
        assert_eq!(report.planned_post_notional_usd, 1400.);
        assert!((report.total_estimated_cost_usd - 0.63).abs() < 1e-12);
        let partial = plan_rebalance(&[pos("BTC", 1000.)], &[], None, &cfg)?;
        assert_eq!(partial.instructions[0].action, RebalanceAction::Decrease);
        assert_eq!(partial.instructions[0].post_notional_usd, 100.);
        Ok(())
    }

    #[test]
    fn live_gates_block_only_new_risk() -> Result<()> {
        let current = [pos("BTC", 50.)];
        let target = [pos("ETH", 1000.), pos("SOL", 1000.)];
        let gate = LiveGate {
            l2_verified: false,
            min_depth_usd: Some(900.),
            has_hard_hazard: true,
            market_hours_warning: true,
            round_trip_fee_bps: None,
            indicative_funding_apr_pct: None,
            l2_exec_spread_bps: None,
            l2_fee_breakeven_hours: None,
        };
        let gates = BTreeMap::from([
            (key("btc", "okx_perp", "lighter")?, gate.clone()),
            (key("eth", "okx_perp", "lighter")?, gate),
        ]);
        let cfg = RebalanceConfig::default();
        let report = plan_rebalance(&current, &target, Some(&gates), &cfg)?;
        let rows = &report.instructions;
        assert_eq!(rows[0].action, RebalanceAction::Close);
        assert_eq!(rows[1].action, RebalanceAction::Blocked);
        assert_eq!(
            rows[1].reasons,
            [
                "l2_not_verified",
                "comparability_hazard",
                "market_hours_warning",
                "insufficient_l2_depth"
            ]
        );
        assert_eq!(rows[2].reasons, ["missing_in_live_scan"]);
        assert!(plan_rebalance(&[], &[pos("SKHYNIX", 0.)], None, &cfg).is_err());
        assert!(plan_rebalance(&[], &[pos("eth", 1.), pos("ETH", 2.)], None, &cfg).is_err());
        assert!(plan_rebalance(&[], &[pos("eth", f64::NAN)], None, &cfg).is_err());
        Ok(())
    }
}
