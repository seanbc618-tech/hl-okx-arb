use super::{books::watch_books, scan::run_scan};
use crate::{
    config::{active_coins, Config},
    download::report_directory,
    paper::runtime::{install_stop_handlers, stop_requested},
    timeutil::clocks,
    universe::is_banned_from_cfg,
};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct WatchAggregator {
    total: usize,
    failed: usize,
    pairs: BTreeMap<(String, String), PairState>,
}
#[derive(Default)]
struct PairState {
    hurdle: f64,
    spreads: Vec<f64>,
    seen: usize,
    clears: usize,
    episodes: usize,
    last_clear: usize,
    start: i64,
    streak: usize,
    longest: usize,
    span: f64,
    max_net: Option<f64>,
}

#[derive(Serialize, Deserialize)]
struct ScoredPair {
    coin: String,
    pair: String,
    hurdle_bps: f64,
    exec_spread_bps: Option<f64>,
    net_edge_bps: Option<f64>,
    cleared: bool,
}

#[derive(Serialize)]
struct PairStats {
    coin: String,
    pair: String,
    hurdle_bps: f64,
    samples_seen: usize,
    max_exec_spread_bps: Option<f64>,
    p50_exec_spread_bps: Option<f64>,
    p95_exec_spread_bps: Option<f64>,
    max_net_edge_bps: Option<f64>,
    clear_samples: usize,
    clear_rate_pct: f64,
    episodes: usize,
    longest_clear_streak_samples: usize,
    longest_clear_streak_seconds: f64,
}
impl WatchAggregator {
    pub fn observe(&mut self, cfg: &Config, ts: i64, sample: Result<Value>) -> Value {
        let sample = sample.and_then(|doc| {
            ensure!(doc["orders_submitted"] == false, "unexpected order status");
            Ok(doc)
        });
        let mut pairs = Vec::new();
        if let Ok(doc) = &sample {
            for row in ["rows", "locked_hl_okx_rows"]
                .into_iter()
                .filter_map(|k| doc[k].as_array())
                .flatten()
            {
                let (Some(coin), Some(pair), Some(hurdle)) = (
                    row["coin"].as_str(),
                    row["pair"].as_str(),
                    row["hurdle_bps"].as_f64(),
                ) else {
                    continue;
                };
                if row["status"] != "scored"
                    || row["executable_book"] != true
                    || is_banned_from_cfg(coin, cfg)
                {
                    continue;
                }
                let spread = row["best_fillable_edge_bps"].as_f64();
                pairs.push(ScoredPair {
                    coin: coin.into(),
                    pair: pair.into(),
                    hurdle_bps: hurdle,
                    exec_spread_bps: spread,
                    net_edge_bps: spread
                        .map(|v| -row["distance_to_hurdle_bps"].as_f64().unwrap_or(hurdle - v)),
                    cleared: row["clears_shared_notional"] == true,
                });
            }
        }
        self.record(ts, sample.is_ok(), &pairs);
        let clearing: Vec<_> = pairs
            .iter()
            .filter(|p| p.cleared)
            .map(|p| json!({"coin":p.coin,"pair":p.pair}))
            .collect();
        json!({"sample_index":self.total,"ts_ms":ts,"bjt":clocks(ts)["beijing"],"ok":sample.is_ok(),
            "error":sample.err().map(|e|format!("{e:#}")),"pair_count":pairs.len(),"clearing_pairs":clearing,
            "scored_pairs":pairs})
    }

    fn record(&mut self, ts: i64, ok: bool, pairs: &[ScoredPair]) {
        self.total += 1;
        if !ok {
            self.failed += 1;
            return;
        }
        for row in pairs {
            let state = self
                .pairs
                .entry((row.coin.clone(), row.pair.clone()))
                .or_default();
            state.hurdle = row.hurdle_bps;
            state.seen += 1;
            state.spreads.extend(row.exec_spread_bps);
            if let Some(net) = row.net_edge_bps {
                state.max_net = Some(state.max_net.map_or(net, |old| old.max(net)));
            }
            if row.cleared {
                state.clears += 1;
                if state.last_clear == 0 || state.last_clear + 1 != self.total {
                    state.episodes += 1;
                    state.start = ts;
                    state.streak = 0;
                }
                state.streak += 1;
                state.last_clear = self.total;
                let span = (i128::from(ts) - i128::from(state.start)) as f64 / 1000.0;
                if state.streak > state.longest
                    || (state.streak == state.longest && span > state.span)
                {
                    state.longest = state.streak;
                    state.span = span;
                }
            }
        }
    }

    fn ranked(self) -> Vec<PairStats> {
        let mut pairs: Vec<_> = self
            .pairs
            .into_iter()
            .map(|((coin, pair), s)| {
                let spread = crate::stats::SummaryStats::compute(s.spreads);
                PairStats {
                    coin,
                    pair,
                    hurdle_bps: s.hurdle,
                    samples_seen: s.seen,
                    max_exec_spread_bps: spread.max,
                    p50_exec_spread_bps: spread.p50,
                    p95_exec_spread_bps: spread.p95,
                    max_net_edge_bps: s.max_net,
                    clear_samples: s.clears,
                    clear_rate_pct: 100. * s.clears as f64 / s.seen as f64,
                    episodes: s.episodes,
                    longest_clear_streak_samples: s.longest,
                    longest_clear_streak_seconds: s.span,
                }
            })
            .collect();
        pairs.sort_by(|a, b| {
            b.clear_samples
                .cmp(&a.clear_samples)
                .then(
                    b.longest_clear_streak_samples
                        .cmp(&a.longest_clear_streak_samples),
                )
                .then_with(|| {
                    b.max_net_edge_bps
                        .unwrap_or(f64::NEG_INFINITY)
                        .total_cmp(&a.max_net_edge_bps.unwrap_or(f64::NEG_INFINITY))
                })
                .then_with(|| a.pair.cmp(&b.pair))
                .then_with(|| a.coin.cmp(&b.coin))
        });
        pairs
    }
}

pub fn run_scan_watch(
    cfg: &Config,
    duration_seconds: u64,
    interval_seconds: f64,
    reports_dir: &Path,
) -> Result<Value> {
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
    let start = Instant::now();
    let deadline = start
        .checked_add(Duration::from_secs(duration_seconds))
        .context("duration too long")?;
    install_stop_handlers();
    let start_ms = Utc::now().timestamp_millis();
    let dir = report_directory(reports_dir)?;
    let mut samples = File::create(dir.join("scan_watch_samples.jsonl"))?;
    let mut aggregator = WatchAggregator::default();
    let mut quotes: Option<std::thread::JoinHandle<Result<Value>>> = None;
    let mut books: Option<mpsc::Receiver<Result<Value>>> = None;
    while Instant::now() < deadline && !stop_requested() {
        if quotes.is_none() {
            let quote_cfg = cfg.clone();
            quotes = Some(std::thread::spawn(move || {
                run_scan(&quote_cfg, false, None, None)
            }));
        }
        // A timed-out request cannot supply the next sample. Keep at most one
        // L2 request in flight and discard the result if it arrives late.
        if books
            .as_ref()
            .is_some_and(|rx| !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)))
        {
            books = None;
        }
        let started_poll = books.is_none();
        if started_poll {
            let poll_cfg = cfg.clone();
            let (send, receive) = mpsc::channel();
            books = Some(receive);
            std::thread::spawn(move || {
                let result = watch_books(&poll_cfg, &active_coins(&poll_cfg)).and_then(|doc| {
                    let scored = ["rows", "locked_hl_okx_rows"].iter().any(|key| {
                        doc[*key]
                            .as_array()
                            .is_some_and(|rows| rows.iter().any(|row| row["status"] == "scored"))
                    });
                    ensure!(scored, "no public L2 pairs scored");
                    Ok(doc)
                });
                let _ = send.send(result);
            });
        }
        let next = Instant::now()
            .checked_add(interval)
            .unwrap_or(deadline)
            .min(deadline);
        let sample = loop {
            if !started_poll {
                break Err(anyhow::anyhow!("previous L2 poll still in flight"));
            }
            if stop_requested() || Instant::now() >= next {
                break Err(anyhow::anyhow!("poll interrupted or timed out"));
            }
            match books
                .as_ref()
                .context("missing L2 poll receiver")?
                .recv_timeout(
                    Duration::from_millis(50).min(next.saturating_duration_since(Instant::now())),
                ) {
                Ok(value) => {
                    books = None;
                    break value;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(error) => break Err(error.into()),
            }
        };
        let mut line = aggregator.observe(cfg, Utc::now().timestamp_millis(), sample);
        if quotes
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            line["indicative_scan"] = match quotes
                .take()
                .context("missing indicative quote worker")?
                .join()
            {
                Ok(Ok(scan)) => json!({"ts_ms":scan["clock"]["unix_ms"],"counts":scan["counts"]}),
                Ok(Err(error)) => json!({"error":format!("{error:#}")}),
                Err(_) => json!({"error":"indicative quote scan worker panicked"}),
            };
        }
        writeln!(samples, "{line}")?;
        while Instant::now() < next && !stop_requested() {
            std::thread::sleep(
                Duration::from_millis(50).min(next.saturating_duration_since(Instant::now())),
            );
        }
    }
    let end_ms = Utc::now().timestamp_millis();
    let (total, failed) = (aggregator.total, aggregator.failed);
    let pairs = aggregator.ranked();
    let mut md=format!("# L2 spread persistence\n\nSamples {total}, successful {}, failed {failed}. Interrupted {}. Orders submitted false.\n\n| Coin | Pair | Hurdle bps | Seen | Max Spread bps | P95 Spread bps | Max Net bps | Clears | Clear % | Episodes | Max Streak (samples / s) |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n",total-failed,stop_requested());
    let fmt = |v: Option<f64>| v.map_or("—".into(), |x| format!("{x:.2}"));
    use std::fmt::Write as _;
    for p in &pairs {
        writeln!(
            md,
            "| {} | {} | {:.2} | {} | {} | {} | {} | {} | {:.2} | {} | {} / {:.2} |",
            p.coin,
            p.pair,
            p.hurdle_bps,
            p.samples_seen,
            fmt(p.max_exec_spread_bps),
            fmt(p.p95_exec_spread_bps),
            fmt(p.max_net_edge_bps),
            p.clear_samples,
            p.clear_rate_pct,
            p.episodes,
            p.longest_clear_streak_samples,
            p.longest_clear_streak_seconds
        )?;
    }
    let doc = json!({"orders_submitted":false,"report_dir":dir,"configured_duration_seconds":duration_seconds,"configured_interval_seconds":interval_seconds,
    "interrupted":stop_requested(),"start_ts_ms":start_ms,"end_ts_ms":end_ms,"elapsed_seconds":start.elapsed().as_secs_f64(),
    "samples_total":total,"samples_ok":total-failed,"samples_failed":failed,"pairs":pairs});
    samples.flush()?;
    fs::write(
        dir.join("scan_watch.json"),
        serde_json::to_vec_pretty(&doc)?,
    )?;
    fs::write(dir.join("scan_watch.md"), md)?;
    Ok(doc)
}

#[derive(Deserialize)]
struct LogSample {
    ts_ms: i64,
    ok: bool,
    scored_pairs: Option<Vec<ScoredPair>>,
}

#[derive(Default)]
struct SampleStats {
    ok: usize,
    failed: usize,
    pairs: usize,
    clears: usize,
    legacy: usize,
    best: Option<(f64, String, String)>,
}

impl SampleStats {
    fn record(&mut self, ok: bool, legacy: bool, pairs: &[ScoredPair]) {
        if !ok {
            self.failed += 1;
            return;
        }
        self.ok += 1;
        self.legacy += usize::from(legacy);
        self.pairs += pairs.len();
        for p in pairs {
            self.clears += usize::from(p.cleared);
            if let Some(edge) = p.net_edge_bps {
                if self.best.as_ref().is_none_or(|(old, coin, pair)| {
                    edge > *old || (edge == *old && (&p.coin, &p.pair) < (coin, pair))
                }) {
                    self.best = Some((edge, p.coin.clone(), p.pair.clone()));
                }
            }
        }
    }

    fn summary(&self) -> Value {
        json!({
            "samples_ok":self.ok,"samples_failed":self.failed,
            "pairs_scored_avg":(self.ok>0 && self.legacy==0).then(||self.pairs as f64/self.ok as f64),
            "clearing_observations":(self.legacy==0).then_some(self.clears),
            "legacy_samples_without_scored_pairs":self.legacy,
            "max_net_edge_bps":self.best.as_ref().map(|v|v.0),
            "best_pair":self.best.as_ref().map(|(_,coin,pair)|json!({"coin":coin,"pair":pair}))
        })
    }
}

fn gap_seconds(start: i64, end: i64) -> f64 {
    (i128::from(end) - i128::from(start)) as f64 / 1000.0
}

pub fn summarize_watch_logs(cfg: &Config, inputs: &[PathBuf], reports_dir: &Path) -> Result<Value> {
    ensure!(!inputs.is_empty(), "at least one watch log is required");
    let mut agg = WatchAggregator::default();
    let mut hours: BTreeMap<i64, SampleStats> = BTreeMap::new();
    let mut legacy_samples = 0;
    let mut sessions_summary = Vec::new();
    for path in inputs {
        for state in agg.pairs.values_mut() {
            state.last_clear = 0;
        }
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let mut previous = None;
        let mut start = None;
        let mut max_gap: Option<f64> = None;
        let mut session = SampleStats::default();
        for (index, line) in BufReader::new(file).lines().enumerate() {
            (|| -> Result<()> {
                let row: LogSample = serde_json::from_str(&line?)?;
                ensure!(
                    previous.is_none_or(|ts| row.ts_ms > ts),
                    "non-increasing timestamp"
                );
                start.get_or_insert(row.ts_ms);
                if let Some(ts) = previous {
                    let gap = gap_seconds(ts, row.ts_ms);
                    max_gap = Some(max_gap.map_or(gap, |old| old.max(gap)));
                }
                previous = Some(row.ts_ms);
                let hour = row
                    .ts_ms
                    .div_euclid(crate::timeutil::HOUR_MS)
                    .checked_mul(crate::timeutil::HOUR_MS)
                    .context("hour timestamp overflow")?;
                let mut unique = std::collections::BTreeSet::new();
                let legacy = row.scored_pairs.is_none();
                let mut pairs = row.scored_pairs.unwrap_or_default();
                pairs.retain(|p| !is_banned_from_cfg(&p.coin, cfg));
                for p in &pairs {
                    ensure!(
                        !p.coin.is_empty()
                            && !p.pair.is_empty()
                            && unique.insert((&p.coin, &p.pair)),
                        "missing or duplicate scored pair"
                    );
                }
                ensure!(
                    row.ok || pairs.is_empty(),
                    "failed sample contains scored pairs"
                );
                hours
                    .entry(hour)
                    .or_default()
                    .record(row.ok, legacy, &pairs);
                session.record(row.ok, legacy, &pairs);
                agg.record(row.ts_ms, row.ok, &pairs);
                Ok(())
            })()
            .with_context(|| format!("{} line {}", path.display(), index + 1))?;
        }
        let (start, end) = start
            .zip(previous)
            .with_context(|| format!("empty watch log {}", path.display()))?;
        let bjt = |ts| -> Result<String> {
            let utc = chrono::DateTime::<Utc>::from_timestamp_millis(ts)
                .with_context(|| format!("invalid timestamp in {}", path.display()))?;
            Ok(utc
                .with_timezone(&crate::timeutil::bjt())
                .format("%Y-%m-%d %H:%M:%S")
                .to_string())
        };
        let mut summary = session.summary();
        summary["path"] = serde_json::to_value(path)?;
        summary["start_ts_ms"] = json!(start);
        summary["end_ts_ms"] = json!(end);
        summary["start_bjt"] = json!(bjt(start)?);
        summary["end_bjt"] = json!(bjt(end)?);
        summary["duration_seconds"] = json!(gap_seconds(start, end));
        summary["max_gap_seconds"] = json!(max_gap);
        summary["samples_total"] = json!(session.ok + session.failed);
        sessions_summary.push(summary);
        legacy_samples += session.legacy;
    }
    let total = agg.total;
    let failed = agg.failed;
    let pairs = agg.ranked();
    let hourly = hours
        .into_iter()
        .map(|(ts, h)| {
            let utc = chrono::DateTime::<Utc>::from_timestamp_millis(ts)
                .context("invalid hour timestamp")?;
            let mut summary = h.summary();
            summary["hour_start_ts_ms"] = json!(ts);
            summary["utc_hour"] = json!(utc.format("%Y-%m-%d %H:%M UTC").to_string());
            summary["bjt_hour"] = json!(utc
                .with_timezone(&crate::timeutil::bjt())
                .format("%Y-%m-%d %H:%M")
                .to_string());
            Ok(summary)
        })
        .collect::<Result<Vec<_>>>()?;
    let report_dir = report_directory(reports_dir)?;
    let doc = json!({"report_dir":report_dir,"orders_submitted":false,"input_files":inputs,"sessions":inputs.len(),
        "samples_total":total,"samples_ok":total-failed,"samples_failed":failed,
        "legacy_samples_without_scored_pairs":legacy_samples,"pairs":pairs,"hourly":hourly,"sessions_summary":sessions_summary});
    let mut md=format!("# Watch log report\n\n{} sessions, {total} samples, {} successful, {failed} failed. Successful legacy samples without pair detail: {legacy_samples}.\n\n## Pair persistence\n\n| Coin | Pair | Seen | Clears | Episodes | Longest streak | P95 spread bps | Max net bps |\n|---|---|---:|---:|---:|---:|---:|---:|\n",inputs.len(),total-failed);
    use std::fmt::Write as _;
    let fmt = |v: Option<f64>| v.map_or_else(|| "—".into(), |x| format!("{x:.2}"));
    for p in &pairs {
        writeln!(
            md,
            "| {} | {} | {} | {} | {} | {} / {:.2} s | {} | {} |",
            p.coin,
            p.pair,
            p.samples_seen,
            p.clear_samples,
            p.episodes,
            p.longest_clear_streak_samples,
            p.longest_clear_streak_seconds,
            fmt(p.p95_exec_spread_bps),
            fmt(p.max_net_edge_bps)
        )?;
    }
    md.push_str("\n## Hourly breakdown\n\n| UTC hour | BJT hour | OK | Failed | Avg scored | Clears | Max net bps | Best pair |\n|---|---|---:|---:|---:|---:|---:|---|\n");
    for h in &hourly {
        let best = &h["best_pair"];
        let best = best["coin"]
            .as_str()
            .zip(best["pair"].as_str())
            .map_or_else(|| "—".into(), |(coin, pair)| format!("{coin} {pair}"));
        writeln!(
            md,
            "| {} | {} | {} | {} | {} | {} | {} | {best} |",
            h["utc_hour"].as_str().unwrap_or_default(),
            h["bjt_hour"].as_str().unwrap_or_default(),
            h["samples_ok"],
            h["samples_failed"],
            fmt(h["pairs_scored_avg"].as_f64()),
            h["clearing_observations"]
                .as_u64()
                .map_or_else(|| "—".into(), |n| n.to_string()),
            fmt(h["max_net_edge_bps"].as_f64())
        )?;
    }
    md.push_str("\n## Sessions\n\n| File | BJT window | Duration s | OK/Total | Failed | Max Gap s | Avg Scored | Clears | Max Net bps | Best Pair |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---|\n");
    let sanitize = |value: &str| value.replace(['\r', '\n'], " ").replace('|', "&#124;");
    for s in &sessions_summary {
        let best = &s["best_pair"];
        let best = best["coin"]
            .as_str()
            .zip(best["pair"].as_str())
            .map_or_else(
                || "—".into(),
                |(coin, pair)| sanitize(&format!("{coin} {pair}")),
            );
        writeln!(
            md,
            "| {} | {} – {} | {} | {}/{} | {} | {} | {} | {} | {} | {best} |",
            sanitize(s["path"].as_str().unwrap_or_default()),
            s["start_bjt"].as_str().unwrap_or_default(),
            s["end_bjt"].as_str().unwrap_or_default(),
            fmt(s["duration_seconds"].as_f64()),
            s["samples_ok"],
            s["samples_total"],
            s["samples_failed"],
            fmt(s["max_gap_seconds"].as_f64()),
            fmt(s["pairs_scored_avg"].as_f64()),
            s["clearing_observations"]
                .as_u64()
                .map_or_else(|| "—".into(), |n| n.to_string()),
            fmt(s["max_net_edge_bps"].as_f64())
        )?;
    }
    fs::write(
        report_dir.join("watch_report.json"),
        serde_json::to_vec_pretty(&doc)?,
    )?;
    fs::write(report_dir.join("watch_report.md"), md)?;
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::books::score_books;
    use serde_json::Map;

    fn frame(cfg: &Config, ts: i64, clear: bool) -> Value {
        let book = |venue: &str, bid: f64, ask: f64| {
            json!({
                "venue":venue,"coin":"SOL","symbol":"SOL","quote":"USDT","bids":[[bid,500.]],
                "asks":[[ask,500.]],"exchange_ts_ms":ts,"size_known":true,"error":null,
            })
        };
        let books = Map::from_iter([
            ("okx|SOL".into(), book("okx", 99.9, 100.)),
            (
                "bitget|SOL".into(),
                book("bitget", if clear { 101. } else { 99.9 }, 101.1),
            ),
        ]);
        let mut doc = score_books(
            cfg,
            &books,
            &json!({"USDT":{"bid":1.0,"ask":1.0,"bid_size_quote":5000000.0,"ask_size_quote":5000000.0}}),
            ts,
            &["SOL".into(), "SKHYNIX".into()],
        )
        .unwrap();
        assert_eq!(doc["orders_submitted"], false);
        let mut forged = doc["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["status"] == "scored")
            .unwrap()
            .clone();
        forged["coin"] = json!("SKHYNIX");
        doc["rows"].as_array_mut().unwrap().push(forged);
        doc
    }

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Result<Self> {
            let path =
                std::env::temp_dir().join(format!("hl-watch-report-test-{}", std::process::id()));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove watch report fixture");
        }
    }

    #[test]
    fn watch_logs_round_trip_and_break_sessions() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let temp = Temp::new()?;
        let first = temp.0.join("first.jsonl");
        let second = temp.0.join("second.jsonl");
        let output = temp.0.join("reports");
        let mut agg = WatchAggregator::default();
        let mut file = File::create(&first)?;
        for ts in [3_598_000, 3_599_000] {
            writeln!(file, "{}", agg.observe(&cfg, ts, Ok(frame(&cfg, ts, true))))?;
        }
        let doc = summarize_watch_logs(&cfg, std::slice::from_ref(&first), &output)?;
        assert_eq!(doc["pairs"], serde_json::to_value(agg.ranked())?);
        let mut agg = WatchAggregator::default();
        let mut file = File::create(&second)?;
        for ts in [3_600_000, 3_602_000] {
            writeln!(file, "{}", agg.observe(&cfg, ts, Ok(frame(&cfg, ts, true))))?;
        }
        let doc = summarize_watch_logs(&cfg, &[first, second], &output)?;
        assert_eq!(doc["sessions"], 2);
        assert_eq!(doc["samples_total"], 4);
        let p = &doc["pairs"][0];
        assert_eq!(p["episodes"], 2);
        assert_eq!(p["longest_clear_streak_samples"], 2);
        assert_eq!(p["longest_clear_streak_seconds"], 2.0);
        assert_eq!(p["clear_samples"], 4);
        assert_eq!(doc["hourly"].as_array().unwrap().len(), 2);
        assert_eq!(doc["hourly"][0]["clearing_observations"], 2);
        assert_eq!(doc["hourly"][1]["hour_start_ts_ms"], 3600000);
        assert_eq!(doc["hourly"][1]["pairs_scored_avg"], 1.0);
        assert_eq!(doc["hourly"][1]["best_pair"]["coin"], "SOL");
        assert_eq!(doc["orders_submitted"], false);
        let summaries = doc["sessions_summary"].as_array().unwrap();
        assert_eq!(summaries.len(), 2);
        let first = &summaries[0];
        assert_eq!(first["start_ts_ms"], 3_598_000);
        assert_eq!(first["end_ts_ms"], 3_599_000);
        assert_eq!(first["start_bjt"], "1970-01-01 08:59:58");
        assert_eq!(first["end_bjt"], "1970-01-01 08:59:59");
        assert_eq!(first["duration_seconds"], 1.0);
        assert_eq!(first["max_gap_seconds"], 1.0);
        assert_eq!(first["samples_ok"], 2);
        assert_eq!(first["samples_failed"], 0);
        assert_eq!(first["pairs_scored_avg"], 1.0);
        assert_eq!(first["clearing_observations"], 2);
        assert_eq!(first["best_pair"], doc["hourly"][0]["best_pair"]);
        assert_eq!(
            first["max_net_edge_bps"],
            doc["hourly"][0]["max_net_edge_bps"]
        );
        assert_eq!(summaries[1]["max_gap_seconds"], 2.0);
        let dir = Path::new(doc["report_dir"].as_str().unwrap());
        let markdown = fs::read_to_string(dir.join("watch_report.md"))?;
        assert!(markdown.contains("## Sessions"));
        assert!(markdown.contains("first.jsonl | 1970-01-01 08:59:58 – 1970-01-01 08:59:59 | 1.00 | 2/2 | 0 | 1.00 | 1.00 | 2 |"));
        let invalid = temp.0.join("invalid.jsonl");
        let rejected = temp.0.join("rejected");
        assert!(summarize_watch_logs(&cfg, &[], &rejected).is_err());
        assert!(summarize_watch_logs(&cfg, std::slice::from_ref(&invalid), &rejected).is_err());
        for bad in [
            "",
            "{",
            "{}",
            "{\"ts_ms\":1,\"ok\":true}\n{\"ts_ms\":1,\"ok\":true}",
        ] {
            fs::write(&invalid, bad)?;
            assert!(summarize_watch_logs(&cfg, std::slice::from_ref(&invalid), &rejected).is_err());
            assert!(!rejected.exists());
        }
        fs::write(&invalid, "{\"ts_ms\":1,\"ok\":true}")?;
        let legacy = summarize_watch_logs(&cfg, &[invalid], &output)?;
        assert_eq!(legacy["legacy_samples_without_scored_pairs"], 1);
        assert!(legacy["hourly"][0]["pairs_scored_avg"].is_null());
        let legacy_session = &legacy["sessions_summary"][0];
        for key in [
            "pairs_scored_avg",
            "clearing_observations",
            "max_gap_seconds",
            "best_pair",
            "max_net_edge_bps",
        ] {
            assert!(legacy_session[key].is_null(), "{key}");
        }
        assert_eq!(legacy_session["legacy_samples_without_scored_pairs"], 1);

        let mixed = temp.0.join("mixed|line\nname.jsonl");
        let pair = |coin, pair, edge| {
            json!({"coin":coin,"pair":pair,"hurdle_bps":20.0,
            "exec_spread_bps":25.0,"net_edge_bps":edge,"cleared":true})
        };
        let mut file = File::create(&mixed)?;
        writeln!(
            file,
            "{}",
            json!({"ts_ms":1000,"ok":true,"scored_pairs":[
                pair("SOL","z",5.0), pair("BTC","z",5.0), pair("BTC","a",5.0),
                pair("SKHYNIX","a",99.0), pair("SKHX","a",99.0), pair("SKHY","a",99.0)
            ]})
        )?;
        writeln!(
            file,
            "{}",
            json!({"ts_ms":2000,"ok":false,"scored_pairs":[]})
        )?;
        writeln!(
            file,
            "{}",
            json!({"ts_ms":6000,"ok":true,"scored_pairs":[]})
        )?;
        let doc = summarize_watch_logs(&cfg, &[mixed], &output)?;
        let s = &doc["sessions_summary"][0];
        assert_eq!(s["samples_total"], 3);
        assert_eq!(s["samples_failed"], 1);
        assert_eq!(s["samples_ok"], 2);
        assert_eq!(s["max_gap_seconds"], 4.0);
        assert_eq!(s["duration_seconds"], 5.0);
        assert_eq!(s["pairs_scored_avg"], 1.5);
        assert_eq!(s["clearing_observations"], 3);
        assert_eq!(s["max_net_edge_bps"], 5.0);
        assert_eq!(s["best_pair"], json!({"coin":"BTC","pair":"a"}));
        let markdown = fs::read_to_string(
            Path::new(doc["report_dir"].as_str().unwrap()).join("watch_report.md"),
        )?;
        assert!(markdown.contains("mixed&#124;line name.jsonl"));
        Ok(())
    }

    #[test]
    fn blip_has_one_episode_and_zero_span() {
        let cfg = crate::config::load_config(None).unwrap();
        let mut agg = WatchAggregator::default();
        let line = agg.observe(&cfg, 1000, Ok(frame(&cfg, 1000, true)));
        assert_eq!(line["clearing_pairs"].as_array().unwrap().len(), 1);
        let pairs = agg.ranked();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].coin, "SOL");
        assert_eq!(pairs[0].episodes, 1);
        assert_eq!(pairs[0].longest_clear_streak_samples, 1);
        assert_eq!(pairs[0].longest_clear_streak_seconds, 0.);
    }

    #[test]
    fn missing_nonclearing_and_failed_polls_break_streaks() {
        let cfg = crate::config::load_config(None).unwrap();
        for gap in [
            Ok(json!({"orders_submitted":false,"rows":[]})),
            Ok(frame(&cfg, 7500, false)),
            Err(anyhow::anyhow!("offline")),
        ] {
            let mut agg = WatchAggregator::default();
            for ts in [1000, 3500, 7000] {
                agg.observe(&cfg, ts, Ok(frame(&cfg, ts, true)));
            }
            let failed = gap.is_err();
            assert_eq!(agg.observe(&cfg, 7500, gap)["ok"], !failed);
            agg.observe(&cfg, 8000, Ok(frame(&cfg, 8000, true)));
            agg.observe(&cfg, 9000, Ok(frame(&cfg, 9000, true)));
            assert_eq!(agg.failed, usize::from(failed));
            let row = agg.ranked().pop().unwrap();
            assert_eq!(
                (
                    row.episodes,
                    row.clear_samples,
                    row.longest_clear_streak_samples
                ),
                (2, 5, 3)
            );
            assert_eq!(row.longest_clear_streak_seconds, 6.);
        }
    }
}
