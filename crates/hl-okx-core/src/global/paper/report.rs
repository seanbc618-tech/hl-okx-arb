//! Offline diagnostics for a recorded paper run.
use super::{
    runtime::{apply, lines, read_json, Snapshot, StopSummary},
    GlobalPaperEngine, GlobalPaperEvent, GlobalPaperState, PaperActionKind,
};
use crate::{
    paper::runtime::{atomic_bytes, persist},
    timeutil::clocks,
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{collections::BTreeMap, fmt::Write, path::Path};

#[derive(Default, Serialize)]
struct PairAttribution {
    opens: u64,
    increases: u64,
    closes: u64,
    reduces: u64,
    blocked: u64,
    realized_spread_usd: f64,
    funding_usd: f64,
    fees_usd: f64,
    net_realized_pnl_usd: f64,
    ending_open_notional_usd: f64,
}

#[derive(Serialize)]
struct DrawdownEpisode {
    start_ms: i64,
    recovered_ms: Option<i64>,
    max_drawdown_pct: f64,
}

#[derive(Serialize)]
pub struct PaperReport {
    orders_submitted: bool,
    window_start: Option<serde_json::Value>,
    window_end: Option<serde_json::Value>,
    uptime_seconds: f64,
    polls_completed: u64,
    poll_errors: u64,
    longest_poll_gap_seconds: f64,
    initial_equity_usd: f64,
    return_pct: f64,
    stop: StopSummary,
    soft_circuit_triggers: u64,
    hard_circuit_triggers: u64,
    slow_or_missing_polls: u64,
    blocked_entry_reasons: BTreeMap<String, u64>,
    exit_execution_unavailable: u64,
    drawdown_episodes: Vec<DrawdownEpisode>,
    pairs: BTreeMap<String, PairAttribution>,
}

pub fn read_report(dir: &Path) -> Result<PaperReport> {
    let cfg: super::GlobalPaperConfig = read_json(&dir.join("config.json"))?;
    let limit = cfg.max_funding_gap_secs;
    let mut engine = GlobalPaperEngine::new(cfg)?;
    let saved: GlobalPaperState = read_json(&dir.join("state.json"))?;
    let stop: StopSummary = read_json(&dir.join("stop_summary.json"))?;
    ensure!(
        !stop.orders_submitted
            && stop.polls_completed == saved.poll_count
            && stop.hard_circuit == saved.hard_circuit
            && [
                (stop.final_equity_usd, saved.equity_usd),
                (stop.realized_spread_pnl_usd, saved.realized_spread_pnl_usd),
                (stop.realized_funding_usd, saved.realized_funding_usd),
                (stop.total_fees_usd, saved.total_fees_usd),
                (
                    stop.unrealized_spread_pnl_usd,
                    saved.unrealized_spread_pnl_usd
                ),
                (stop.max_drawdown_pct, saved.max_drawdown_pct),
            ]
            .into_iter()
            .all(|(a, b)| (a - b).abs() <= 1e-9_f64.max(b.abs() * 4. * f64::EPSILON)),
        "paper stop summary disagrees with state"
    );
    let mut r = PaperReport {
        orders_submitted: false,
        window_start: None,
        window_end: None,
        uptime_seconds: 0.,
        polls_completed: saved.poll_count,
        poll_errors: 0,
        longest_poll_gap_seconds: 0.,
        initial_equity_usd: saved.initial_capital_usd,
        return_pct: (saved.equity_usd / saved.initial_capital_usd - 1.) * 100.,
        stop,
        soft_circuit_triggers: 0,
        hard_circuit_triggers: 0,
        slow_or_missing_polls: 0,
        blocked_entry_reasons: BTreeMap::new(),
        exit_execution_unavailable: 0,
        drawdown_episodes: Vec::new(),
        pairs: BTreeMap::new(),
    };
    let mut first = None;
    let mut last = None;
    let mut episode: Option<DrawdownEpisode> = None;
    let events_path = dir.join("events.jsonl");
    let mut recorded = lines::<GlobalPaperEvent>(&events_path)?;
    for row in lines::<Snapshot>(&dir.join("snapshots.jsonl"))? {
        let row = row?;
        let expected = apply(&mut engine, &row)?;
        for e in expected {
            let observed = recorded.next().context("missing paper event")??;
            ensure!(
                same_event(&e, &observed),
                "paper event disagrees with snapshot journal"
            );
            r.attribute(&e);
        }
        let ts = row.ts_ms;
        r.poll_errors += u64::from(!row.preflight_errors.is_empty());
        first.get_or_insert(ts);
        if let Some(prior) = last.replace(ts) {
            let gap = (i128::from(ts) - i128::from(prior)) as f64 / 1000.;
            r.longest_poll_gap_seconds = r.longest_poll_gap_seconds.max(gap);
            r.slow_or_missing_polls += u64::from(gap > limit as f64);
        }
        let dd = engine.state().drawdown_pct;
        if dd > 0. {
            let e = episode.get_or_insert(DrawdownEpisode {
                start_ms: ts,
                recovered_ms: None,
                max_drawdown_pct: dd,
            });
            e.max_drawdown_pct = e.max_drawdown_pct.max(dd);
        } else if let Some(mut e) = episode.take() {
            e.recovered_ms = Some(ts);
            r.drawdown_episodes.push(e);
        }
    }
    ensure!(
        recorded.next().transpose()?.is_none(),
        "unexpected extra paper event"
    );
    ensure!(
        serde_json::to_vec(engine.state())? == serde_json::to_vec(&saved)?,
        "paper state disagrees with snapshot journal"
    );
    r.drawdown_episodes.extend(episode);
    r.window_start = first.map(clocks);
    r.window_end = last.map(clocks);
    r.uptime_seconds = first
        .zip(last)
        .map_or(0., |(a, b)| (i128::from(b) - i128::from(a)) as f64 / 1000.);
    for (k, p) in saved.positions {
        r.pairs.entry(k).or_default().ending_open_notional_usd = p.notional_usd;
    }
    Ok(r)
}

fn same_event(a: &GlobalPaperEvent, b: &GlobalPaperEvent) -> bool {
    a.ts_ms == b.ts_ms
        && a.kind == b.kind
        && a.pair_key == b.pair_key
        && a.reason == b.reason
        && !b.orders_submitted
        && [
            (a.notional_delta_usd, b.notional_delta_usd),
            (a.pnl_usd, b.pnl_usd),
            (a.fee_usd, b.fee_usd),
            (a.equity_usd, b.equity_usd),
        ]
        .into_iter()
        .all(|(x, y)| (x - y).abs() <= x.abs() * 4. * f64::EPSILON)
}

impl PaperReport {
    fn attribute(&mut self, e: &GlobalPaperEvent) {
        match e.kind {
            PaperActionKind::SoftCircuit => self.soft_circuit_triggers += 1,
            PaperActionKind::HardCircuit => self.hard_circuit_triggers += 1,
            PaperActionKind::Blocked if e.reason == "exit_execution_unavailable" => {
                self.exit_execution_unavailable += 1
            }
            PaperActionKind::Blocked => {
                *self
                    .blocked_entry_reasons
                    .entry(e.reason.clone())
                    .or_default() += 1
            }
            _ => {}
        }
        if let Some(key) = &e.pair_key {
            let p = self.pairs.entry(key.clone()).or_default();
            match e.kind {
                PaperActionKind::Open => p.opens += 1,
                PaperActionKind::Increase => p.increases += 1,
                PaperActionKind::Reduce => {
                    p.reduces += 1;
                    p.realized_spread_usd += e.pnl_usd;
                }
                PaperActionKind::Close => {
                    p.closes += 1;
                    p.realized_spread_usd += e.pnl_usd;
                }
                PaperActionKind::FundingAccrual => p.funding_usd += e.pnl_usd,
                PaperActionKind::Blocked => p.blocked += 1,
                _ => {}
            }
            p.fees_usd += e.fee_usd;
            p.net_realized_pnl_usd = p.realized_spread_usd + p.funding_usd - p.fees_usd;
        }
    }

    pub fn markdown(&self) -> Result<String> {
        let mut out = String::from("# Global paper report\n\nPublic data simulation. Orders submitted **false**.\n\n| Metric | Value |\n|---|---:|\n");
        for (label, value) in [
            (
                "Start (UTC and Beijing)",
                serde_json::to_string(&self.window_start)?,
            ),
            (
                "End (UTC and Beijing)",
                serde_json::to_string(&self.window_end)?,
            ),
            ("Stop reason", self.stop.stop_reason.clone()),
            ("Uptime seconds", format!("{:.3}", self.uptime_seconds)),
            ("Polls", self.polls_completed.to_string()),
            ("Poll errors", self.poll_errors.to_string()),
            (
                "Longest gap seconds",
                format!("{:.3}", self.longest_poll_gap_seconds),
            ),
            (
                "Slow or missed polls",
                self.slow_or_missing_polls.to_string(),
            ),
            (
                "Initial equity USD",
                format!("{:.2}", self.initial_equity_usd),
            ),
            (
                "Final equity USD",
                format!("{:.2}", self.stop.final_equity_usd),
            ),
            ("Return %", format!("{:.4}", self.return_pct)),
            (
                "Realized spread USD",
                format!("{:.2}", self.stop.realized_spread_pnl_usd),
            ),
            (
                "Funding USD",
                format!("{:.2}", self.stop.realized_funding_usd),
            ),
            (
                "Unrealized spread USD",
                format!("{:.2}", self.stop.unrealized_spread_pnl_usd),
            ),
            ("Fees USD", format!("{:.2}", self.stop.total_fees_usd)),
            (
                "Max drawdown %",
                format!("{:.4}", self.stop.max_drawdown_pct),
            ),
            (
                "Soft / hard circuit triggers",
                format!(
                    "{} / {}",
                    self.soft_circuit_triggers, self.hard_circuit_triggers
                ),
            ),
            (
                "Unavailable exit executions",
                self.exit_execution_unavailable.to_string(),
            ),
        ] {
            writeln!(out, "| {label} | {value} |")?;
        }
        out.push_str("\n## Pair attribution\n\n| Pair | Open | Increase | Close | Reduce | Blocked | Net realized USD | Funding USD | Fees USD | Ending notional USD |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
        for (key, p) in &self.pairs {
            writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {:.2} | {:.2} | {:.2} | {:.2} |",
                key.replace('|', " / "),
                p.opens,
                p.increases,
                p.closes,
                p.reduces,
                p.blocked,
                p.net_realized_pnl_usd,
                p.funding_usd,
                p.fees_usd,
                p.ending_open_notional_usd
            )?;
        }
        out.push_str("\n## Drawdown episodes\n\n| Start UTC | Recovery UTC | Max drawdown % |\n|---|---|---:|\n");
        for e in &self.drawdown_episodes {
            let utc = |ms| {
                chrono::DateTime::from_timestamp_millis(ms)
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_else(|| ms.to_string())
            };
            writeln!(
                out,
                "| {} | {} | {:.4} |",
                utc(e.start_ms),
                e.recovered_ms.map_or_else(|| "Open".into(), utc),
                e.max_drawdown_pct
            )?;
        }
        out.push_str("\n## Blocked entries\n\n| Reason | Count |\n|---|---:|\n");
        for (reason, count) in &self.blocked_entry_reasons {
            writeln!(out, "| {reason} | {count} |")?;
        }
        Ok(out)
    }
}

pub fn write_report(config: &Config, input: &Path, output: &Path) -> Result<PaperReport> {
    let dest = resolve_output_dir(&config.repo_root, output, false)?;
    let report = read_report(input)?;
    let md = report.markdown()?;
    std::fs::create_dir_all(&dest)?;
    persist(&dest.join("global_paper_report.json"), &report)?;
    // The Markdown filename is fixed and replaced without following symlinks.
    atomic_bytes(&dest.join("global_paper_report.md"), md.as_bytes())?;
    Ok(report)
}
