//! Read-only summaries of paper run logs.
use super::engine::State;
use crate::{download::report_directory, timeutil::clocks, universe::is_banned};
use crate::{stats::SummaryStats, timeutil::bjt_full};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

type Counts = BTreeMap<String, usize>;

#[derive(Default, Serialize)]
pub struct CoinRunStats {
    rows: usize,
    max_exec_losh_bps: Option<f64>,
    max_exec_lhso_bps: Option<f64>,
    max_edge_losh_bps: Option<f64>,
    max_edge_lhso_bps: Option<f64>,
    best_edge_bps: Option<f64>,
    threshold_bps_min: Option<f64>,
    threshold_bps_max: Option<f64>,
    above_threshold_count: usize,
    reason_counts: Counts,
}

#[derive(Default, Serialize)]
struct EquityStats {
    equity_rows: usize,
    start_equity: Option<f64>,
    end_equity: Option<f64>,
    min_equity: Option<f64>,
    max_equity: Option<f64>,
    net_pnl: Option<f64>,
    return_pct: Option<f64>,
    max_drawdown_pct: Option<f64>,
    fees_paid: Option<f64>,
    funding_settled: Option<f64>,
    spread_pnl: Option<f64>,
    end_unrealized: Option<f64>,
    end_open_positions: Option<usize>,
    fx_min: Option<f64>,
    fx_max: Option<f64>,
    soft_circuit_triggered: bool,
    hard_circuit_triggered: bool,
    unresolved_exposure: Option<bool>,
    pending_okx_funding_count: Option<usize>,
    pending_hl_funding_count: Option<usize>,
}

#[derive(Default, Serialize)]
struct SignalStats {
    signal_rows: usize,
    signal_action_counts: Counts,
    signal_reason_counts: Counts,
    per_coin: BTreeMap<String, CoinRunStats>,
}

#[derive(Default, Serialize)]
pub struct HourlyBucket {
    pub hour_start_ts_ms: i64,
    pub utc_hour: String,
    pub bjt_hour: String,
    pub poll_ends: usize,
    pub poll_empty: usize,
    pub fetch_errors: u64,
    pub fetch_ms_p95: Option<f64>,
    pub fetch_ms_max: Option<f64>,
    pub signal_rows: usize,
    pub reject_rows: usize,
    pub top_reject_reason: Option<String>,
    pub best_edge_bps: Option<f64>,
    pub best_edge_coin: Option<String>,
    pub opens: usize,
    pub closes: usize,
}

#[derive(Default)]
struct HourAccumulator {
    bucket: HourlyBucket,
    fetch: Vec<f64>,
    rejects: Counts,
}

fn hour(hours: &mut BTreeMap<i64, HourAccumulator>, ts: i64) -> Result<&mut HourAccumulator> {
    use crate::timeutil::HOUR_MS;
    let start = ts
        .div_euclid(HOUR_MS)
        .checked_mul(HOUR_MS)
        .context("hour timestamp out of range")?;
    Ok(hours.entry(start).or_default())
}

/// Diagnostic highlights from the run's local logs.
#[derive(Default, Serialize)]
pub struct RunAnomalies {
    pub slowest_polls: Vec<SlowPoll>,
    pub longest_poll_gap: Option<PollGap>,
    pub max_drawdown_episode: Option<DrawdownEpisode>,
    pub top_error_hours: Vec<ErrorHour>,
}

#[derive(Serialize)]
pub struct SlowPoll {
    pub ts_ms: i64,
    pub bjt: String,
    pub fetch_ms: f64,
    pub elapsed_ms: Option<f64>,
    pub errors: u64,
}

#[derive(Serialize)]
pub struct PollGap {
    pub start_ts_ms: i64,
    pub end_ts_ms: i64,
    pub start_bjt: String,
    pub end_bjt: String,
    pub gap_seconds: f64,
}

#[derive(Serialize)]
pub struct DrawdownEpisode {
    pub peak_ts_ms: i64,
    pub peak_bjt: String,
    pub peak_equity: f64,
    pub trough_ts_ms: i64,
    pub trough_bjt: String,
    pub trough_equity: f64,
    pub drawdown_pct: f64,
    pub recovered_ts_ms: Option<i64>,
    pub recovered_bjt: Option<String>,
}

#[derive(Serialize)]
pub struct ErrorHour {
    pub utc_hour: String,
    pub bjt_hour: String,
    pub fetch_errors: u64,
    pub poll_empty: usize,
    pub fetch_ms_max: Option<f64>,
    pub top_reject_reason: Option<String>,
}

fn longest_poll_gap(timestamps: &[i64]) -> Option<PollGap> {
    timestamps
        .windows(2)
        .map(|pair| (pair[0], pair[1]))
        .max_by_key(|&(start, end)| {
            (
                i128::from(end) - i128::from(start),
                std::cmp::Reverse(start),
            )
        })
        .map(|(start, end)| PollGap {
            start_ts_ms: start,
            end_ts_ms: end,
            start_bjt: bjt_full(start),
            end_bjt: bjt_full(end),
            gap_seconds: (i128::from(end) - i128::from(start)) as f64 / 1000.0,
        })
}

fn top_error_hours(hours: &[HourlyBucket]) -> Vec<ErrorHour> {
    let mut errors: Vec<_> = hours
        .iter()
        .filter(|h| h.fetch_errors > 0 || h.poll_empty > 0)
        .collect();
    errors.sort_by_key(|h| {
        (
            std::cmp::Reverse(h.fetch_errors),
            std::cmp::Reverse(h.poll_empty),
            h.hour_start_ts_ms,
        )
    });
    errors
        .into_iter()
        .take(5)
        .map(|h| ErrorHour {
            utc_hour: h.utc_hour.clone(),
            bjt_hour: h.bjt_hour.clone(),
            fetch_errors: h.fetch_errors,
            poll_empty: h.poll_empty,
            fetch_ms_max: h.fetch_ms_max,
            top_reject_reason: h.top_reject_reason.clone(),
        })
        .collect()
}

#[derive(Serialize)]
pub struct PaperRunReport {
    run_dir: PathBuf,
    report_dir: PathBuf,
    strategy: Option<String>,
    wall_clock: Option<bool>,
    record_books: Option<bool>,
    configured_duration_seconds: Option<f64>,
    configured_interval_seconds: Option<f64>,
    start_ts_ms: i64,
    end_ts_ms: i64,
    start_bjt: String,
    end_bjt: String,
    elapsed_seconds: f64,
    clean_stop: bool,
    pub stop_reason: Option<String>,
    lock_file_present: bool,
    state_present: bool,
    poll_starts: usize,
    poll_ends: usize,
    poll_empty_count: usize,
    total_fetch_errors: u64,
    fetch_ms: SummaryStats,
    elapsed_ms: SummaryStats,
    poll_gap_seconds: SummaryStats,
    #[serde(flatten)]
    equity: EquityStats,
    event_type_counts: Counts,
    open_count: usize,
    close_count: usize,
    funding_okx_count: usize,
    funding_hl_count: usize,
    funding_gap_count: usize,
    #[serde(flatten)]
    signals: SignalStats,
    pub hourly: Vec<HourlyBucket>,
    pub anomalies: RunAnomalies,
}

fn count(counts: &mut Counts, key: &str) {
    *counts.entry(key.into()).or_default() += 1;
}
fn max(slot: &mut Option<f64>, next: f64) {
    *slot = Some(slot.map_or(next, |old| old.max(next)));
}
fn min(slot: &mut Option<f64>, next: f64) {
    *slot = Some(slot.map_or(next, |old| old.min(next)));
}

#[derive(Clone, Copy)]
enum CsvField {
    Start,
    Bare,
    Quoted,
    Closed,
}

/// Accept CRLF and LF record separators, including embedded quoted newlines.
fn csv_records(text: &str, mut visit: impl FnMut(usize, &[String]) -> Result<()>) -> Result<()> {
    use CsvField::*;
    let mut chars = text.chars().peekable();
    let mut mode = Start;
    let mut field = String::new();
    let mut row = Vec::new();
    let mut line = 1;
    let mut row_line = 1;
    while let Some(ch) = chars.next() {
        match (mode, ch) {
            (Quoted, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            (Quoted, '"') => mode = Closed,
            (Quoted, ch) => field.push(ch),
            (Start, '"') => mode = Quoted,
            (_, ',') => {
                row.push(std::mem::take(&mut field));
                mode = Start;
            }
            (_, '\n' | '\r') => {
                if ch == '\r' {
                    ensure!(chars.next() == Some('\n'), "bare CR at line {line}");
                    line += 1;
                }
                row.push(std::mem::take(&mut field));
                visit(row_line, &row).with_context(|| format!("CSV line {row_line}"))?;
                row.clear();
                mode = Start;
                row_line = line + usize::from(ch == '\n');
            }
            (Closed, _) | (Bare, '"') => anyhow::bail!("unexpected character at CSV line {line}"),
            (_, ch) => {
                field.push(ch);
                mode = Bare;
            }
        }
        line += usize::from(ch == '\n');
    }
    ensure!(
        !matches!(mode, Quoted),
        "unterminated quoted CSV field at line {row_line}"
    );
    if !row.is_empty() || !matches!(mode, Start) {
        row.push(field);
        visit(row_line, &row).with_context(|| format!("CSV line {row_line}"))?;
    }
    Ok(())
}

fn csv(path: &Path, fields: &[&str], mut row: impl FnMut(&[&str]) -> Result<()>) -> Result<()> {
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut header: Option<(usize, Vec<usize>)> = None;
    csv_records(&text, |_, record| {
        if let Some((width, indices)) = &header {
            ensure!(record.len() == *width, "incorrect CSV column count");
            let selected: Vec<&str> = indices
                .iter()
                .map(|i: &usize| record[*i].as_str())
                .collect();
            row(&selected)
        } else {
            let indices = fields
                .iter()
                .map(|name| {
                    let mut found = record.iter().enumerate().filter(|(_, cell)| cell == name);
                    let (index, _) = found
                        .next()
                        .with_context(|| format!("missing header column {name}"))?;
                    ensure!(found.next().is_none(), "duplicate header column {name}");
                    Ok(index)
                })
                .collect::<Result<Vec<_>>>()?;
            header = Some((record.len(), indices));
            Ok(())
        }
    })
    .with_context(|| format!("parse {}", path.display()))?;
    ensure!(header.is_some(), "missing header in {}", path.display());
    Ok(())
}

fn number(cell: &str) -> Result<Option<f64>> {
    if cell.is_empty() {
        return Ok(None);
    }
    let value: f64 = cell
        .parse()
        .with_context(|| format!("invalid number {cell:?}"))?;
    ensure!(value.is_finite(), "non-finite number");
    Ok(Some(value))
}

fn equity(path: &Path, state: Option<&State>) -> Result<(EquityStats, Option<DrawdownEpisode>)> {
    let mut stats = EquityStats::default();
    let mut peak_ts = 0;
    let mut episode: Option<DrawdownEpisode> = None;
    csv(
        path,
        &[
            "ts_ms",
            "equity",
            "fees",
            "funding",
            "spread_pnl",
            "unrealized",
            "usdc_usdt",
            "n_positions",
            "soft_circuit",
            "hard_circuit",
            "okx_usdt",
            "hl_usdc",
        ],
        |row| {
            let ts = row[0].parse::<i64>()?;
            stats.equity_rows += 1;
            stats.end_equity = number(row[1])?;
            if let Some(value) = stats.end_equity {
                stats.start_equity.get_or_insert(value);
                min(&mut stats.min_equity, value);
                if let Some(active) = &mut episode {
                    if active.recovered_ts_ms.is_none()
                        && ts > active.trough_ts_ms
                        && value >= active.peak_equity
                    {
                        active.recovered_ts_ms = Some(ts);
                        active.recovered_bjt = Some(bjt_full(ts));
                    }
                }
                if stats.max_equity.is_none_or(|peak| value > peak) {
                    peak_ts = ts;
                }
                max(&mut stats.max_equity, value);
                if let Some(peak) = stats.max_equity.filter(|x| *x > 0.0) {
                    let drawdown_pct = (peak - value) / peak * 100.0;
                    max(&mut stats.max_drawdown_pct, drawdown_pct);
                    if drawdown_pct > 0.0
                        && episode.as_ref().is_none_or(|old| {
                            drawdown_pct > old.drawdown_pct
                                || (drawdown_pct == old.drawdown_pct && ts < old.trough_ts_ms)
                        })
                    {
                        episode = Some(DrawdownEpisode {
                            peak_ts_ms: peak_ts,
                            peak_bjt: bjt_full(peak_ts),
                            peak_equity: peak,
                            trough_ts_ms: ts,
                            trough_bjt: bjt_full(ts),
                            trough_equity: value,
                            drawdown_pct,
                            recovered_ts_ms: None,
                            recovered_bjt: None,
                        });
                    }
                }
            }
            stats.fees_paid = Some(number(row[2])?.context("missing fees")?);
            stats.funding_settled = Some(number(row[3])?.context("missing funding")?);
            stats.spread_pnl = Some(number(row[4])?.context("missing spread PnL")?);
            stats.end_unrealized = number(row[5])?;
            let fx = number(row[6])?.context("missing FX")?;
            min(&mut stats.fx_min, fx);
            max(&mut stats.fx_max, fx);
            stats.end_open_positions = Some(row[7].parse()?);
            stats.soft_circuit_triggered |= row[8].parse::<bool>()?;
            stats.hard_circuit_triggered |= row[9].parse::<bool>()?;
            for cash in &row[10..] {
                number(cash)?.context("missing wallet balance")?;
            }
            Ok(())
        },
    )?;
    stats.net_pnl = stats
        .end_equity
        .zip(stats.start_equity)
        .map(|(end, start)| end - start);
    stats.return_pct = stats
        .net_pnl
        .zip(stats.start_equity.filter(|x| *x != 0.0))
        .map(|(pnl, start)| pnl / start * 100.0);
    if let Some(state) = state {
        stats.fees_paid = Some(state.portfolio.fees);
        stats.funding_settled = Some(state.portfolio.funding);
        stats.spread_pnl = Some(state.portfolio.spread_pnl);
        stats.end_open_positions = Some(state.portfolio.positions.len());
        stats.soft_circuit_triggered |= state.risk.soft_circuit;
        stats.hard_circuit_triggered |= state.risk.hard_circuit;
        stats.unresolved_exposure = Some(!state.residuals.is_empty());
        stats.pending_okx_funding_count = Some(state.pending_okx_len());
        stats.pending_hl_funding_count = Some(state.pending_hl_len());
    }
    Ok((stats, episode))
}

fn signals(path: &Path, hours: &mut BTreeMap<i64, HourAccumulator>) -> Result<SignalStats> {
    let mut stats = SignalStats::default();
    csv(
        path,
        &[
            "ts_ms",
            "coin",
            "action",
            "reason",
            "exec_losh_bps",
            "exec_lhso_bps",
            "edge_losh_bps",
            "edge_lhso_bps",
            "threshold_bps",
            "details_json",
        ],
        |row| {
            let ts = row[0].parse::<i64>()?;
            let [coin, action, reason] = [row[1], row[2], row[3]];
            ensure!(
                !coin.is_empty() && !action.is_empty() && !reason.is_empty(),
                "missing signal identity"
            );
            ensure!(!is_banned(coin, None, None), "blacklisted signal symbol");
            let details: Value = serde_json::from_str(row[9]).context("invalid details_json")?;
            ensure!(details.is_object(), "details_json must be an object");
            stats.signal_rows += 1;
            count(&mut stats.signal_action_counts, action);
            count(&mut stats.signal_reason_counts, reason);
            let coin_stats = stats.per_coin.entry(coin.into()).or_default();
            coin_stats.rows += 1;
            count(&mut coin_stats.reason_counts, reason);
            let long = number(row[6])?;
            let short = number(row[7])?;
            let best = long.into_iter().chain(short).reduce(f64::max);
            let hourly = hour(hours, ts)?;
            hourly.bucket.signal_rows += 1;
            if action == "reject" {
                hourly.bucket.reject_rows += 1;
                count(&mut hourly.rejects, reason);
            }
            if let Some(edge) = best {
                let b = &mut hourly.bucket;
                if b.best_edge_bps.is_none_or(|old| edge > old)
                    || (b.best_edge_bps == Some(edge)
                        && b.best_edge_coin.as_deref().is_some_and(|old| coin < old))
                {
                    b.best_edge_bps = Some(edge);
                    b.best_edge_coin = Some(coin.into());
                }
            }
            for (slot, next) in [
                (&mut coin_stats.max_exec_losh_bps, number(row[4])?),
                (&mut coin_stats.max_exec_lhso_bps, number(row[5])?),
                (&mut coin_stats.max_edge_losh_bps, long),
                (&mut coin_stats.max_edge_lhso_bps, short),
                (&mut coin_stats.best_edge_bps, best),
            ] {
                if let Some(next) = next {
                    max(slot, next);
                }
            }
            if let Some(threshold) = number(row[8])? {
                min(&mut coin_stats.threshold_bps_min, threshold);
                max(&mut coin_stats.threshold_bps_max, threshold);
                coin_stats.above_threshold_count +=
                    usize::from(best.is_some_and(|edge| edge >= threshold));
            }
            Ok(())
        },
    )?;
    Ok(stats)
}

pub fn summarize_run(run_dir: &Path, reports_dir: &Path) -> Result<PaperRunReport> {
    let mut report = parse_run(run_dir)?;
    report.report_dir = report_directory(reports_dir)?;
    fs::write(
        report.report_dir.join("paper_report.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    fs::write(report.report_dir.join("paper_report.md"), report.markdown())?;
    Ok(report)
}

fn parse_run(run_dir: &Path) -> Result<PaperRunReport> {
    ensure!(
        run_dir.is_dir(),
        "paper run directory does not exist: {}",
        run_dir.display()
    );
    let mut hours = BTreeMap::new();
    let mut event_type_counts = Counts::new();
    let mut first = None;
    let mut last = None;
    let mut start = None;
    let mut stop = None;
    let mut stop_reason = None;
    let mut total_fetch_errors = 0_u64;
    let mut slowest_polls = Vec::new();
    let (mut fetch, mut elapsed, mut poll_ends, mut heartbeat) = (vec![], vec![], vec![], vec![]);
    for (index, line) in
        BufReader::new(File::open(run_dir.join("events.jsonl")).context("open events.jsonl")?)
            .lines()
            .enumerate()
    {
        (|| -> Result<()> {
            let event: Value = serde_json::from_str(&line?)?;
            let kind = event["type"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("missing event type")?;
            let ts = event["ts_ms"].as_i64().context("missing event ts_ms")?;
            count(&mut event_type_counts, kind);
            let hourly = hour(&mut hours, ts)?;
            let stamp = || {
                (
                    ts,
                    event["bjt"].as_str().map(str::to_owned).unwrap_or_else(|| {
                        clocks(ts)["beijing"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned()
                    }),
                )
            };
            first.get_or_insert_with(stamp);
            last = Some(stamp());
            match kind {
                "paper_start" if start.is_none() => start = Some((stamp(), event)),
                "paper_stop" => {
                    stop = Some(stamp());
                    stop_reason = event["reason"].as_str().map(str::to_owned);
                }
                "heartbeat" => heartbeat.push(ts),
                "poll_empty" => hourly.bucket.poll_empty += 1,
                "open" => hourly.bucket.opens += 1,
                "close" => hourly.bucket.closes += 1,
                "poll_end" => {
                    hourly.bucket.poll_ends += 1;
                    let errors = event["errors"]
                        .as_u64()
                        .context("invalid poll error count")?;
                    hourly.bucket.fetch_errors = hourly
                        .bucket
                        .fetch_errors
                        .checked_add(errors)
                        .context("hourly fetch error count overflow")?;
                    if let Some(ms) = event["fetch_ms"].as_f64() {
                        hourly.fetch.push(ms);
                    }
                    poll_ends.push(ts);
                    total_fetch_errors = total_fetch_errors
                        .checked_add(errors)
                        .context("poll error count overflow")?;
                    let duration = |field| {
                        event
                            .get(field)
                            .map(|raw| {
                                raw.as_f64()
                                    .filter(|x| x.is_finite() && *x >= 0.0)
                                    .with_context(|| format!("invalid {field}"))
                            })
                            .transpose()
                    };
                    let fetch_ms = duration("fetch_ms")?;
                    let elapsed_ms = duration("elapsed_ms")?;
                    fetch.extend(fetch_ms);
                    elapsed.extend(elapsed_ms);
                    if let Some(fetch_ms) = fetch_ms {
                        slowest_polls.push(SlowPoll {
                            ts_ms: ts,
                            bjt: stamp().1,
                            fetch_ms,
                            elapsed_ms,
                            errors,
                        });
                    }
                }
                _ => {}
            }
            Ok(())
        })()
        .with_context(|| format!("events.jsonl line {}", index + 1))?;
    }
    let first = first.context("events.jsonl is empty")?;
    let (start_ts_ms, start_bjt) = start.as_ref().map(|x| x.0.clone()).unwrap_or(first);
    let clean_stop = stop.is_some();
    let (end_ts_ms, end_bjt) = stop.or(last).context("missing end event")?;
    let gap_source = if poll_ends.len() >= 2 {
        &poll_ends
    } else {
        &heartbeat
    };
    let gaps = gap_source
        .windows(2)
        .map(|pair| (i128::from(pair[1]) - i128::from(pair[0])) as f64 / 1000.0)
        .collect();
    let meta = start.map(|x| x.1).unwrap_or(Value::Null);
    let state = match File::open(run_dir.join("state.json")) {
        Ok(file) => Some(serde_json::from_reader::<_, State>(file).context("invalid state.json")?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err).context("open state.json"),
    };
    let (mut equity, max_drawdown_episode) = equity(&run_dir.join("equity.csv"), state.as_ref())?;
    let signals = signals(&run_dir.join("signals.csv"), &mut hours)?;
    let count = |key: &str| event_type_counts.get(key).copied().unwrap_or(0);
    equity.soft_circuit_triggered |= count("soft_circuit") != 0;
    equity.hard_circuit_triggered |=
        count("hard_circuit_daily_loss") != 0 || count("hard_circuit_drawdown") != 0;
    let lock_file_present = run_dir
        .join("paper.lock")
        .try_exists()
        .context("check paper.lock")?;
    let hourly = hours
        .into_iter()
        .map(|(ts, accumulator)| {
            use chrono::{DateTime, Utc};
            let mut bucket = accumulator.bucket;
            let utc =
                DateTime::<Utc>::from_timestamp_millis(ts).context("invalid hour timestamp")?;
            bucket.hour_start_ts_ms = ts;
            bucket.utc_hour = utc.format("%Y-%m-%d %H:%M UTC").to_string();
            bucket.bjt_hour = utc
                .with_timezone(&crate::timeutil::bjt())
                .format("%Y-%m-%d %H:%M")
                .to_string();
            let stats = SummaryStats::compute(accumulator.fetch);
            bucket.fetch_ms_p95 = stats.p95;
            bucket.fetch_ms_max = stats.max;
            bucket.top_reject_reason = accumulator
                .rejects
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(reason, _)| reason);
            Ok(bucket)
        })
        .collect::<Result<Vec<_>>>()?;
    slowest_polls.sort_by(|a, b| {
        b.fetch_ms
            .partial_cmp(&a.fetch_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.elapsed_ms
                    .partial_cmp(&a.elapsed_ms)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.ts_ms.cmp(&b.ts_ms))
    });
    slowest_polls.truncate(5);
    let anomalies = RunAnomalies {
        slowest_polls,
        longest_poll_gap: longest_poll_gap(gap_source),
        max_drawdown_episode,
        top_error_hours: top_error_hours(&hourly),
    };
    Ok(PaperRunReport {
        run_dir: run_dir.into(),
        report_dir: PathBuf::new(),
        hourly,
        anomalies,
        strategy: meta["strategy"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| state.as_ref().and_then(|s| s.strategy.clone())),
        wall_clock: meta["wall_clock"].as_bool(),
        record_books: meta["record_books"].as_bool(),
        configured_duration_seconds: meta["duration_seconds"].as_f64(),
        configured_interval_seconds: meta["interval_seconds"].as_f64(),
        start_ts_ms,
        end_ts_ms,
        start_bjt,
        end_bjt,
        elapsed_seconds: (i128::from(end_ts_ms) - i128::from(start_ts_ms)) as f64 / 1000.0,
        clean_stop,
        stop_reason,
        lock_file_present,
        state_present: state.is_some(),
        poll_starts: count("poll_start"),
        poll_ends: count("poll_end"),
        poll_empty_count: count("poll_empty"),
        total_fetch_errors,
        fetch_ms: SummaryStats::compute(fetch),
        elapsed_ms: SummaryStats::compute(elapsed),
        poll_gap_seconds: SummaryStats::compute(gaps),
        equity,
        signals,
        open_count: count("open"),
        close_count: count("close"),
        funding_okx_count: count("funding_okx"),
        funding_hl_count: count("funding_hl"),
        funding_gap_count: count("funding_gap"),
        event_type_counts,
    })
}

impl PaperRunReport {
    fn markdown(&self) -> String {
        let number = |x: Option<f64>| x.map_or_else(|| "—".to_owned(), |v| format!("{v:.4}"));
        let equity = &self.equity;
        let mut out = format!(
            "# Paper run report\n\n{} → {} (Beijing time)\n\n| KPI | Value |\n|---|---:|\n",
            self.start_bjt, self.end_bjt
        );
        for (label, value) in [
            (
                "Strategy",
                self.strategy.clone().unwrap_or_else(|| "—".into()),
            ),
            ("Clean stop", self.clean_stop.to_string()),
            (
                "Stop reason",
                self.stop_reason.clone().unwrap_or_else(|| "—".into()),
            ),
            ("Lock file present", self.lock_file_present.to_string()),
            ("Start equity", number(equity.start_equity)),
            ("End equity", number(equity.end_equity)),
            ("Net PnL", number(equity.net_pnl)),
            ("Return %", number(equity.return_pct)),
            ("Max drawdown %", number(equity.max_drawdown_pct)),
            ("Fees", number(equity.fees_paid)),
            ("Settled funding", number(equity.funding_settled)),
            ("Spread PnL", number(equity.spread_pnl)),
            ("Unrealized PnL", number(equity.end_unrealized)),
            (
                "Opens / closes",
                format!("{} / {}", self.open_count, self.close_count),
            ),
            (
                "Soft / hard circuit",
                format!(
                    "{} / {}",
                    equity.soft_circuit_triggered, equity.hard_circuit_triggered
                ),
            ),
        ] {
            let _ = writeln!(out, "| {label} | {value} |");
        }
        let _ = writeln!(out,"\n## Poll health\n\n- Starts / ends / empty: {} / {} / {}\n- Fetch errors: {}\n\n| Metric | Min | P50 | P95 | Max | Mean |\n|---|---:|---:|---:|---:|---:|",self.poll_starts,self.poll_ends,self.poll_empty_count,self.total_fetch_errors);
        for (label, stats) in [
            ("Fetch ms", &self.fetch_ms),
            ("Elapsed ms", &self.elapsed_ms),
            ("Poll gap s", &self.poll_gap_seconds),
        ] {
            let _ = writeln!(
                out,
                "| {label} | {} | {} | {} | {} | {} |",
                number(stats.min),
                number(stats.p50),
                number(stats.p95),
                number(stats.max),
                number(stats.mean)
            );
        }
        out.push_str("\n## Hourly breakdown\n\n| UTC hour | BJT hour | Polls | Empty | Errors | Fetch p95 / max ms | Signals | Rejects | Top reject reason | Best edge bps | Coin | Opens / closes |\n|---|---|---:|---:|---:|---:|---:|---:|---|---:|---|---:|\n");
        for b in &self.hourly {
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} / {} | {} | {} | {} | {} | {} | {} / {} |",
                b.utc_hour,
                b.bjt_hour,
                b.poll_ends,
                b.poll_empty,
                b.fetch_errors,
                number(b.fetch_ms_p95),
                number(b.fetch_ms_max),
                b.signal_rows,
                b.reject_rows,
                b.top_reject_reason.as_deref().unwrap_or("—"),
                number(b.best_edge_bps),
                b.best_edge_coin.as_deref().unwrap_or("—"),
                b.opens,
                b.closes
            );
        }
        out.push_str("\n## Per coin\n\n| Coin | Rows | Long OKX edge bps | Short OKX edge bps | Best bps | Threshold min–max bps | Rows at threshold or above |\n|---|---:|---:|---:|---:|---:|---:|\n");
        for (coin, stats) in &self.signals.per_coin {
            let _ = writeln!(
                out,
                "| {coin} | {} | {} | {} | {} | {}–{} | {} |",
                stats.rows,
                number(stats.max_edge_losh_bps),
                number(stats.max_edge_lhso_bps),
                number(stats.best_edge_bps),
                number(stats.threshold_bps_min),
                number(stats.threshold_bps_max),
                stats.above_threshold_count
            );
        }
        for (title, counts) in [
            ("Signal actions", &self.signals.signal_action_counts),
            ("Signal reasons", &self.signals.signal_reason_counts),
            ("Events", &self.event_type_counts),
        ] {
            let _ = writeln!(out, "\n## {title}\n");
            for (kind, n) in counts {
                let _ = writeln!(out, "- {kind}: {n}");
            }
        }
        out.push_str("\n## Anomalies\n\n");
        if let Some(gap) = &self.anomalies.longest_poll_gap {
            let _ = writeln!(
                out,
                "- Longest poll gap: {:.2} s ({} → {})",
                gap.gap_seconds, gap.start_bjt, gap.end_bjt
            );
        } else {
            out.push_str("- Longest poll gap: —\n");
        }
        if let Some(episode) = &self.anomalies.max_drawdown_episode {
            let _ = writeln!(
                out,
                "- Max drawdown episode: {:.4}% ({} at {:.4} → {} at {:.4}). Recovery: {}",
                episode.drawdown_pct,
                episode.peak_bjt,
                episode.peak_equity,
                episode.trough_bjt,
                episode.trough_equity,
                episode.recovered_bjt.as_deref().unwrap_or("unrecovered")
            );
        } else {
            out.push_str("- Max drawdown episode: None (0% drawdown)\n");
        }
        if !self.anomalies.slowest_polls.is_empty() {
            out.push_str("\n### Slowest polls\n\n| BJT | Fetch ms | Elapsed ms | Errors |\n|---|---:|---:|---:|\n");
            for poll in &self.anomalies.slowest_polls {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} |",
                    poll.bjt,
                    number(Some(poll.fetch_ms)),
                    number(poll.elapsed_ms),
                    poll.errors
                );
            }
        }
        if !self.anomalies.top_error_hours.is_empty() {
            out.push_str("\n### Top error or empty hours\n\n| UTC hour | BJT hour | Errors | Empty | Max fetch ms | Top reject reason |\n|---|---|---:|---:|---:|---|\n");
            for hour in &self.anomalies.top_error_hours {
                let reason = hour
                    .top_reject_reason
                    .as_deref()
                    .unwrap_or("—")
                    .replace(['\r', '\n'], " ")
                    .replace('|', "&#124;");
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {} | {} |",
                    hour.utc_hour,
                    hour.bjt_hour,
                    hour.fetch_errors,
                    hour.poll_empty,
                    number(hour.fetch_ms_max),
                    reason
                );
            }
        }
        out
    }
}

#[derive(Serialize)]
pub struct PaperRunComparison {
    pub report_dir: PathBuf,
    pub runs: Vec<PaperRunReport>,
}

pub fn compare_runs(run_dirs: &[PathBuf], reports_dir: &Path) -> Result<PaperRunComparison> {
    ensure!(
        run_dirs.len() >= 2,
        "at least two paper run directories are required"
    );
    let mut runs = run_dirs
        .iter()
        .map(|dir| parse_run(dir).with_context(|| format!("summarize {}", dir.display())))
        .collect::<Result<Vec<_>>>()?;
    let report_dir = report_directory(reports_dir)?;
    let mut md=String::from("# Paper run comparison\n\n| Run | Window (BJT) | Clean Stop | Polls | Empty | Fetch Errs | Fetch p95 ms | Net PnL | Max DD % | Opens/Closes | Rejects | Best Edge bps |\n|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    let number = |value: Option<f64>| value.map_or_else(|| "—".into(), |x| format!("{x:.4}"));
    for run in &mut runs {
        run.report_dir = report_dir.clone();
        let best = run
            .hourly
            .iter()
            .filter_map(|hour| hour.best_edge_bps)
            .reduce(f64::max);
        let rejects: usize = run.hourly.iter().map(|hour| hour.reject_rows).sum();
        let name = run
            .run_dir
            .display()
            .to_string()
            .replace('|', "\\|")
            .replace(['\r', '\n'], " ");
        writeln!(
            md,
            "| {name} | {} → {} | {} | {} | {} | {} | {} | {} | {} | {}/{} | {rejects} | {} |",
            run.start_bjt,
            run.end_bjt,
            run.clean_stop,
            run.poll_ends,
            run.poll_empty_count,
            run.total_fetch_errors,
            number(run.fetch_ms.p95),
            number(run.equity.net_pnl),
            number(run.equity.max_drawdown_pct),
            run.open_count,
            run.close_count,
            number(best)
        )?;
    }
    let comparison = PaperRunComparison { report_dir, runs };
    fs::write(
        comparison.report_dir.join("paper_report_compare.json"),
        serde_json::to_vec_pretty(&comparison)?,
    )?;
    fs::write(comparison.report_dir.join("paper_report_compare.md"), md)?;
    Ok(comparison)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Result<Self> {
            let path =
                std::env::temp_dir().join(format!("hl-paper-report-{name}-{}", std::process::id()));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove isolated report test directory");
        }
    }

    const EVENTS: &str = concat!(
        "{\"type\":\"paper_start\",\"ts_ms\":1000,\"strategy\":\"hl_okx_basis\",\"wall_clock\":true,\"record_books\":true,\"duration_seconds\":4,\"interval_seconds\":2}\n",
        "{\"type\":\"poll_start\",\"ts_ms\":1000}\n",
        "{\"type\":\"poll_end\",\"ts_ms\":2000,\"errors\":2,\"fetch_ms\":100,\"elapsed_ms\":120}\n",
        "{\"type\":\"poll_start\",\"ts_ms\":3000}\n",
        "{\"type\":\"poll_empty\",\"ts_ms\":3500}\n",
        "{\"type\":\"poll_end\",\"ts_ms\":4000,\"errors\":0,\"fetch_ms\":300,\"elapsed_ms\":320}\n",
        "{\"type\":\"open\",\"ts_ms\":4000}\n",
        "{\"type\":\"close\",\"ts_ms\":4000}\n",
        "{\"type\":\"funding_okx\",\"ts_ms\":4000}\n",
        "{\"type\":\"funding_hl\",\"ts_ms\":4000}\n",
        "{\"type\":\"funding_gap\",\"ts_ms\":4000}\n",
        "{\"type\":\"paper_stop\",\"ts_ms\":5000}\n",
    );
    const EQUITY: &str = concat!(
        "ts_ms,equity,fees,funding,spread_pnl,unrealized,usdc_usdt,n_positions,soft_circuit,hard_circuit,okx_usdt,hl_usdc\n",
        "2000,100,0,0,0,0,1,0,false,false,50,50\n",
        "3000,90,1,1,0,-10,1.001,1,true,false,50,50\n",
        "4000,105,2,3,4,0,0.999,0,true,false,55,50\n",
    );
    const SIGNALS: &str = concat!(
        "ts_ms,coin,action,reason,exec_losh_bps,exec_lhso_bps,edge_losh_bps,edge_lhso_bps,threshold_bps,details_json\r\n",
        "2000,BTC,flat,below,1,2,25,-2,32,\"{\"\"note\"\":\"\"a,b\"\",\"\"n\"\":1}\"\r\n",
        "3000,BTC,enter_losh,edge,3,1,32,20,32,\"{\r\n\"\"n\"\":2}\"\r\n",
    );
    fn sample(dir: &Path) -> Result<()> {
        for (name, contents) in [
            ("events.jsonl", EVENTS),
            ("equity.csv", EQUITY),
            ("signals.csv", SIGNALS),
        ] {
            fs::write(dir.join(name), contents)?;
        }
        Ok(())
    }

    #[test]
    fn anomaly_poll_order_gaps_and_error_hours() -> Result<()> {
        use serde_json::json;

        let dir = Temp::new("anomaly-polls")?;
        sample(&dir.0)?;
        let mut events = Vec::new();
        for (ts, fetch, elapsed, errors) in [
            (1000, 90, 100, 0),
            (2000, 90, 120, 2),
            (3000, 90, 120, 0),
            (4000, 50, 500, 0),
            (5000, 100, 110, 0),
            (6000, 95, 100, 0),
            (7000, 20, 100, 0),
            (3_600_000, 10, 20, 2),
            (7_193_000, 10, 20, 3),
        ] {
            events.push(json!({"type":"poll_end","ts_ms":ts,"fetch_ms":fetch,"elapsed_ms":elapsed,"errors":errors}).to_string());
        }
        for ts in [3_600_001, 10_800_000] {
            events.push(json!({"type":"poll_empty","ts_ms":ts}).to_string());
        }
        let path = dir.0.join("events.jsonl");
        fs::write(&path, events.join("\n"))?;
        let report = parse_run(&dir.0)?;
        let anomalies = &report.anomalies;
        let order: Vec<_> = anomalies.slowest_polls.iter().map(|p| p.ts_ms).collect();
        assert_eq!(order, [5000, 6000, 2000, 3000, 1000]);
        let gap = anomalies.longest_poll_gap.as_ref().unwrap();
        assert_eq!(
            (gap.start_ts_ms, gap.end_ts_ms, gap.gap_seconds),
            (7000, 3_600_000, 3593.0)
        );
        assert_eq!(gap.start_bjt, bjt_full(7000));
        assert_eq!(gap.end_bjt, bjt_full(3_600_000));
        let hours: Vec<_> = anomalies
            .top_error_hours
            .iter()
            .map(|h| (h.utc_hour.as_str(), h.fetch_errors, h.poll_empty))
            .collect();
        assert_eq!(
            hours,
            [
                ("1970-01-01 01:00 UTC", 5, 1),
                ("1970-01-01 00:00 UTC", 2, 0),
                ("1970-01-01 03:00 UTC", 0, 1),
            ]
        );
        let markdown = report.markdown();
        for text in [
            "## Anomalies",
            "3593.00 s",
            "### Slowest polls",
            "### Top error or empty hours",
        ] {
            assert!(markdown.contains(text));
        }
        fs::write(&path, &events[0])?;
        assert!(parse_run(&dir.0)?.anomalies.longest_poll_gap.is_none());
        fs::write(&path, format!("{}\n{{\"type\":\"heartbeat\",\"ts_ms\":1000}}\n{{\"type\":\"heartbeat\",\"ts_ms\":3500}}", events[0]))?;
        assert_eq!(
            parse_run(&dir.0)?
                .anomalies
                .longest_poll_gap
                .unwrap()
                .gap_seconds,
            2.5
        );
        Ok(())
    }

    #[test]
    fn drawdown_episode_recovery_and_equal_troughs() -> Result<()> {
        let dir = Temp::new("anomaly-equity")?;
        sample(&dir.0)?;
        let path = dir.0.join("equity.csv");
        for (values, recovered) in [
            (&[100, 110, 90, 90, 109, 110, 120][..], Some(6000)),
            (&[100, 110, 90, 90, 109][..], None),
            (&[100, 110, 120][..], None),
        ] {
            let mut csv = format!("{}\n", EQUITY.lines().next().unwrap());
            for (index, value) in values.iter().enumerate() {
                writeln!(
                    csv,
                    "{},{value},0,0,0,0,1,0,false,false,50,50",
                    (index + 1) * 1000
                )?;
            }
            fs::write(&path, csv)?;
            let run = parse_run(&dir.0)?;
            if values.len() == 3 {
                assert!(run.anomalies.max_drawdown_episode.is_none());
                assert!(run.markdown().contains("None (0% drawdown)"));
                continue;
            }
            if recovered.is_none() {
                assert!(run.markdown().contains("unrecovered"));
            }
            let episode = run.anomalies.max_drawdown_episode.unwrap();
            assert_eq!((episode.peak_ts_ms, episode.peak_equity), (2000, 110.0));
            assert_eq!((episode.trough_ts_ms, episode.trough_equity), (3000, 90.0));
            assert_eq!(episode.drawdown_pct, (110.0 - 90.0) / 110.0 * 100.0);
            assert_eq!(episode.recovered_ts_ms, recovered);
            assert_eq!(episode.recovered_bjt, recovered.map(bjt_full));
        }
        Ok(())
    }

    #[test]
    fn hourly_diagnostics_and_comparison() -> Result<()> {
        let dir = Temp::new("hourly")?;
        let other = Temp::new("other")?;
        sample(&dir.0)?;
        fs::write(dir.0.join("events.jsonl"),format!("{EVENTS}{{\"type\":\"poll_end\",\"ts_ms\":3600000,\"errors\":4,\"fetch_ms\":40}}\n"))?;
        fs::write(dir.0.join("signals.csv"),format!("{SIGNALS}3600000,ETH,reject,stale,1,2,7,9,32,{{}}\r\n3600001,BTC,reject,stale,1,2,5,8,32,{{}}\r\n3600002,SOL,reject,depth,1,2,5,6,32,{{}}\r\n"))?;
        let output = dir.0.join("compare");
        let inputs = [dir.0.clone(), other.0.clone()];
        assert!(compare_runs(&inputs, &output).is_err());
        assert!(!output.exists());
        sample(&other.0)?;
        let comparison = compare_runs(&inputs, &output)?;
        let hours = &comparison.runs[0].hourly;
        assert_eq!(hours.len(), 2);
        assert_eq!(
            (
                hours[0].poll_ends,
                hours[0].poll_empty,
                hours[0].fetch_ms_p95
            ),
            (2, 1, Some(290.))
        );
        let second = &hours[1];
        assert_eq!(second.hour_start_ts_ms, 3600000);
        assert_eq!(second.utc_hour, "1970-01-01 01:00 UTC");
        assert_eq!(second.bjt_hour, "1970-01-01 09:00");
        assert_eq!(
            (second.poll_ends, second.fetch_errors, second.fetch_ms_p95),
            (1, 4, Some(40.))
        );
        assert_eq!(
            (
                second.signal_rows,
                second.reject_rows,
                second.top_reject_reason.as_deref()
            ),
            (3, 3, Some("stale"))
        );
        assert_eq!(
            (second.best_edge_coin.as_deref(), second.best_edge_bps),
            (Some("ETH"), Some(9.))
        );
        let json: Value = serde_json::from_slice(&fs::read(
            comparison.report_dir.join("paper_report_compare.json"),
        )?)?;
        assert_eq!(json, serde_json::to_value(&comparison)?);
        assert!(
            fs::read_to_string(comparison.report_dir.join("paper_report_compare.md"))?
                .contains("Fetch p95 ms")
        );
        Ok(())
    }

    #[test]
    fn stop_reason_supports_enriched_and_legacy_events() -> Result<()> {
        let dir = Temp::new("stop-reason")?;
        sample(&dir.0)?;
        let legacy = parse_run(&dir.0)?;
        assert_eq!(legacy.stop_reason, None);
        assert!(legacy.markdown().contains("| Stop reason | — |"));
        let events = dir.0.join("events.jsonl");
        let log = fs::read_to_string(&events)?.replace(
            r#""type":"paper_stop","ts_ms":5000"#,
            r#""type":"paper_stop","ts_ms":5000,"reason":"signal""#,
        );
        fs::write(events, log)?;
        let enriched = parse_run(&dir.0)?;
        assert_eq!(enriched.stop_reason.as_deref(), Some("signal"));
        assert!(enriched.markdown().contains("| Stop reason | signal |"));
        Ok(())
    }

    #[test]
    fn summarize_kpis_and_rfc4180_signals() -> Result<()> {
        let dir = Temp::new("valid")?;
        sample(&dir.0)?;
        let cfg = crate::config::load_config(None)?;
        let engine = super::super::engine::Engine::new(cfg, None, 1000)?;
        let mut state = engine.state;
        state.portfolio.fees = 2.5;
        state.risk.hard_circuit = true;
        fs::write(dir.0.join("state.json"), serde_json::to_vec(&state)?)?;
        fs::write(dir.0.join("paper.lock"), "test")?;
        let report = summarize_run(&dir.0, &dir.0.join("reports"))?;
        assert!(report.clean_stop && report.state_present && report.lock_file_present);
        assert_eq!(
            (report.start_ts_ms, report.end_ts_ms, report.elapsed_seconds),
            (1000, 5000, 4.)
        );
        assert_eq!(
            (
                report.poll_starts,
                report.poll_ends,
                report.poll_empty_count,
                report.total_fetch_errors
            ),
            (2, 2, 1, 2)
        );
        assert_eq!(
            (
                report.fetch_ms.min,
                report.fetch_ms.p50,
                report.fetch_ms.p95,
                report.fetch_ms.max,
                report.fetch_ms.mean
            ),
            (Some(100.), Some(200.), Some(290.), Some(300.), Some(200.))
        );
        assert_eq!(report.elapsed_ms.p95, Some(310.));
        assert_eq!(report.poll_gap_seconds.p95, Some(2.));
        assert_eq!(
            (
                report.open_count,
                report.close_count,
                report.funding_okx_count,
                report.funding_hl_count,
                report.funding_gap_count
            ),
            (1, 1, 1, 1, 1)
        );
        let equity = &report.equity;
        assert_eq!(
            (
                equity.equity_rows,
                equity.start_equity,
                equity.end_equity,
                equity.min_equity,
                equity.max_equity
            ),
            (3, Some(100.), Some(105.), Some(90.), Some(105.))
        );
        assert_eq!(
            (
                equity.net_pnl,
                equity.return_pct,
                equity.max_drawdown_pct,
                equity.fees_paid
            ),
            (Some(5.), Some(5.), Some(10.), Some(2.5))
        );
        assert_eq!(
            (equity.fx_min, equity.fx_max, equity.end_unrealized),
            (Some(0.999), Some(1.001), Some(0.))
        );
        assert!(equity.soft_circuit_triggered && equity.hard_circuit_triggered);
        assert_eq!(equity.unresolved_exposure, Some(false));
        assert_eq!(report.signals.signal_rows, 2);
        let btc = &report.signals.per_coin["BTC"];
        assert_eq!(
            (
                btc.rows,
                btc.above_threshold_count,
                btc.best_edge_bps,
                btc.max_edge_lhso_bps,
                btc.max_exec_losh_bps,
                btc.threshold_bps_max
            ),
            (2, 1, Some(32.), Some(20.), Some(3.), Some(32.))
        );
        assert_eq!(btc.reason_counts["below"], 1);
        let json: Value =
            serde_json::from_slice(&fs::read(report.report_dir.join("paper_report.json"))?)?;
        assert_eq!(json, serde_json::to_value(&report)?);
        assert!(
            fs::read_to_string(report.report_dir.join("paper_report.md"))?
                .contains("## Poll health")
        );
        Ok(())
    }

    #[test]
    fn fail_closed_before_creating_output() -> Result<()> {
        let dir = Temp::new("invalid")?;
        let output = dir.0.join("reports");
        assert!(summarize_run(&dir.0.join("missing"), &output).is_err());
        assert!(summarize_run(&dir.0, &output).is_err());
        sample(&dir.0)?;
        for name in ["events.jsonl", "equity.csv", "signals.csv"] {
            fs::remove_file(dir.0.join(name))?;
            assert!(summarize_run(&dir.0, &output).is_err());
            assert!(!output.exists());
            sample(&dir.0)?;
        }
        for (name, body, error) in [
            ("events.jsonl", "", "empty"),
            (
                "events.jsonl",
                "{\"type\":\"start\",\"ts_ms\":1}\n{",
                "line 2",
            ),
            ("equity.csv", "ts_ms,equity\n", "missing header"),
            (
                "equity.csv",
                &format!("{EQUITY}5000,1\n"),
                "incorrect CSV column count",
            ),
            (
                "signals.csv",
                &format!("{SIGNALS}5000,BTC,flat,below,1,2,3,4,32,\""),
                "unterminated",
            ),
            ("state.json", "{", "invalid state.json"),
        ] {
            fs::write(dir.0.join(name), body)?;
            let err = summarize_run(&dir.0, &output)
                .err()
                .expect("corrupt run accepted");
            assert!(format!("{err:#}").contains(error), "{err:#}");
            assert!(!output.exists());
            sample(&dir.0)?;
        }
        fs::remove_file(dir.0.join("state.json"))?;
        assert!(!summarize_run(&dir.0, &output)?.state_present);
        Ok(())
    }
}
