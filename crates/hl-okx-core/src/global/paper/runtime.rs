//! Public-data polling, durable recording, and offline replay.
use super::{
    ledger::{label, pair},
    observations_from_preflight,
    storage::{recover, regular_files, Lock},
    GlobalPaperConfig, GlobalPaperEngine, GlobalPaperEvent, GlobalPaperState, PaperLegObservation,
    PaperTarget,
};
use crate::{
    download::report_directory,
    global::{
        preflight::{fetch_preflight, validate_targets, PreflightConfig},
        rebalance::PositionSpec,
    },
    paper::runtime::{install_stop_handlers, persist, stop_requested},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct PaperRunOptions {
    pub interval_seconds: u64,
    pub duration_seconds: u64,
    pub max_polls: Option<u64>,
    pub stop_on_hard_circuit: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Snapshot {
    pub schema_version: u32,
    pub ts_ms: i64,
    pub poll_index: u64,
    pub orders_submitted: bool,
    pub targets: Vec<PaperTarget>,
    pub observations: Vec<PaperLegObservation>,
    pub preflight_errors: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct StopSummary {
    pub stop_reason: String,
    pub polls_completed: u64,
    pub final_equity_usd: f64,
    pub realized_spread_pnl_usd: f64,
    pub realized_funding_usd: f64,
    pub total_fees_usd: f64,
    pub unrealized_spread_pnl_usd: f64,
    pub max_drawdown_pct: f64,
    pub hard_circuit: bool,
    pub orders_submitted: bool,
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_reader(File::open(path).with_context(|| format!("open {}", path.display()))?)
        .with_context(|| format!("parse {}", path.display()))
}

pub(super) fn lines<T: DeserializeOwned>(
    path: &Path,
) -> Result<impl Iterator<Item = Result<T>> + '_> {
    Ok(BufReader::new(File::open(path)?)
        .lines()
        .enumerate()
        .map(|(i, line)| {
            serde_json::from_str(&line?)
                .with_context(|| format!("parse {} line {}", path.display(), i + 1))
        }))
}

fn load_targets(path: &Path) -> Result<Vec<PaperTarget>> {
    #[derive(Deserialize)]
    struct Target {
        canonical_asset: String,
        long_venue: String,
        short_venue: String,
        #[serde(alias = "notional_usd")]
        target_notional_usd: f64,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Input {
        Array(Vec<Target>),
        Report { allocations: Vec<Target> },
    }
    let rows = match read_json(path)? {
        Input::Array(rows) | Input::Report { allocations: rows } => rows,
    };
    let mut targets = BTreeMap::new();
    for t in rows {
        let key = pair(&t.canonical_asset, &t.long_venue, &t.short_venue)?;
        ensure!(
            t.target_notional_usd.is_finite() && t.target_notional_usd >= 0.,
            "invalid paper target notional"
        );
        let name = label(&key);
        let (canonical_asset, long_venue, short_venue) = key;
        ensure!(
            targets
                .insert(
                    name,
                    PaperTarget {
                        canonical_asset,
                        long_venue,
                        short_venue,
                        target_notional_usd: t.target_notional_usd
                    }
                )
                .is_none(),
            "duplicate paper target"
        );
    }
    Ok(targets.into_values().collect())
}

pub(super) fn apply(engine: &mut GlobalPaperEngine, s: &Snapshot) -> Result<Vec<GlobalPaperEvent>> {
    ensure!(
        s.schema_version == 1
            && !s.orders_submitted
            && engine.state().poll_count.checked_add(1) == Some(s.poll_index),
        "invalid paper snapshot sequence"
    );
    engine.step(s.ts_ms, &s.targets, &s.observations)
}

fn append(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(name))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn json_line(value: &impl Serialize, bytes: &mut Vec<u8>) -> Result<()> {
    serde_json::to_writer(&mut *bytes, value)?;
    bytes.push(b'\n');
    Ok(())
}

fn record(dir: &Path, engine: &mut GlobalPaperEngine, snapshot: &Snapshot) -> Result<()> {
    let mut row = Vec::new();
    json_line(snapshot, &mut row)?;
    // Apply the exact representation future readers will decode.
    let events = apply(engine, &serde_json::from_slice(&row)?)?;
    append(dir, "snapshots.jsonl", &row)?;
    let mut data = Vec::new();
    for event in events {
        json_line(&event, &mut data)?;
    }
    append(dir, "events.jsonl", &data)?;
    persist(&dir.join("state.json"), engine.state())
}

fn finish(dir: &Path, s: &GlobalPaperState, reason: &str) -> Result<()> {
    persist(
        &dir.join("stop_summary.json"),
        &StopSummary {
            stop_reason: reason.into(),
            polls_completed: s.poll_count,
            final_equity_usd: s.equity_usd,
            realized_spread_pnl_usd: s.realized_spread_pnl_usd,
            realized_funding_usd: s.realized_funding_usd,
            total_fees_usd: s.total_fees_usd,
            unrealized_spread_pnl_usd: s.unrealized_spread_pnl_usd,
            max_drawdown_pct: s.max_drawdown_pct,
            hard_circuit: s.hard_circuit,
            orders_submitted: false,
        },
    )
}

fn initialize(dir: &Path, cfg: &GlobalPaperConfig, engine: &GlobalPaperEngine) -> Result<()> {
    persist(&dir.join("config.json"), cfg)?;
    for name in ["snapshots.jsonl", "events.jsonl"] {
        append(dir, name, &[])?;
    }
    persist(&dir.join("state.json"), engine.state())
}

fn positions(targets: &[PaperTarget], state: &GlobalPaperState) -> Vec<PositionSpec> {
    let mut rows = BTreeMap::new();
    for (asset, long, short, size) in targets
        .iter()
        .map(|t| {
            (
                &t.canonical_asset,
                &t.long_venue,
                &t.short_venue,
                t.target_notional_usd,
            )
        })
        .chain(state.positions.values().map(|p| {
            (
                &p.canonical_asset,
                &p.long_venue,
                &p.short_venue,
                p.notional_usd,
            )
        }))
    {
        if size > 0. {
            let row = rows
                .entry((asset, long, short))
                .or_insert_with(|| PositionSpec {
                    canonical_asset: asset.clone(),
                    long_venue: long.clone(),
                    short_venue: short.clone(),
                    notional_usd: 0.,
                });
            row.notional_usd = row.notional_usd.max(size);
        }
    }
    rows.into_values().collect()
}

pub fn run_live(
    config: &Config,
    targets_file: &Path,
    reports_dir: Option<&Path>,
    resume: Option<&Path>,
    options: &PaperRunOptions,
) -> Result<PathBuf> {
    ensure!(
        options.duration_seconds > 0
            && options.interval_seconds > 0
            && options.max_polls != Some(0),
        "invalid paper timing"
    );
    ensure!(
        reports_dir.is_some() != resume.is_some(),
        "choose reports-dir or resume-dir"
    );
    let targets = load_targets(targets_file)?;
    let dir = resolve_output_dir(
        &config.repo_root,
        resume.or(reports_dir).context("missing run directory")?,
        false,
    )?;
    let cfg = if resume.is_some() {
        regular_files(&dir)?;
        read_json(&dir.join("config.json"))?
    } else {
        GlobalPaperConfig::default()
    };
    let mut engine = GlobalPaperEngine::new(cfg.clone())?;
    let preflight = PreflightConfig::default();
    validate_targets(config, &positions(&targets, engine.state()), &preflight)?;
    if resume.is_some() {
        let saved =
            GlobalPaperEngine::from_state(cfg.clone(), read_json(&dir.join("state.json"))?)?;
        validate_targets(config, &positions(&targets, saved.state()), &preflight)?;
    }
    install_stop_handlers();
    let dir = if resume.is_some() {
        dir
    } else {
        report_directory(&dir)?
    };
    let _guard = Lock::acquire(&dir)?;
    if resume.is_some() {
        engine = recover(&dir, &cfg)?;
    } else {
        initialize(&dir, &cfg, &engine)?;
    }
    let start = Instant::now();
    let initial_polls = engine.state().poll_count;
    let reason = loop {
        if stop_requested() {
            break "signal_sigterm";
        }
        if engine.state().hard_circuit && options.stop_on_hard_circuit {
            break "hard_circuit_latched";
        }
        if options
            .max_polls
            .is_some_and(|n| engine.state().poll_count - initial_polls >= n)
        {
            break "max_polls_reached";
        }
        if start.elapsed().as_secs() >= options.duration_seconds {
            break "duration_elapsed";
        }
        let tick = Instant::now();
        let input = positions(&targets, engine.state());
        let mut observations = Vec::new();
        let mut preflight_errors = Vec::new();
        if !input.is_empty() {
            match fetch_preflight(config, &input, &preflight) {
                Ok(report) => {
                    preflight_errors.extend(
                        report
                            .venue_health
                            .iter()
                            .filter_map(|v| v.error.as_ref().map(|e| format!("{}: {e}", v.venue))),
                    );
                    observations = observations_from_preflight(&report);
                }
                Err(e) => preflight_errors.push(format!("{e:#}")),
            }
        }
        let ts_ms = chrono::Utc::now()
            .timestamp_millis()
            .max(engine.state().last_ts_ms.unwrap_or(i64::MIN));
        let poll_index = engine
            .state()
            .poll_count
            .checked_add(1)
            .context("paper poll counter overflow")?;
        record(
            &dir,
            &mut engine,
            &Snapshot {
                schema_version: 1,
                ts_ms,
                poll_index,
                orders_submitted: false,
                targets: targets.clone(),
                observations,
                preflight_errors,
            },
        )?;
        if options.max_polls == Some(engine.state().poll_count - initial_polls)
            || (options.stop_on_hard_circuit && engine.state().hard_circuit)
        {
            continue;
        }
        while tick.elapsed().as_secs() < options.interval_seconds
            && start.elapsed().as_secs() < options.duration_seconds
            && !stop_requested()
        {
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    finish(&dir, engine.state(), reason)?;
    Ok(dir)
}

pub fn replay(config: &Config, snapshots: &Path, reports_dir: &Path) -> Result<PathBuf> {
    let dest = resolve_output_dir(&config.repo_root, reports_dir, false)?;
    let cfg_path = snapshots.with_file_name("config.json");
    let cfg = if cfg_path.exists() {
        read_json(&cfg_path)?
    } else {
        GlobalPaperConfig::default()
    };
    let mut engine = GlobalPaperEngine::new(cfg.clone())?;
    for row in lines::<Snapshot>(snapshots)? {
        apply(&mut engine, &row?)?;
    }
    let mut engine = GlobalPaperEngine::new(cfg.clone())?;
    let dir = report_directory(&dest)?;
    let _guard = Lock::acquire(&dir)?;
    initialize(&dir, &cfg, &engine)?;
    // Preserve source bytes so float parsing and later resumes use identical observations.
    for line in BufReader::new(File::open(snapshots)?).lines() {
        let mut line = line?;
        let events = apply(&mut engine, &serde_json::from_str(&line)?)?;
        line.push('\n');
        append(&dir, "snapshots.jsonl", line.as_bytes())?;
        let mut bytes = Vec::new();
        for event in events {
            json_line(&event, &mut bytes)?;
        }
        append(&dir, "events.jsonl", &bytes)?;
        persist(&dir.join("state.json"), engine.state())?;
    }
    finish(&dir, engine.state(), "replay_complete")?;
    super::report::write_report(config, &dir, &dir)?;
    Ok(dir)
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
