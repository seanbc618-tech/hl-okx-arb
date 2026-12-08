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

fn write_report(report: &GlobalWatchReport, stem: &str) -> Result<()> {
    fs::write(
        report.report_dir.join(format!("{stem}.json")),
        serde_json::to_vec_pretty(report)?,
    )?;
    fs::write(
        report.report_dir.join(format!("{stem}.md")),
        report.markdown()?,
    )?;
    Ok(())
}

impl GlobalWatchReport {
    fn markdown(&self) -> Result<String> {
        let cell = |s: &str| s.replace(['\r', '\n'], " ").replace('|', "&#124;");
        let num = |v: Option<f64>| v.map_or_else(|| "—".into(), |v| format!("{v:.4}"));
        let key = |k: &OpportunityKey| {
            format!(
                "{} {} → {}",
                cell(&k.canonical_asset),
                cell(&k.long_venue),
                cell(&k.short_venue)
            )
        };
        let best = |bucket: &Bucket| {
            bucket
                .best_opportunity
                .as_ref()
                .map_or_else(|| "—".into(), key)
        };
        let mut text = format!("# Global watch persistence\n\nSessions {}. Successful samples {} / {}. Failed {}. Interrupted {}.\n",self.sessions,self.samples_ok,self.samples_total,self.samples_failed,self.interrupted);
        text.push_str("\n## Opportunities\n\n| Opportunity | Kind | Seen | Verified | Positive net | Positive funding | Episodes | Longest samples / s | Net p50 / max bps | Funding p50 bps/h | Min depth long / short USD | Breakeven h (P50) | Warnings |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|\n");
        for o in &self.opportunities {
            writeln!(
                text,
                "| {} | {:?} | {} | {} | {} | {} | {} | {} / {:.3} | {} / {} | {} | {} / {} | {} | {} |",
                key(&o.key),
                o.key.kind,
                o.samples_seen,
                o.l2_verified_samples,
                o.positive_net_spread_samples,
                o.positive_funding_samples,
                o.episodes,
                o.longest_positive_streak_samples,
                o.longest_positive_streak_seconds,
                num(o.l2_net_spread_bps.p50),
                num(o.l2_net_spread_bps.max),
                num(o.funding_edge_per_hour_bps.p50),
                num(o.min_long_depth_usd),
                num(o.min_short_depth_usd),
                num(o.l2_fee_breakeven_hours.p50),
                if o.comparability_warnings.is_empty() { "—".into() } else {
                    cell(&o.comparability_warnings.iter().cloned().collect::<Vec<_>>().join(", "))
                }
            )?;
        }
        text.push_str("\n## Sessions\n\n| File | BJT window | Duration s | OK/Total | Max gap s | Positive net observations | Best opportunity |\n|---|---|---:|---:|---:|---:|---|\n");
        for s in &self.sessions_summary {
            writeln!(
                text,
                "| {} | {} → {} | {} | {}/{} | {} | {} | {} |",
                cell(&s.path.to_string_lossy()),
                s.start_bjt.as_deref().unwrap_or("—"),
                s.end_bjt.as_deref().unwrap_or("—"),
                num(s.duration_seconds),
                s.bucket.samples_ok,
                s.bucket.samples_total,
                num(s.max_gap_seconds),
                s.bucket.positive_net_observations,
                best(&s.bucket)
            )?;
        }
        text.push_str("\n## Hourly breakdown\n\n| UTC hour | BJT hour | OK/Total | Failed | Positive net observations | Best opportunity |\n|---|---|---:|---:|---:|---|\n");
        for h in &self.hourly {
            writeln!(
                text,
                "| {} | {} | {}/{} | {} | {} | {} |",
                h.utc_hour,
                h.bjt_hour,
                h.bucket.samples_ok,
                h.bucket.samples_total,
                h.bucket.samples_failed,
                h.bucket.positive_net_observations,
                best(&h.bucket)
            )?;
        }
        Ok(text)
    }
}

/// Validate every input before allocating the offline report directory.
pub fn summarize_global_watch_logs(
    cfg: &Config,
    inputs: &[PathBuf],
    reports_dir: &Path,
) -> Result<GlobalWatchReport> {
    ensure!(!inputs.is_empty(), "at least one input is required");
    let destination = resolve_output_dir(&cfg.repo_root, reports_dir, true)?;
    let mut aggregator = GlobalWatchAggregator::default();
    for path in inputs {
        serde_json::to_value(path).context("invalid input path for JSON report")?;
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        aggregator.begin_session(path.clone());
        let mut any = false;
        for (index, line) in BufReader::new(file).lines().enumerate() {
            (|| -> Result<()> {
                let sample = serde_json::from_str(&line?)?;
                aggregator.observe(cfg, &sample)
            })()
            .with_context(|| format!("{} line {}", path.display(), index + 1))?;
            any = true;
        }
        ensure!(any, "empty watch log {}", path.display());
    }
    let report = aggregator.finish(report_directory(&destination)?, false);
    write_report(&report, "global_watch_report")?;
    Ok(report)
}

fn sample_from_poll(
    ts_ms: i64,
    total: usize,
    result: Result<GlobalScanReport>,
) -> GlobalWatchSample {
    match result {
        Ok(report) => GlobalWatchSample {
            ts_ms,
            ok: true,
            error: None,
            venues_ok: report.venue_health.iter().filter(|v| v.ok).count(),
            venues_total: total,
            verified: report
                .l2_verified_opportunities
                .into_iter()
                .map(Into::into)
                .collect(),
        },
        Err(error) => GlobalWatchSample {
            ts_ms,
            ok: false,
            error: Some(format!("{error:#}")),
            venues_ok: 0,
            venues_total: total,
            verified: vec![],
        },
    }
}

/// Poll until the deadline or a stop signal, recording one outcome per interval.
pub fn run_global_watch(
    cfg: &Config,
    scan_cfg: &GlobalScanConfig,
    duration_seconds: u64,
    interval_seconds: f64,
    reports_dir: &Path,
) -> Result<GlobalWatchReport> {
    ensure!(duration_seconds > 0, "duration-seconds must be positive");
    ensure!(
        interval_seconds.is_finite() && interval_seconds > 0.,
        "interval-seconds must be finite and positive"
    );
    let interval = Duration::try_from_secs_f64(interval_seconds)?;
    ensure!(
        !interval.is_zero(),
        "interval-seconds is below clock resolution"
    );
    scan_cfg.validate(cfg)?;
    let destination = resolve_output_dir(&cfg.repo_root, reports_dir, true)?;
    let start = Instant::now();
    let deadline = start
        .checked_add(Duration::from_secs(duration_seconds))
        .context("duration too long")?;
    install_stop_handlers();
    let dir = report_directory(&destination)?;
    let path = dir.join("global_watch_samples.jsonl");
    let mut file = File::create(&path)?;
    let mut agg = GlobalWatchAggregator::default();
    agg.begin_session(path);
    let mut worker: Option<mpsc::Receiver<Result<GlobalScanReport>>> = None;
    let mut previous_ts = i64::MIN;
    while Instant::now() < deadline && !stop_requested() {
        let next = Instant::now()
            .checked_add(interval)
            .unwrap_or(deadline)
            .min(deadline);
        if worker
            .as_ref()
            .is_some_and(|rx| !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)))
        {
            worker = None;
        }
        let result = if worker.is_some() {
            Err(anyhow::anyhow!("previous scan still in progress"))
        } else {
            let (tx, rx) = mpsc::channel();
            let cfg = cfg.clone();
            let scan_cfg = scan_cfg.clone();
            std::thread::spawn(move || {
                let _ = tx.send(run_global_scan(&cfg, &scan_cfg, None));
            });
            let result = wait_for_poll(&rx, next);
            worker = result.is_none().then_some(rx);
            result.unwrap_or_else(|| {
                Err(anyhow::anyhow!(if stop_requested() {
                    "scan interrupted"
                } else {
                    "scan exceeded poll interval"
                }))
            })
        };
        let ts = Utc::now()
            .timestamp_millis()
            .max(previous_ts.saturating_add(1));
        previous_ts = ts;
        let sample = sample_from_poll(ts, scan_cfg.venue_count(), result);
        agg.observe(cfg, &sample)?;
        serde_json::to_writer(&mut file, &sample)?;
        writeln!(file)?;
        file.flush()?;
        while Instant::now() < next && !stop_requested() {
            std::thread::sleep(
                next.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50)),
            );
        }
    }
    let report = agg.finish(dir, stop_requested());
    write_report(&report, "global_watch")?;
    Ok(report)
}

fn wait_for_poll(
    rx: &mpsc::Receiver<Result<GlobalScanReport>>,
    next: Instant,
) -> Option<Result<GlobalScanReport>> {
    while Instant::now() < next && !stop_requested() {
        match rx.recv_timeout(
            next.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50)),
        ) {
            Ok(result) => return Some(result),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Some(Err(anyhow::anyhow!("scan worker disconnected")))
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_config;
    use serde_json::json;

    fn observation(asset: &str, net: f64) -> GlobalWatchObservation {
        GlobalWatchObservation {
            canonical_asset: asset.into(),
            asset_class: AssetClass::Equity,
            kind: OpportunityKind::CashAndCarry,
            long_venue: "ondo|spot".into(),
            short_venue: "lighter\nbook".into(),
            l2_verified: true,
            l2_exec_spread_bps: Some(net + 12.),
            round_trip_fee_bps: Some(12.),
            l2_net_spread_bps: Some(net),
            l2_long_depth_usd: Some(1000. + net),
            l2_short_depth_usd: Some(2000. + net),
            funding_edge_per_hour_bps: Some(net * 2.),
            indicative_funding_apr_pct: None,
            market_hours_warning: false,
            comparability_warnings: vec![],
            index_divergence_bps: None,
            fee_breakeven_hours: None,
            l2_fee_breakeven_hours: None,
        }
    }

    fn write_samples(path: &Path, samples: &[(i64, bool, Option<f64>)]) -> Result<()> {
        let mut out = File::create(path)?;
        for &(ts_ms, ok, net) in samples {
            let mut verified: Vec<_> = net
                .into_iter()
                .map(|net| observation("NVDA", net))
                .collect();
            if ok {
                verified.push(observation("SKHYNIX", 999.));
            }
            let row = GlobalWatchSample {
                ts_ms,
                ok,
                error: (!ok).then(|| "failed".into()),
                venues_ok: if ok { 2 } else { 0 },
                venues_total: 2,
                verified,
            };
            serde_json::to_writer(&mut out, &row)?;
            writeln!(out)?;
        }
        Ok(())
    }

    #[test]
    fn aggregates_sessions_and_breaks_streaks_without_banned_observations() -> Result<()> {
        let cfg = load_config(None)?;
        let root = report_directory(&std::env::temp_dir())?;
        let a = root.join("first|session\n.jsonl");
        let b = root.join("second.jsonl");
        write_samples(
            &a,
            &[
                (1000, true, Some(2.)),
                (2000, true, Some(4.)),
                (3000, false, None),
                (4000, true, Some(6.)),
                (5000, true, Some(-1.)),
                (6000, true, Some(8.)),
                (7000, true, None),
                (8000, true, Some(10.)),
            ],
        )?;
        write_samples(
            &b,
            &[
                (HOUR_MS, true, Some(12.)),
                (HOUR_MS + 3000, true, Some(14.)),
            ],
        )?;
        let report = summarize_global_watch_logs(&cfg, &[a, b], &root.join("reports"))?;
        assert_eq!(
            (
                report.sessions,
                report.samples_total,
                report.samples_ok,
                report.samples_failed
            ),
            (2, 10, 9, 1)
        );
        let [row] = report.opportunities.as_slice() else {
            anyhow::bail!("expected only NVDA");
        };
        assert_eq!(row.key.canonical_asset, "NVDA");
        assert_eq!(
            (
                row.samples_seen,
                row.l2_verified_samples,
                row.positive_net_spread_samples,
                row.positive_funding_samples
            ),
            (8, 8, 7, 7)
        );
        assert_eq!(
            (
                row.episodes,
                row.longest_positive_streak_samples,
                row.longest_positive_streak_seconds
            ),
            (5, 2, 3.)
        );
        assert_eq!(
            (row.min_long_depth_usd, row.min_short_depth_usd),
            (Some(999.), Some(1999.))
        );
        let net = &row.l2_net_spread_bps;
        assert_eq!(
            (net.min, net.p50, net.max, net.mean),
            (Some(-1.), Some(7.), Some(14.), Some(55. / 8.))
        );
        assert!((net.p95.unwrap() - 13.3).abs() < 1e-12);
        let funding = &row.funding_edge_per_hour_bps;
        assert_eq!(
            (funding.min, funding.p50, funding.max, funding.mean),
            (Some(-2.), Some(14.), Some(28.), Some(110. / 8.))
        );
        assert!((funding.p95.unwrap() - 26.6).abs() < 1e-12);
        let serialized = serde_json::to_value(&report)?;
        assert_eq!(serialized["sessions_summary"][0]["max_gap_seconds"], 1.0);
        assert_eq!(serialized["sessions_summary"][1]["duration_seconds"], 3.0);
        assert_eq!(
            serialized["sessions_summary"][1]["start_bjt"],
            "1970-01-01 09:00:00"
        );
        assert_eq!(
            serialized["sessions_summary"][0]["positive_net_observations"],
            5
        );
        assert_eq!(serialized["hourly"][0]["samples_failed"], 1);
        assert_eq!(
            serialized["hourly"][1]["best_opportunity"]["canonical_asset"],
            "NVDA"
        );
        let md = fs::read_to_string(report.report_dir.join("global_watch_report.md"))?;
        assert!(md.contains("first&#124;session .jsonl"));
        assert!(md.contains("ondo&#124;spot → lighter book"));
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn malformed_late_session_never_creates_output() -> Result<()> {
        let cfg = load_config(None)?;
        let root = report_directory(&std::env::temp_dir())?;
        let valid = root.join("valid.jsonl");
        let invalid = root.join("invalid.jsonl");
        let reports = root.join("never-created");
        write_samples(&valid, &[(1000, true, Some(2.))])?;
        let line = json!({"ts_ms":1,"ok":true,"venues_ok":0,"venues_total":0,"verified":[]});
        for (bad, message) in [
            (String::new(), "empty watch log"),
            (format!("{line}\n{{"), "line 2"),
            (format!("{line}\n{line}\n"), "non-increasing timestamp"),
        ] {
            fs::write(&invalid, bad)?;
            let error =
                summarize_global_watch_logs(&cfg, &[valid.clone(), invalid.clone()], &reports)
                    .err()
                    .context("expected refusal")?;
            assert!(format!("{error:#}").contains(message));
            assert!(!reports.exists());
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
