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
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::Path,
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
        self.total += 1;
        let sample = sample.and_then(|doc| {
            ensure!(doc["orders_submitted"] == false, "unexpected order status");
            Ok(doc)
        });
        let mut clearing = Vec::new();
        let mut count = 0;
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
                let state = self.pairs.entry((coin.into(), pair.into())).or_default();
                state.hurdle = hurdle;
                state.seen += 1;
                count += 1;
                if let Some(spread) = row["best_fillable_edge_bps"].as_f64() {
                    state.spreads.push(spread);
                    // Net margin above the existing entry hurdle.
                    let net = -row["distance_to_hurdle_bps"]
                        .as_f64()
                        .unwrap_or(hurdle - spread);
                    state.max_net = Some(state.max_net.map_or(net, |old| old.max(net)));
                }
                if row["clears_shared_notional"] == true {
                    clearing.push(json!({"coin":coin,"pair":pair}));
                    state.clears += 1;
                    if state.last_clear == 0 || state.last_clear + 1 != self.total {
                        state.episodes += 1;
                        state.start = ts;
                        state.streak = 0;
                    }
                    state.streak += 1;
                    state.last_clear = self.total;
                    let span = (i128::from(ts) - i128::from(state.start)).max(0) as f64 / 1000.;
                    if state.streak > state.longest
                        || (state.streak == state.longest && span > state.span)
                    {
                        state.longest = state.streak;
                        state.span = span;
                    }
                }
            }
        } else {
            self.failed += 1;
        }
        json!({"sample_index":self.total,"ts_ms":ts,"bjt":clocks(ts)["beijing"],"ok":sample.is_ok(),
            "error":sample.err().map(|e|format!("{e:#}")),"pair_count":count,"clearing_pairs":clearing})
    }

    fn ranked(self) -> Vec<PairStats> {
        let mut pairs: Vec<_> = self
            .pairs
            .into_iter()
            .map(|((coin, pair), mut s)| {
                s.spreads.sort_by(f64::total_cmp);
                let quantile = |p: f64| {
                    let position = p * s.spreads.len().checked_sub(1)? as f64;
                    let low = s.spreads[position.floor() as usize];
                    Some(low + (s.spreads[position.ceil() as usize] - low) * position.fract())
                };
                PairStats {
                    coin,
                    pair,
                    hurdle_bps: s.hurdle,
                    samples_seen: s.seen,
                    max_exec_spread_bps: s.spreads.last().copied(),
                    p50_exec_spread_bps: quantile(0.5),
                    p95_exec_spread_bps: quantile(0.95),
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
            match books.as_ref().unwrap().recv_timeout(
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
            line["indicative_scan"] = match quotes.take().unwrap().join() {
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
