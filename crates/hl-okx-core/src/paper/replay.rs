//! Offline replay through the same engine used by paper mode.
use super::{
    engine::Engine,
    record::{read_frames, RecordedFrame},
    runtime::{csv_row, display},
};
use crate::{download::report_directory, universe::is_banned_from_cfg, Config};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
};

type Counts = BTreeMap<String, usize>;

#[derive(Default, Serialize)]
pub struct CoinReplayStats {
    pub frames_seen: usize,
    pub max_long_okx_edge_bps: Option<f64>,
    pub max_short_okx_edge_bps: Option<f64>,
    pub max_abs_funding_spread_bps: Option<f64>,
    pub closed_trades: usize,
    pub open_at_end: bool,
}

#[derive(Serialize)]
pub struct ReplaySummary {
    pub input_path: PathBuf,
    pub input_paths: Vec<PathBuf>,
    pub sessions: usize,
    pub window_start_ms: Option<i64>,
    pub window_end_ms: Option<i64>,
    pub report_dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equity_csv: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trades_csv: Option<PathBuf>,
    pub strategy: String,
    pub schema_version: u32,
    pub frames: usize,
    pub empty_frames: usize,
    pub start_ts_ms: i64,
    pub end_ts_ms: i64,
    pub duration_seconds: f64,
    pub start_equity: f64,
    pub end_equity: Option<f64>,
    pub net_pnl: Option<f64>,
    pub return_pct: Option<f64>,
    pub max_drawdown_pct: f64,
    pub peak_equity: f64,
    pub closed_trades: usize,
    pub open_positions_at_end: usize,
    pub fees_paid: f64,
    pub funding_settled: f64,
    pub realized_pnl: f64,
    pub unrealized_pnl: Option<f64>,
    pub pending_okx_funding_count: usize,
    pub pending_hl_funding_count: usize,
    pub daily_soft_halt: bool,
    pub daily_hard_halt: bool,
    pub drawdown_halt: bool,
    pub unresolved_exposure: bool,
    pub signal_action_counts: Counts,
    pub signal_reason_counts: Counts,
    pub event_type_counts: Counts,
    pub per_coin: BTreeMap<String, CoinReplayStats>,
}

fn count(counts: &mut Counts, value: String) {
    *counts.entry(value).or_default() += 1;
}

fn maximum(target: &mut Option<f64>, value: Option<f64>) {
    if let Some(x) = value {
        *target = Some(target.map_or(x, |old| old.max(x)));
    }
}

pub fn replay(cfg: Config, input: &Path, reports_dir: &Path) -> Result<ReplaySummary> {
    replay_many(cfg, &[input.to_owned()], reports_dir, None, None)
}

pub fn replay_many(
    cfg: Config,
    inputs: &[PathBuf],
    reports_dir: &Path,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
) -> Result<ReplaySummary> {
    replay_with_options(
        cfg,
        inputs,
        reports_dir,
        ReplayOptions {
            start_ms,
            end_ms,
            ..Default::default()
        },
    )
}

/// Optional bounds and artifact exports for a replay.
#[derive(Clone, Copy, Default)]
pub struct ReplayOptions {
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub export_csv: bool,
}

pub fn replay_with_options(
    cfg: Config,
    inputs: &[PathBuf],
    reports_dir: &Path,
    options: ReplayOptions,
) -> Result<ReplaySummary> {
    let recording = Recording::read(inputs, options.start_ms, options.end_ms)?;
    let mut csv = options.export_csv.then(ReplayCsv::new);
    let mut summary = evaluate_recording(cfg, &recording, csv.as_mut())?;
    summary.report_dir = report_directory(reports_dir)?;
    if let Some(csv) = csv {
        csv.write(&mut summary, "")?;
    }
    fs::write(
        summary.report_dir.join("replay_l2.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    fs::write(summary.report_dir.join("replay_l2.md"), summary.markdown())?;
    Ok(summary)
}

struct Recording<'a> {
    inputs: &'a [PathBuf],
    window_start_ms: Option<i64>,
    window_end_ms: Option<i64>,
    frames: Vec<(usize, RecordedFrame)>,
}

impl<'a> Recording<'a> {
    fn read(inputs: &'a [PathBuf], start_ms: Option<i64>, end_ms: Option<i64>) -> Result<Self> {
        ensure!(
            !inputs.is_empty(),
            "at least one recording input is required"
        );
        ensure!(
            start_ms.zip(end_ms).is_none_or(|(start, end)| start <= end),
            "start-ms cannot exceed end-ms"
        );
        let mut frames = Vec::new();
        let mut previous = None;
        for (session, input) in inputs.iter().enumerate() {
            let file =
                File::open(input).with_context(|| format!("open recording {}", input.display()))?;
            let mut has_frames = false;
            for (index, frame) in read_frames(BufReader::new(file)).enumerate() {
                let frame = frame.with_context(|| format!("read recording {}", input.display()))?;
                ensure!(
                    previous.is_none_or(|ts| frame.ts_ms > ts),
                    "non-increasing timestamp at frame {} in {}: {}{}",
                    index + 1,
                    input.display(),
                    frame.ts_ms,
                    if index == 0 {
                        " (input sessions overlap or are out of chronological order)"
                    } else {
                        ""
                    }
                );
                has_frames = true;
                previous = Some(frame.ts_ms);
                if start_ms.is_none_or(|start| frame.ts_ms >= start)
                    && end_ms.is_none_or(|end| frame.ts_ms <= end)
                {
                    frames.push((session, frame));
                }
            }
            ensure!(
                has_frames,
                "recording contains 0 frames: {}",
                input.display()
            );
        }
        ensure!(
            !frames.is_empty(),
            "recording contains 0 frames in selected window"
        );
        Ok(Self {
            inputs,
            window_start_ms: start_ms,
            window_end_ms: end_ms,
            frames,
        })
    }
}

const EQUITY_HEADER: &str = "ts_ms,bjt,utc,equity,drawdown_pct,fees,funding,spread_pnl,unrealized,okx_usdt,hl_usdc,usdc_usdt,open_positions,soft_circuit,hard_circuit";
const TRADES_HEADER: &str =
    "ts_ms,bjt,utc,event_type,coin,direction,qty,okx_px,hl_px,fee,spread_pnl,funding_amount,reason";

struct ReplayCsv {
    equity: String,
    trades: String,
}

fn csv_stamp(ts: i64) -> [String; 3] {
    let clock = crate::timeutil::clocks(ts);
    [
        ts.to_string(),
        display(&clock["beijing"]),
        display(&clock["utc"]),
    ]
}

impl ReplayCsv {
    fn new() -> Self {
        Self {
            equity: format!("{EQUITY_HEADER}\n"),
            trades: format!("{TRADES_HEADER}\n"),
        }
    }

    fn capture(
        &mut self,
        engine: &Engine,
        ts: i64,
        equity: Option<f64>,
        unrealized: Option<f64>,
        peak: f64,
    ) {
        let stamp = csv_stamp(ts);
        let wallet = &engine.state.portfolio;
        let risk = &engine.state.risk;
        let optional = |v: Option<f64>| v.map(|n| n.to_string()).unwrap_or_default();
        let drawdown = equity
            .filter(|_| peak > 0.)
            .map(|v| (peak - v) / peak * 100.);
        let row = stamp.clone().into_iter().chain([
            optional(equity),
            optional(drawdown),
            wallet.fees.to_string(),
            wallet.funding.to_string(),
            wallet.spread_pnl.to_string(),
            optional(unrealized),
            wallet.okx_usdt.to_string(),
            wallet.hl_usdc.to_string(),
            engine.fx.to_string(),
            wallet.positions.len().to_string(),
            risk.soft_circuit.to_string(),
            risk.hard_circuit.to_string(),
        ]);
        let _ = writeln!(self.equity, "{}", csv_row(row));
        let mut execution: Option<&Value> = None;
        for event in &engine.events {
            let kind = event["type"].as_str().unwrap_or_default();
            if kind == "exec" {
                execution = Some(event);
                continue;
            }
            if !matches!(
                kind,
                "open" | "close" | "funding_okx" | "funding_hl" | "funding_gap"
            ) {
                continue;
            }
            let mut direction = display(&event["direction"]);
            let mut qty = display(&event["qty"]);
            let mut okx_px = display(&event["paper_mark"]);
            let mut hl_px = display(&event["paper_oracle"]);
            let mut fee = String::new();
            let mut reason = display(&event["reason"]);
            if matches!(kind, "open" | "close") {
                if let Some(exec) = execution
                    .take()
                    .filter(|exec| exec["coin"] == event["coin"])
                {
                    if let Some(fills) = exec["fills"].as_array() {
                        let okx = fills.iter().find(|f| f["venue"] == "okx");
                        let hl = fills.iter().find(|f| f["venue"] == "hl");
                        if let (Some(okx), Some(hl)) = (okx, hl) {
                            okx_px = display(&okx["px"]);
                            hl_px = display(&hl["px"]);
                            qty = display(&okx["qty"]);
                            fee = optional(
                                okx["fee"]
                                    .as_f64()
                                    .zip(hl["fee"].as_f64())
                                    .map(|(o, h)| o + h * engine.fx),
                            );
                            if kind == "close" {
                                direction =
                                    if okx["buy"] == false { "losh" } else { "lhso" }.into();
                            }
                        }
                    }
                    if reason.is_empty() {
                        reason = display(&exec["reason"]);
                    }
                }
            }
            let row = stamp.clone().into_iter().chain([
                kind.into(),
                display(&event["coin"]),
                direction,
                qty,
                okx_px,
                hl_px,
                fee,
                display(&event["spread"]),
                display(&event["amount"]),
                reason,
            ]);
            let _ = writeln!(self.trades, "{}", csv_row(row));
        }
    }

    fn write(self, summary: &mut ReplaySummary, suffix: &str) -> Result<()> {
        let equity = summary
            .report_dir
            .join(format!("replay_equity{suffix}.csv"));
        let trades = summary
            .report_dir
            .join(format!("replay_trades{suffix}.csv"));
        fs::write(&equity, self.equity)?;
        fs::write(&trades, self.trades)?;
        summary.equity_csv = Some(equity);
        summary.trades_csv = Some(trades);
        Ok(())
    }
}

fn evaluate_recording(
    cfg: Config,
    recording: &Recording<'_>,
    mut csv: Option<&mut ReplayCsv>,
) -> Result<ReplaySummary> {
    let (_, first) = recording
        .frames
        .first()
        .context("recording contains 0 frames")?;
    let start_ts_ms = first.ts_ms;
    let schema_version = first.schema_version;
    let mut engine = Engine::new(cfg, None, start_ts_ms)?;
    let start_equity = engine.cfg.capital_usd;
    let mut peak_equity = start_equity;
    let mut max_drawdown_pct = 0.0_f64;
    let mut end_equity = Some(start_equity);
    let mut unrealized_pnl = Some(0.0);
    let mut previous = None;
    let mut empty_frames = 0;
    let mut frame_count = 0;
    let mut per_coin: BTreeMap<String, CoinReplayStats> = BTreeMap::new();
    let mut signal_action_counts = Counts::new();
    let mut signal_reason_counts = Counts::new();
    let mut event_type_counts = Counts::new();
    let mut current_session = None;
    for (index, (session, frame)) in recording.frames.iter().enumerate() {
        if current_session != Some(*session) {
            engine.clear_confirmation();
            current_session = Some(*session);
        }
        previous = Some(frame.ts_ms);
        frame_count += 1;
        if frame.markets.is_empty() {
            empty_frames += 1;
            engine.clear_confirmation();
            continue;
        }
        for (coin, market) in &frame.markets {
            let snap = &market.snap;
            ensure!(
                coin == &snap.coin && !is_banned_from_cfg(coin, &engine.cfg),
                "invalid or blacklisted market at frame {}",
                index + 1
            );
            let stats = per_coin.entry(coin.clone()).or_default();
            stats.frames_seen += 1;
            maximum(
                &mut stats.max_abs_funding_spread_bps,
                snap.okx_funding_rate
                    .zip(snap.hl_funding_hourly)
                    .map(|(okx, hl)| (okx - hl).abs() * 10_000.0),
            );
        }
        engine
            .step(&frame.markets, frame.ts_ms)
            .with_context(|| format!("engine step at frame {}", index + 1))?;
        end_equity = engine.equity(&frame.markets);
        unrealized_pnl = engine.unreal(&frame.markets);
        if let Some(equity) = end_equity {
            peak_equity = peak_equity.max(equity);
            if peak_equity > 0.0 {
                max_drawdown_pct =
                    max_drawdown_pct.max((peak_equity - equity) / peak_equity * 100.0);
            }
        }
        if let Some(csv) = csv.as_deref_mut() {
            csv.capture(
                &engine,
                frame.ts_ms,
                end_equity,
                unrealized_pnl,
                peak_equity,
            );
        }
        for (coin, decision) in engine.signals.drain(..) {
            let stats = per_coin.entry(coin).or_default();
            maximum(
                &mut stats.max_long_okx_edge_bps,
                decision.detail_f64("edge_losh_bps"),
            );
            maximum(
                &mut stats.max_short_okx_edge_bps,
                decision.detail_f64("edge_lhso_bps"),
            );
            count(&mut signal_action_counts, decision.action);
            count(&mut signal_reason_counts, decision.reason);
        }
        for event in engine.events.drain(..) {
            if let Some(kind) = event["type"].as_str() {
                count(&mut event_type_counts, kind.to_owned());
                if kind == "close" {
                    let coin = event["coin"].as_str().context("close event missing coin")?;
                    per_coin.entry(coin.into()).or_default().closed_trades += 1;
                }
            }
        }
    }
    let end_ts_ms = previous.unwrap_or(start_ts_ms);
    let wallet = &engine.state.portfolio;
    for coin in wallet.positions.keys() {
        per_coin.entry(coin.clone()).or_default().open_at_end = true;
    }
    let risk = &engine.state.risk;
    let net_pnl = end_equity.map(|equity| equity - start_equity);
    Ok(ReplaySummary {
        input_path: recording.inputs[0].clone(),
        input_paths: recording.inputs.to_vec(),
        sessions: recording.inputs.len(),
        window_start_ms: recording.window_start_ms,
        window_end_ms: recording.window_end_ms,
        report_dir: PathBuf::new(),
        equity_csv: None,
        trades_csv: None,
        strategy: engine.cfg.strategy.clone(),
        schema_version,
        frames: frame_count,
        empty_frames,
        start_ts_ms,
        end_ts_ms,
        duration_seconds: (i128::from(end_ts_ms) - i128::from(start_ts_ms)) as f64 / 1000.0,
        start_equity,
        end_equity,
        net_pnl,
        return_pct: net_pnl.map(|x| x / start_equity * 100.0),
        max_drawdown_pct,
        peak_equity,
        closed_trades: event_type_counts.get("close").copied().unwrap_or(0),
        open_positions_at_end: wallet.positions.len(),
        fees_paid: wallet.fees,
        funding_settled: wallet.funding,
        realized_pnl: wallet.spread_pnl + wallet.funding - wallet.fees,
        unrealized_pnl,
        pending_okx_funding_count: engine.state.pending_okx_len(),
        pending_hl_funding_count: engine.state.pending_hl_len(),
        daily_soft_halt: false, // The engine has a soft drawdown circuit only.
        daily_hard_halt: risk.hard_circuit
            && event_type_counts.contains_key("hard_circuit_daily_loss"),
        drawdown_halt: risk.soft_circuit || event_type_counts.contains_key("hard_circuit_drawdown"),
        unresolved_exposure: !engine.state.residuals.is_empty(),
        signal_action_counts,
        signal_reason_counts,
        event_type_counts,
        per_coin,
    })
}

fn input_header(inputs: &[PathBuf], start: Option<i64>, end: Option<i64>) -> String {
    let bound = |value: Option<i64>| value.map_or_else(|| "unbounded".into(), |ms| ms.to_string());
    let mut out = format!(
        "Sessions: {}\n\nInclusive window (ms): {} to {}\n\nInputs:\n",
        inputs.len(),
        bound(start),
        bound(end)
    );
    for path in inputs {
        let _ = writeln!(out, "- `{}`", path.display());
    }
    out.push('\n');
    out
}

impl ReplaySummary {
    fn markdown(&self) -> String {
        let value = |x: Option<f64>| x.map_or_else(|| "unknown".into(), |v| format!("{v:.6}"));
        let mut out = format!(
            "# Offline L2 replay\n\nStrategy `{}`\n\n{}| KPI | Value |\n|---|---:|\n",
            self.strategy,
            input_header(&self.input_paths, self.window_start_ms, self.window_end_ms)
        );
        for (key, val) in [
            ("Frames", self.frames.to_string()),
            ("Empty frames", self.empty_frames.to_string()),
            ("Start equity", value(Some(self.start_equity))),
            ("End equity", value(self.end_equity)),
            ("Net PnL", value(self.net_pnl)),
            ("Return %", value(self.return_pct)),
            ("Peak equity", value(Some(self.peak_equity))),
            ("Max drawdown %", value(Some(self.max_drawdown_pct))),
            ("Closed trades", self.closed_trades.to_string()),
            ("Open positions", self.open_positions_at_end.to_string()),
            ("Fees", value(Some(self.fees_paid))),
            ("Settled funding", value(Some(self.funding_settled))),
            ("Realized PnL", value(Some(self.realized_pnl))),
            ("Unrealized PnL", value(self.unrealized_pnl)),
        ] {
            let _ = writeln!(out, "| {key} | {val} |");
        }
        let _ = writeln!(out,"\n## Risk status\n\n- Daily soft halt: {}\n- Daily hard halt: {}\n- Drawdown halt: {}\n- Unresolved exposure: {}\n- Pending funding (OKX / HL): {} / {}",
            self.daily_soft_halt,self.daily_hard_halt,self.drawdown_halt,self.unresolved_exposure,
            self.pending_okx_funding_count,self.pending_hl_funding_count);
        out.push_str("\n## Per coin\n\n| Coin | Frames | Long OKX edge bps | Short OKX edge bps | Raw funding spread bps | Closed | Open |\n|---|---:|---:|---:|---:|---:|---|\n");
        for (coin, s) in &self.per_coin {
            let _ = writeln!(
                out,
                "| {coin} | {} | {} | {} | {} | {} | {} |",
                s.frames_seen,
                value(s.max_long_okx_edge_bps),
                value(s.max_short_okx_edge_bps),
                value(s.max_abs_funding_spread_bps),
                s.closed_trades,
                s.open_at_end
            );
        }
        for (title, counts) in [
            ("Signal actions", &self.signal_action_counts),
            ("Signal reasons", &self.signal_reason_counts),
            ("Events", &self.event_type_counts),
        ] {
            let _ = writeln!(out, "\n## {title}\n");
            for (key, n) in counts {
                let _ = writeln!(out, "- {key}: {n}");
            }
        }
        out
    }
}

const BATCH_STRATEGIES: &[&str] = &["hl_okx_basis", "funding_carry", "patient_funding_carry"];

#[derive(Serialize)]
pub struct ReplayBatchSummary {
    pub report_dir: PathBuf,
    pub input_path: PathBuf,
    pub input_paths: Vec<PathBuf>,
    pub sessions: usize,
    pub window_start_ms: Option<i64>,
    pub window_end_ms: Option<i64>,
    pub runs: Vec<ReplayBatchRun>,
}

#[derive(Serialize)]
pub struct ReplayBatchRun {
    pub entry_gate_bps: f64,
    pub alt_entry_gate_bps: Option<f64>,
    #[serde(flatten)]
    pub outcome: ReplaySummary,
}

pub fn replay_batch(
    cfg: Config,
    input: &Path,
    reports_dir: &Path,
    compare_strategies: bool,
    grid: Option<&str>,
) -> Result<ReplayBatchSummary> {
    replay_batch_many(
        cfg,
        &[input.to_owned()],
        reports_dir,
        compare_strategies,
        grid,
        None,
        None,
    )
}

// Keep the owning signature for existing callers.
#[allow(clippy::needless_pass_by_value)]
pub fn replay_batch_many(
    cfg: Config,
    inputs: &[PathBuf],
    reports_dir: &Path,
    compare_strategies: bool,
    grid: Option<&str>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
) -> Result<ReplayBatchSummary> {
    replay_batch_with_options(
        &cfg,
        inputs,
        reports_dir,
        compare_strategies,
        grid,
        ReplayOptions {
            start_ms,
            end_ms,
            ..Default::default()
        },
    )
}

pub fn replay_batch_with_options(
    cfg: &Config,
    inputs: &[PathBuf],
    reports_dir: &Path,
    compare_strategies: bool,
    grid: Option<&str>,
    options: ReplayOptions,
) -> Result<ReplayBatchSummary> {
    use crate::{
        config::param_f64,
        risk::{assert_shared_caps, round_trip_hurdle_bps},
    };
    let grid = grid
        .map(|csv| {
            let mut values = csv
                .split(',')
                .map(|cell| {
                    let value: f64 = cell
                        .trim()
                        .parse()
                        .with_context(|| format!("invalid entry-bps-grid value {cell:?}"))?;
                    ensure!(value.is_finite(), "entry-bps-grid values must be finite");
                    Ok(value)
                })
                .collect::<Result<Vec<_>>>()?;
            values.sort_by(f64::total_cmp);
            values.dedup();
            Ok::<_, anyhow::Error>(values)
        })
        .transpose()?;
    let strategies = if compare_strategies {
        BATCH_STRATEGIES
    } else {
        &[cfg.strategy.as_str()]
    };
    let mut setups = Vec::new();
    for &strategy in strategies {
        ensure!(
            BATCH_STRATEGIES.contains(&strategy),
            "entry grid is unsupported for {strategy}"
        );
        let basis = strategy == "hl_okx_basis";
        let params = cfg.params(strategy);
        let effective = if basis {
            cfg.fees.major_entry_threshold_bps
        } else {
            round_trip_hurdle_bps(cfg, Some(&params))?
        };
        let floor = if basis {
            effective.max(32.0)
        } else {
            effective
                .max(27.0)
                .max(param_f64(&params, "entry_funding_bps").unwrap_or(27.0))
        };
        for gate in grid.as_deref().unwrap_or(&[effective]) {
            let mut tuned = cfg.clone();
            tuned.strategy = strategy.into();
            if grid.is_some() {
                ensure!(
                    *gate >= floor,
                    "entry-bps-grid {gate} is below locked floor {floor} bps for {strategy}"
                );
                if basis {
                    tuned.fees.major_entry_threshold_bps = *gate;
                    tuned.fees.alt_entry_threshold_bps =
                        tuned.fees.alt_entry_threshold_bps.max(40.0).max(*gate);
                } else {
                    tuned
                        .params_mut(strategy)
                        .insert("min_cover_bps".into(), serde_json::json!(gate));
                }
            }
            assert_shared_caps(&tuned)?;
            let alt = basis.then_some(tuned.fees.alt_entry_threshold_bps);
            setups.push((tuned, *gate, alt));
        }
    }
    let recording = Recording::read(inputs, options.start_ms, options.end_ms)?;
    let mut outcomes = Vec::new();
    for (tuned, entry_gate_bps, alt_entry_gate_bps) in setups {
        let mut csv = options.export_csv.then(ReplayCsv::new);
        let outcome = evaluate_recording(tuned, &recording, csv.as_mut())?;
        outcomes.push((
            ReplayBatchRun {
                entry_gate_bps,
                alt_entry_gate_bps,
                outcome,
            },
            csv,
        ));
    }
    let report_dir = report_directory(reports_dir)?;
    let mut runs = Vec::with_capacity(outcomes.len());
    for (mut run, csv) in outcomes {
        run.outcome.report_dir = report_dir.clone();
        if let Some(csv) = csv {
            // Strategy names are from BATCH_STRATEGIES; gates are finite and deduplicated.
            let suffix = format!("_{}_{}", run.outcome.strategy, run.entry_gate_bps);
            csv.write(&mut run.outcome, &suffix)?;
        }
        runs.push(run);
    }
    let batch = ReplayBatchSummary {
        report_dir,
        input_path: recording.inputs[0].clone(),
        input_paths: recording.inputs.to_vec(),
        sessions: recording.inputs.len(),
        window_start_ms: recording.window_start_ms,
        window_end_ms: recording.window_end_ms,
        runs,
    };
    let mut md=format!("# Offline L2 strategy comparison\n\n{}| Strategy | Entry Gate bps | End Equity | Net PnL | Return % | Max DD % | Trades | Open | Fees | Funding | Realized | Halts |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|\n",input_header(&batch.input_paths,batch.window_start_ms,batch.window_end_ms));
    let number = |x: Option<f64>| x.map_or_else(|| "—".into(), |v| format!("{v:.6}"));
    for run in &batch.runs {
        let s = &run.outcome;
        let gate = run.alt_entry_gate_bps.map_or_else(
            || run.entry_gate_bps.to_string(),
            |alt| format!("{} / {alt} (alt)", run.entry_gate_bps),
        );
        let halts = [
            (s.daily_soft_halt, "daily soft"),
            (s.daily_hard_halt, "daily hard"),
            (s.drawdown_halt, "drawdown"),
            (s.unresolved_exposure, "unresolved exposure"),
        ]
        .into_iter()
        .filter_map(|(active, name)| active.then_some(name))
        .collect::<Vec<_>>()
        .join(", ");
        writeln!(
            md,
            "| {} | {gate} | {} | {} | {} | {:.6} | {} | {} | {:.6} | {:.6} | {:.6} | {} |",
            s.strategy,
            number(s.end_equity),
            number(s.net_pnl),
            number(s.return_pct),
            s.max_drawdown_pct,
            s.closed_trades,
            s.open_positions_at_end,
            s.fees_paid,
            s.funding_settled,
            s.realized_pnl,
            if halts.is_empty() { "none" } else { &halts }
        )?;
    }
    fs::write(
        batch.report_dir.join("replay_l2_compare.json"),
        serde_json::to_vec_pretty(&batch)?,
    )?;
    fs::write(batch.report_dir.join("replay_l2_compare.md"), md)?;
    Ok(batch)
}
