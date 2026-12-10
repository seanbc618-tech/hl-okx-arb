//! Public global persistence monitoring and offline replay of sample logs.

use super::{
    scan::{run_global_scan, GlobalScanConfig, GlobalScanReport},
    scoring::{L2Verification, OpportunityKind},
    AssetClass,
};
use crate::{
    download::report_directory,
    paper::runtime::{install_stop_handlers, stop_requested},
    stats::SummaryStats,
    timeutil::{bjt, HOUR_MS},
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
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Debug, Deserialize, Serialize)]
pub struct GlobalWatchSample {
    pub ts_ms: i64,
    pub ok: bool,
    pub error: Option<String>,
    pub venues_ok: usize,
    pub venues_total: usize,
    pub verified: Vec<GlobalWatchObservation>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct GlobalWatchObservation {
    pub canonical_asset: String,
    pub asset_class: AssetClass,
    pub kind: OpportunityKind,
    pub long_venue: String,
    pub short_venue: String,
    pub l2_verified: bool,
    pub l2_exec_spread_bps: Option<f64>,
    pub round_trip_fee_bps: Option<f64>,
    pub l2_net_spread_bps: Option<f64>,
    pub l2_long_depth_usd: Option<f64>,
    pub l2_short_depth_usd: Option<f64>,
    pub funding_edge_per_hour_bps: Option<f64>,
    pub indicative_funding_apr_pct: Option<f64>,
    pub market_hours_warning: bool,
    #[serde(default)]
    pub comparability_warnings: Vec<String>,
    pub index_divergence_bps: Option<f64>,
    pub fee_breakeven_hours: Option<f64>,
    pub l2_fee_breakeven_hours: Option<f64>,
}

impl From<L2Verification> for GlobalWatchObservation {
    fn from(value: L2Verification) -> Self {
        let o = value.opportunity;
        Self {
            canonical_asset: o.canonical_asset,
            asset_class: o.asset_class,
            kind: o.kind,
            long_venue: o.long_venue,
            short_venue: o.short_venue,
            l2_verified: value.l2_verified,
            l2_exec_spread_bps: value.l2_exec_spread_bps,
            round_trip_fee_bps: o.round_trip_fee_bps,
            l2_net_spread_bps: value.l2_net_spread_bps,
            l2_long_depth_usd: value.l2_long_depth_usd,
            l2_short_depth_usd: value.l2_short_depth_usd,
            funding_edge_per_hour_bps: o.funding_edge_per_hour_bps,
            indicative_funding_apr_pct: o.indicative_funding_apr_pct,
            market_hours_warning: o.market_hours_warning,
            comparability_warnings: o.comparability_warnings,
            index_divergence_bps: o.index_divergence_bps,
            fee_breakeven_hours: o.fee_breakeven_hours,
            l2_fee_breakeven_hours: value.l2_fee_breakeven_hours,
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct OpportunityKey {
    pub canonical_asset: String,
    pub kind: OpportunityKind,
    pub long_venue: String,
    pub short_venue: String,
}
impl From<&GlobalWatchObservation> for OpportunityKey {
    fn from(o: &GlobalWatchObservation) -> Self {
        Self {
            canonical_asset: o.canonical_asset.to_ascii_uppercase(),
            kind: o.kind,
            long_venue: o.long_venue.clone(),
            short_venue: o.short_venue.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct GlobalWatchOpportunity {
    #[serde(flatten)]
    pub key: OpportunityKey,
    pub asset_class: AssetClass,
    pub samples_seen: usize,
    pub l2_verified_samples: usize,
    pub positive_net_spread_samples: usize,
    pub positive_funding_samples: usize,
    pub episodes: usize,
    pub longest_positive_streak_samples: usize,
    pub longest_positive_streak_seconds: f64,
    pub l2_net_spread_bps: SummaryStats,
    pub funding_edge_per_hour_bps: SummaryStats,
    pub min_long_depth_usd: Option<f64>,
    pub min_short_depth_usd: Option<f64>,
    pub comparability_warnings: BTreeSet<String>,
    pub max_index_divergence_bps: Option<f64>,
    pub l2_fee_breakeven_hours: SummaryStats,
}
struct OpportunityState {
    row: GlobalWatchOpportunity,
    net: Vec<f64>,
    funding: Vec<f64>,
    breakeven: Vec<f64>,
    last_positive: Option<(usize, usize)>,
    streak_samples: usize,
    streak_start: i64,
}

impl OpportunityState {
    fn new(key: OpportunityKey, asset_class: AssetClass) -> Self {
        Self {
            row: GlobalWatchOpportunity {
                key,
                asset_class,
                samples_seen: 0,
                l2_verified_samples: 0,
                positive_net_spread_samples: 0,
                positive_funding_samples: 0,
                episodes: 0,
                longest_positive_streak_samples: 0,
                longest_positive_streak_seconds: 0.,
                l2_net_spread_bps: SummaryStats::default(),
                funding_edge_per_hour_bps: SummaryStats::default(),
                min_long_depth_usd: None,
                min_short_depth_usd: None,
                comparability_warnings: BTreeSet::new(),
                max_index_divergence_bps: None,
                l2_fee_breakeven_hours: SummaryStats::default(),
            },
            net: vec![],
            funding: vec![],
            breakeven: vec![],
            last_positive: None,
            streak_samples: 0,
            streak_start: 0,
        }
    }

    fn observe(
        &mut self,
        sample: &GlobalWatchSample,
        o: &GlobalWatchObservation,
        session: usize,
        poll: usize,
    ) {
        self.row.samples_seen += 1;
        let minimum = |old: Option<f64>, new: Option<f64>| {
            new.filter(|n| n.is_finite() && *n >= 0.)
                .map_or(old, |new| Some(old.map_or(new, |old| old.min(new))))
        };
        self.row.min_long_depth_usd = minimum(self.row.min_long_depth_usd, o.l2_long_depth_usd);
        self.row.min_short_depth_usd = minimum(self.row.min_short_depth_usd, o.l2_short_depth_usd);
        self.row.l2_verified_samples += usize::from(o.l2_verified);
        self.net.extend(o.l2_net_spread_bps);
        self.funding.extend(o.funding_edge_per_hour_bps);
        self.row
            .comparability_warnings
            .extend(o.comparability_warnings.iter().cloned());
        if let Some(divergence) = o
            .index_divergence_bps
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            self.row.max_index_divergence_bps = Some(
                self.row
                    .max_index_divergence_bps
                    .map_or(divergence, |old| old.max(divergence)),
            );
        }
        if o.l2_verified {
            self.breakeven.extend(o.l2_fee_breakeven_hours.or_else(|| {
                super::risk::fee_breakeven_hours(o.l2_net_spread_bps, o.funding_edge_per_hour_bps)
            }));
        }
        self.row.positive_funding_samples +=
            usize::from(o.l2_verified && positive(o.funding_edge_per_hour_bps));
        if !(o.l2_verified && positive(o.l2_net_spread_bps)) {
            return;
        }
        self.row.positive_net_spread_samples += 1;
        if self.last_positive != Some((session, poll - 1)) {
            self.row.episodes += 1;
            self.streak_start = sample.ts_ms;
            self.streak_samples = 0;
        }
        self.last_positive = Some((session, poll));
        self.streak_samples += 1;
        self.row.longest_positive_streak_samples = self
            .row
            .longest_positive_streak_samples
            .max(self.streak_samples);
        self.row.longest_positive_streak_seconds = self
            .row
            .longest_positive_streak_seconds
            .max(seconds(self.streak_start, sample.ts_ms));
    }
}

fn positive(value: Option<f64>) -> bool {
    value.is_some_and(|n| n.is_finite() && n > 0.)
}
fn seconds(start: i64, end: i64) -> f64 {
    (i128::from(end) - i128::from(start)) as f64 / 1000.
}
fn beijing(ts: DateTime<Utc>) -> String {
    ts.with_timezone(&bjt())
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

#[derive(Default, Serialize)]
struct Bucket {
    samples_total: usize,
    samples_ok: usize,
    samples_failed: usize,
    positive_net_observations: usize,
    best_opportunity: Option<OpportunityKey>,
    max_net_spread_bps: Option<f64>,
}
impl Bucket {
    fn record(&mut self, ok: bool) {
        self.samples_total += 1;
        self.samples_ok += usize::from(ok);
        self.samples_failed += usize::from(!ok);
    }

    fn observe(&mut self, key: &OpportunityKey, observation: &GlobalWatchObservation) {
        if !observation.l2_verified {
            return;
        }
        if let Some(net) = observation.l2_net_spread_bps.filter(|n| n.is_finite()) {
            self.positive_net_observations += usize::from(net > 0.);
            if self.max_net_spread_bps.is_none_or(|best| {
                net > best
                    || (net == best
                        && self
                            .best_opportunity
                            .as_ref()
                            .is_some_and(|best| key < best))
            }) {
                self.max_net_spread_bps = Some(net);
                self.best_opportunity = Some(key.clone());
            }
        }
    }
}

#[derive(Default)]
struct Session {
    path: PathBuf,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    gap: Option<f64>,
    bucket: Bucket,
}
#[derive(Serialize)]
pub struct GlobalWatchSession {
    path: PathBuf,
    start_ts_ms: Option<i64>,
    end_ts_ms: Option<i64>,
    start_bjt: Option<String>,
    end_bjt: Option<String>,
    duration_seconds: Option<f64>,
    max_gap_seconds: Option<f64>,
    #[serde(flatten)]
    bucket: Bucket,
}
impl From<Session> for GlobalWatchSession {
    fn from(s: Session) -> Self {
        let start_ts_ms = s.start.map(|ts| ts.timestamp_millis());
        let end_ts_ms = s.end.map(|ts| ts.timestamp_millis());
        Self {
            path: s.path,
            start_ts_ms,
            end_ts_ms,
            start_bjt: s.start.map(beijing),
            end_bjt: s.end.map(beijing),
            duration_seconds: start_ts_ms
                .zip(end_ts_ms)
                .map(|(start, end)| seconds(start, end)),
            max_gap_seconds: s.gap,
            bucket: s.bucket,
        }
    }
}
#[derive(Serialize)]
pub struct GlobalWatchHour {
    hour_start_ts_ms: i64,
    utc_hour: String,
    bjt_hour: String,
    #[serde(flatten)]
    bucket: Bucket,
}

/// Pure accumulator shared by online monitoring and offline reports.
#[derive(Default)]
pub struct GlobalWatchAggregator {
    opportunities: BTreeMap<OpportunityKey, OpportunityState>,
    sessions: Vec<Session>,
    hourly: BTreeMap<DateTime<Utc>, Bucket>,
    total: usize,
    ok: usize,
}
impl GlobalWatchAggregator {
    pub fn begin_session(&mut self, path: PathBuf) {
        self.sessions.push(Session {
            path,
            ..Session::default()
        });
    }

    pub fn observe(&mut self, cfg: &Config, sample: &GlobalWatchSample) -> Result<()> {
        let session_number = self.sessions.len();
        let session = self
            .sessions
            .last_mut()
            .context("start a session before observing samples")?;
        let ts = DateTime::<Utc>::from_timestamp_millis(sample.ts_ms)
            .context("invalid sample timestamp")?;
        ensure!(
            session.end.is_none_or(|end| ts > end),
            "non-increasing timestamp"
        );
        ensure!(
            sample.venues_ok <= sample.venues_total,
            "invalid healthy venue count"
        );
        ensure!(
            sample.ok || sample.verified.is_empty(),
            "failed sample contains observations"
        );
        let hour = sample
            .ts_ms
            .div_euclid(HOUR_MS)
            .checked_mul(HOUR_MS)
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .context("invalid sample hour")?;
        let mut observations = BTreeMap::<OpportunityKey, &GlobalWatchObservation>::new();
        for o in &sample.verified {
            if is_banned(&o.canonical_asset, None, None)
                || is_banned_from_cfg(&o.canonical_asset, cfg)
            {
                continue;
            }
            ensure!(
                !o.canonical_asset.trim().is_empty()
                    && !o.long_venue.trim().is_empty()
                    && !o.short_venue.trim().is_empty()
                    && o.long_venue != o.short_venue,
                "invalid opportunity identity"
            );
            // Multiple contracts can share one canonical pair. Count at most one observation per poll.
            let key = OpportunityKey::from(o);
            let prefer = |new: &GlobalWatchObservation, old: &GlobalWatchObservation| {
                (new.l2_verified, new.l2_net_spread_bps) > (old.l2_verified, old.l2_net_spread_bps)
            };
            observations
                .entry(key)
                .and_modify(|old| {
                    if prefer(o, old) {
                        *old = o;
                    }
                })
                .or_insert(o);
        }
        if let Some(last) = session.end {
            let gap = seconds(last.timestamp_millis(), sample.ts_ms);
            session.gap = Some(session.gap.map_or(gap, |previous| previous.max(gap)));
        }
        session.start.get_or_insert(ts);
        session.end = Some(ts);
        self.total += 1;
        self.ok += usize::from(sample.ok);
        let hour = self.hourly.entry(hour).or_default();
        hour.record(sample.ok);
        session.bucket.record(sample.ok);
        for (key, observation) in observations {
            hour.observe(&key, observation);
            session.bucket.observe(&key, observation);
            self.opportunities
                .entry(key.clone())
                .or_insert_with(|| OpportunityState::new(key, observation.asset_class))
                .observe(sample, observation, session_number, self.total);
        }
        Ok(())
    }

    fn finish(self, report_dir: PathBuf, interrupted: bool) -> GlobalWatchReport {
        let mut opportunities: Vec<_> = self
            .opportunities
            .into_values()
            .map(|mut state| {
                state.row.l2_net_spread_bps = SummaryStats::compute(state.net);
                state.row.funding_edge_per_hour_bps = SummaryStats::compute(state.funding);
                state.row.l2_fee_breakeven_hours = SummaryStats::compute(state.breakeven);
                state.row
            })
            .collect();
        opportunities.sort_by(|a, b| {
            b.positive_net_spread_samples
                .cmp(&a.positive_net_spread_samples)
                .then_with(|| {
                    b.longest_positive_streak_samples
                        .cmp(&a.longest_positive_streak_samples)
                })
                .then_with(|| {
                    b.l2_net_spread_bps
                        .max
                        .partial_cmp(&a.l2_net_spread_bps.max)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| {
                    b.funding_edge_per_hour_bps
                        .p50
                        .partial_cmp(&a.funding_edge_per_hour_bps.p50)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.key.cmp(&b.key))
        });
        let hourly = self
            .hourly
            .into_iter()
            .map(|(hour, bucket)| GlobalWatchHour {
                hour_start_ts_ms: hour.timestamp_millis(),
                utc_hour: hour.format("%Y-%m-%d %H:%M UTC").to_string(),
                bjt_hour: beijing(hour),
                bucket,
            })
            .collect();
        GlobalWatchReport {
            report_dir,
            orders_submitted: false,
            interrupted,
            sessions: self.sessions.len(),
            samples_total: self.total,
            samples_ok: self.ok,
            samples_failed: self.total - self.ok,
            opportunities,
            sessions_summary: self.sessions.into_iter().map(Into::into).collect(),
            hourly,
        }
    }
}

#[derive(Serialize)]
pub struct GlobalWatchReport {
    pub report_dir: PathBuf,
    pub orders_submitted: bool,
    pub interrupted: bool,
    pub sessions: usize,
    pub samples_total: usize,
    pub samples_ok: usize,
    pub samples_failed: usize,
    pub opportunities: Vec<GlobalWatchOpportunity>,
    pub sessions_summary: Vec<GlobalWatchSession>,
    pub hourly: Vec<GlobalWatchHour>,
}

mod report;
pub use report::{run_global_watch, summarize_global_watch_logs};
#[cfg(test)]
mod tests;
