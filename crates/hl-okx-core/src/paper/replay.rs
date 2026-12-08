//! Offline replay through the same engine used by paper mode.
use super::{engine::Engine, record::read_frames};
use crate::{download::report_directory, universe::is_banned_from_cfg, Config};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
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
    pub report_dir: PathBuf,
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
    let file = File::open(input).with_context(|| format!("open recording {}", input.display()))?;
    let mut frames = read_frames(BufReader::new(file));
    let first = frames.next().context("recording contains 0 frames")??;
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
    for (index, frame) in std::iter::once(Ok(first)).chain(frames).enumerate() {
        let frame = frame?;
        ensure!(
            previous.is_none_or(|ts| frame.ts_ms > ts),
            "non-increasing timestamp at frame {}: {}",
            index + 1,
            frame.ts_ms
        );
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
    let mut summary = ReplaySummary {
        input_path: input.into(),
        report_dir: PathBuf::new(),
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
    };
    summary.report_dir = report_directory(reports_dir)?;
    fs::write(
        summary.report_dir.join("replay_l2.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    fs::write(summary.report_dir.join("replay_l2.md"), summary.markdown())?;
    Ok(summary)
}

impl ReplaySummary {
    fn markdown(&self) -> String {
        let value = |x: Option<f64>| x.map_or_else(|| "unknown".into(), |v| format!("{v:.6}"));
        let mut out = format!(
            "# Offline L2 replay\n\nStrategy `{}`\n\n| KPI | Value |\n|---|---:|\n",
            self.strategy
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
