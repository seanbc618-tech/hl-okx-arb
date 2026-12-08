//! Read-only integrity and L2 diagnostics for recorded paper frames.

use super::record::read_frames;
use crate::stats::SummaryStats;
use crate::{
    download::report_directory, timeutil::clocks, types::Book, universe::is_banned_from_cfg, Config,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
};

#[derive(Serialize)]
pub struct SnapshotsInspectReport {
    pub ok: bool,
    pub report_dir: Option<PathBuf>,
    pub sessions: Vec<SnapshotSession>,
    pub summary: SnapshotsSummary,
}

/// Aggregate coverage and adjacent transitions in input order.
#[derive(Serialize)]
pub struct SnapshotsSummary {
    pub sessions_total: usize,
    pub sessions_valid: usize,
    pub sessions_invalid: usize,
    pub total_frames: usize,
    pub total_empty_frames: usize,
    pub start_ts_ms: Option<i64>,
    pub end_ts_ms: Option<i64>,
    pub start_bjt: Option<String>,
    pub end_bjt: Option<String>,
    pub coins: Vec<String>,
    pub transitions: Vec<SessionTransition>,
    pub overlapping_transitions: usize,
}

/// Timing between two consecutive input sessions.
#[derive(Serialize)]
pub struct SessionTransition {
    pub from_path: PathBuf,
    pub to_path: PathBuf,
    pub from_end_ts_ms: i64,
    pub to_start_ts_ms: i64,
    pub gap_seconds: f64,
    pub relation: String,
}

impl SnapshotsSummary {
    fn compute(sessions: &[SnapshotSession]) -> Self {
        let start_ts_ms = sessions.iter().filter_map(|s| s.start_ts_ms).min();
        let end_ts_ms = sessions.iter().filter_map(|s| s.end_ts_ms).max();
        let sessions_valid = sessions.iter().filter(|s| s.valid).count();
        let coins = sessions
            .iter()
            .flat_map(|s| s.per_coin.keys().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut overlapping_transitions = 0;
        let mut transitions = Vec::new();
        for adjacent in sessions.windows(2) {
            let [from, to] = adjacent else { continue };
            let Some((from_end_ts_ms, to_start_ts_ms)) = from.end_ts_ms.zip(to.start_ts_ms) else {
                continue;
            };
            let gap_ms = i128::from(to_start_ts_ms) - i128::from(from_end_ts_ms);
            let relation = match gap_ms.cmp(&0) {
                std::cmp::Ordering::Greater => "gap",
                std::cmp::Ordering::Equal => "contiguous",
                std::cmp::Ordering::Less => {
                    overlapping_transitions += 1;
                    "overlap"
                }
            };
            transitions.push(SessionTransition {
                from_path: from.path.clone(),
                to_path: to.path.clone(),
                from_end_ts_ms,
                to_start_ts_ms,
                gap_seconds: gap_ms as f64 / 1000.0,
                relation: relation.into(),
            });
        }
        Self {
            sessions_total: sessions.len(),
            sessions_valid,
            sessions_invalid: sessions.len() - sessions_valid,
            total_frames: sessions.iter().map(|s| s.frames).sum(),
            total_empty_frames: sessions.iter().map(|s| s.empty_frames).sum(),
            start_ts_ms,
            end_ts_ms,
            start_bjt: start_ts_ms.and_then(beijing),
            end_bjt: end_ts_ms.and_then(beijing),
            coins,
            transitions,
            overlapping_transitions,
        }
    }
}

fn beijing(ts: i64) -> Option<String> {
    clocks(ts)["beijing"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[derive(Default, Serialize)]
pub struct SnapshotSession {
    path: PathBuf,
    pub valid: bool,
    frames: usize,
    empty_frames: usize,
    start_ts_ms: Option<i64>,
    end_ts_ms: Option<i64>,
    start_bjt: Option<String>,
    end_bjt: Option<String>,
    non_increasing_timestamps: usize,
    poll_gap_seconds: SummaryStats,
    fx_min: Option<f64>,
    fx_max: Option<f64>,
    fx_missing_count: usize,
    per_coin: BTreeMap<String, CoinSnapshotStats>,
    issues: Vec<String>,
}

#[derive(Serialize)]
struct CoinSnapshotStats {
    frames_seen: usize,
    blacklisted_count: usize,
    okx_spread_bps: SummaryStats,
    hl_spread_bps: SummaryStats,
    okx_book_age_ms: SummaryStats,
    hl_book_age_ms: SummaryStats,
    okx_mark_mid_diverge_bps: SummaryStats,
    hl_mark_mid_diverge_bps: SummaryStats,
    min_okx_top_notional_usd: Option<f64>,
    min_hl_top_notional_usd: Option<f64>,
    raw_basis_abs_bps_max: Option<f64>,
}

#[derive(Default)]
struct VenueSamples {
    spreads: Vec<f64>,
    ages: Vec<f64>,
    divergence: Vec<f64>,
    min_top: Option<f64>,
}

fn positive(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

impl VenueSamples {
    fn observe(&mut self, book: &Book, mid: f64, mark: Option<f64>, ts: i64, fx: Option<f64>) {
        if let Some(book_ts) = book.ts_ms {
            self.ages
                .push((i128::from(ts) - i128::from(book_ts)) as f64);
        }
        if positive(mid) {
            if let Some(mark) = mark.filter(|v| positive(*v)) {
                let divergence = ((mark - mid) / mid).abs() * 10_000.;
                self.divergence
                    .extend(divergence.is_finite().then_some(divergence));
            }
            if let (Some(bid), Some(ask)) = (book.bid(), book.ask()) {
                if positive(bid) && positive(ask) && ask >= bid {
                    let spread = (ask - bid) / mid * 10_000.;
                    self.spreads.extend(spread.is_finite().then_some(spread));
                }
            }
        }
        if let (Some(bid), Some(ask), Some(fx)) = (book.bids.first(), book.asks.first(), fx) {
            if [bid.px, bid.sz_base, ask.px, ask.sz_base]
                .into_iter()
                .all(positive)
                && ask.px >= bid.px
            {
                let top = (bid.px * bid.sz_base).min(ask.px * ask.sz_base) * fx;
                if positive(top) {
                    self.min_top = Some(self.min_top.map_or(top, |old| old.min(top)));
                }
            }
        }
    }
}

#[derive(Default)]
struct CoinSamples {
    frames_seen: usize,
    blacklisted_count: usize,
    okx: VenueSamples,
    hl: VenueSamples,
    max_basis: Option<f64>,
}
impl From<CoinSamples> for CoinSnapshotStats {
    fn from(s: CoinSamples) -> Self {
        Self {
            frames_seen: s.frames_seen,
            blacklisted_count: s.blacklisted_count,
            okx_spread_bps: SummaryStats::compute(s.okx.spreads),
            hl_spread_bps: SummaryStats::compute(s.hl.spreads),
            okx_book_age_ms: SummaryStats::compute(s.okx.ages),
            hl_book_age_ms: SummaryStats::compute(s.hl.ages),
            okx_mark_mid_diverge_bps: SummaryStats::compute(s.okx.divergence),
            hl_mark_mid_diverge_bps: SummaryStats::compute(s.hl.divergence),
            min_okx_top_notional_usd: s.okx.min_top,
            min_hl_top_notional_usd: s.hl.min_top,
            raw_basis_abs_bps_max: s.max_basis,
        }
    }
}

fn inspect_session(cfg: &Config, path: &Path) -> SnapshotSession {
    let mut session = SnapshotSession {
        path: path.to_owned(),
        ..Default::default()
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => {
            session
                .issues
                .push(format!("open {}: {error}", path.display()));
            return session;
        }
    };
    let mut coins = BTreeMap::<String, CoinSamples>::new();
    let mut gaps = Vec::new();
    for (index, frame) in read_frames(BufReader::new(file)).enumerate() {
        let line = index + 1;
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                session.issues.push(format!("{error:#}"));
                break;
            }
        };
        if let Some(previous) = session.end_ts_ms {
            let gap = i128::from(frame.ts_ms) - i128::from(previous);
            if gap <= 0 {
                session.non_increasing_timestamps += 1;
                session.issues.push(format!(
                    "line {line}: non-increasing timestamp {} after {previous}",
                    frame.ts_ms
                ));
            } else {
                gaps.push(gap as f64 / 1000.);
            }
        }
        session.start_ts_ms.get_or_insert(frame.ts_ms);
        session.end_ts_ms = Some(frame.ts_ms);
        session.frames += 1;
        session.empty_frames += usize::from(frame.markets.is_empty());
        let mut has_fx = false;
        for (coin, market) in frame.markets {
            let s = market.snap;
            let c = coins.entry(coin.clone()).or_default();
            c.frames_seen += 1;
            let spec = cfg.specs.get(&coin);
            if [&coin, &s.coin]
                .into_iter()
                .map(String::as_str)
                .chain(
                    spec.into_iter()
                        .flat_map(|spec| [spec.okx_inst_id.as_str(), spec.hl_coin.as_str()]),
                )
                .any(|symbol| is_banned_from_cfg(symbol, cfg))
            {
                c.blacklisted_count += 1;
                session.issues.push(format!(
                    "line {line}: blacklisted market {coin} (snapshot {})",
                    s.coin
                ));
                continue;
            }
            if coin != s.coin {
                session.issues.push(format!(
                    "line {line}: market key {coin} differs from snapshot {}",
                    s.coin
                ));
                continue;
            }
            let fx = s.usdc_usdt_mid.filter(|v| positive(*v));
            if let Some(fx) = fx {
                has_fx = true;
                session.fx_min = Some(session.fx_min.map_or(fx, |old| old.min(fx)));
                session.fx_max = Some(session.fx_max.map_or(fx, |old| old.max(fx)));
            }
            c.okx
                .observe(&s.okx_book, s.okx_mid, s.okx_mark, frame.ts_ms, Some(1.));
            c.hl.observe(&s.hl_book, s.hl_mid, s.hl_mark, frame.ts_ms, fx);
            if positive(s.okx_mid) && positive(s.hl_mid) {
                let basis =
                    (s.okx_mid - s.hl_mid).abs() / (s.okx_mid / 2. + s.hl_mid / 2.) * 10_000.;
                if basis.is_finite() {
                    c.max_basis = Some(c.max_basis.map_or(basis, |old| old.max(basis)));
                }
            }
        }
        session.fx_missing_count += usize::from(!has_fx);
    }
    session.start_bjt = session.start_ts_ms.and_then(beijing);
    session.end_bjt = session.end_ts_ms.and_then(beijing);
    session.poll_gap_seconds = SummaryStats::compute(gaps);
    session.per_coin = coins
        .into_iter()
        .map(|(coin, stats)| (coin, stats.into()))
        .collect();
    if session.frames == 0 && session.issues.is_empty() {
        session.issues.push("recording contains 0 frames".into());
    }
    session.valid = session.issues.is_empty() && session.frames > 0;
    session
}

/// Inspect each recording independently and collect all session outcomes.
pub fn inspect_snapshots(cfg: &Config, inputs: &[PathBuf]) -> Result<SnapshotsInspectReport> {
    ensure!(
        !inputs.is_empty(),
        "at least one recording input is required"
    );
    let sessions: Vec<_> = inputs
        .iter()
        .map(|path| inspect_session(cfg, path))
        .collect();
    Ok(SnapshotsInspectReport {
        ok: sessions.iter().all(|s| s.valid),
        report_dir: None,
        summary: SnapshotsSummary::compute(&sessions),
        sessions,
    })
}

/// Write a fresh JSON and Markdown report.
pub fn write_report(report: &mut SnapshotsInspectReport, reports_dir: &Path) -> Result<()> {
    let directory = report_directory(reports_dir)?;
    report.report_dir = Some(directory.clone());
    fs::write(
        directory.join("snapshots_inspect.json"),
        serde_json::to_vec_pretty(report)?,
    )
    .context("write snapshot inspection JSON")?;
    let mut md=format!("# L2 snapshot inspection\n\nValid: {}\n\nBook age uses frame time minus exchange book time. Top notional uses the smaller bid/ask top level, in USDT equivalent (HL converted at recorded FX).\n",report.ok);
    let path_cell = |path: &Path| {
        path.to_string_lossy()
            .replace(['\r', '\n'], " ")
            .replace('|', "&#124;")
    };
    let number = |value: Option<f64>, precision: usize| {
        value.map_or_else(|| "—".into(), |value| format!("{value:.precision$}"))
    };
    md.push_str("\n## Sessions\n\n| File | Valid | Frames | Empty | BJT window | Poll gap P95/Max s | FX min–max | Issues count |\n|---|---|---:|---:|---|---:|---:|---:|\n");
    for s in &report.sessions {
        writeln!(
            md,
            "| {} | {} | {} | {} | {} → {} | {} / {} | {}–{} | {} |",
            path_cell(&s.path),
            s.valid,
            s.frames,
            s.empty_frames,
            s.start_bjt.as_deref().unwrap_or("—"),
            s.end_bjt.as_deref().unwrap_or("—"),
            number(s.poll_gap_seconds.p95, 3),
            number(s.poll_gap_seconds.max, 3),
            number(s.fx_min, 6),
            number(s.fx_max, 6),
            s.issues.len(),
        )?;
    }
    if !report.summary.transitions.is_empty() {
        md.push_str("\n## Cross-session transitions\n\n| From | To | Relation | Gap s |\n|---|---|---|---:|\n");
        for transition in &report.summary.transitions {
            writeln!(
                md,
                "| {} | {} | {} | {:.3} |",
                path_cell(&transition.from_path),
                path_cell(&transition.to_path),
                transition.relation,
                transition.gap_seconds
            )?;
        }
    }
    for s in &report.sessions {
        writeln!(
            md,
            "\n## {}\n\n{} frames, {} empty, valid: {}\n\n```json\n{}\n```",
            path_cell(&s.path),
            s.frames,
            s.empty_frames,
            s.valid,
            serde_json::to_string_pretty(s)?
        )?;
    }
    fs::write(directory.join("snapshots_inspect.md"), md)
        .context("write snapshot inspection Markdown")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::load_config,
        paper::{acceptance::fixture, record::append_frame},
    };
    use serde_json::Value;

    #[test]
    fn summarizes_adjacent_sessions_in_input_order() -> Result<()> {
        let root = report_directory(&std::env::temp_dir())?;
        let cfg = load_config(None)?;
        let inputs = [
            "first|line\nbreak.jsonl",
            "second.jsonl",
            "third.jsonl",
            "fourth.jsonl",
        ]
        .map(|name| root.join(name));
        for (index, (path, (start, end))) in inputs
            .iter()
            .zip([(1000, 2000), (5000, 6000), (6000, 9000), (0, 1000)])
            .enumerate()
        {
            let mut markets = fixture(start, 100., 100.);
            if index % 2 == 0 {
                let mut sol = markets.remove("BTC").unwrap();
                sol.snap.coin = "SOL".into();
                markets.insert("SOL".into(), sol);
            }
            append_frame(path, start, &markets)?;
            append_frame(path, end, &Default::default())?;
        }
        let mut report = inspect_snapshots(&cfg, &inputs)?;
        assert!(report.ok);
        let summary = &report.summary;
        assert_eq!(
            (
                summary.sessions_total,
                summary.sessions_valid,
                summary.sessions_invalid
            ),
            (4, 4, 0)
        );
        assert_eq!((summary.total_frames, summary.total_empty_frames), (8, 4));
        assert_eq!(summary.coins, ["BTC", "SOL"]);
        assert_eq!(
            (summary.start_ts_ms, summary.end_ts_ms),
            (Some(0), Some(9000))
        );
        assert_eq!(summary.start_bjt.as_deref(), Some("1970-01-01 08:00:00"));
        assert_eq!(summary.end_bjt.as_deref(), Some("1970-01-01 08:00:09"));
        assert_eq!(summary.overlapping_transitions, 1);
        assert_eq!(summary.transitions.len(), 3);
        for (index, (relation, gap, from_end, to_start)) in [
            ("gap", 3.0, 2000, 5000),
            ("contiguous", 0.0, 6000, 6000),
            ("overlap", -9.0, 9000, 0),
        ]
        .into_iter()
        .enumerate()
        {
            let transition = &summary.transitions[index];
            assert_eq!(transition.from_path, inputs[index]);
            assert_eq!(transition.to_path, inputs[index + 1]);
            assert_eq!(
                (transition.relation.as_str(), transition.gap_seconds),
                (relation, gap)
            );
            assert_eq!(
                (transition.from_end_ts_ms, transition.to_start_ts_ms),
                (from_end, to_start)
            );
        }
        write_report(&mut report, &root)?;
        let markdown = fs::read_to_string(report.report_dir.unwrap().join("snapshots_inspect.md"))?;
        assert!(markdown.contains("## Sessions"));
        assert!(markdown.contains("## Cross-session transitions"));
        assert!(markdown.contains("first&#124;line break.jsonl | true | 2 | 1 |"));
        assert!(markdown.contains("fourth.jsonl | overlap | -9.000 |"));
        let invalid = root.join("invalid.jsonl");
        fs::write(&invalid, "{")?;
        let mut mixed = inputs.to_vec();
        mixed.insert(1, invalid);
        let report = inspect_snapshots(&cfg, &mixed)?;
        assert!(!report.ok);
        assert_eq!(report.summary.sessions_invalid, 1);
        assert_eq!(report.summary.transitions.len(), 2);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn computes_exact_metrics_per_session() -> Result<()> {
        let root = report_directory(&std::env::temp_dir())?;
        let input = root.join("snapshots.jsonl");
        for (ts, fx) in [(10_000, 1.), (12_000, 1.01), (16_000, 1.02)] {
            let mut markets = fixture(ts, 100., 100.);
            let snap = &mut markets.get_mut("BTC").unwrap().snap;
            snap.okx_mark = Some(100.1);
            snap.hl_mark = Some(99.8);
            snap.okx_book.ts_ms = Some(ts - 25);
            snap.hl_book.ts_ms = Some(ts - 50);
            snap.usdc_usdt_mid = Some(fx);
            append_frame(&input, ts, &markets)?;
        }
        let cfg = load_config(None)?;
        let report = inspect_snapshots(&cfg, &[input.clone(), input])?;
        fs::remove_dir_all(root)?;
        assert!(report.ok);
        assert_eq!(report.sessions.len(), 2);
        let session = serde_json::to_value(&report.sessions[0])?;
        for (field, want) in [
            ("frames", 3.),
            ("empty_frames", 0.),
            ("fx_min", 1.),
            ("fx_max", 1.02),
        ] {
            assert_eq!(session[field].as_f64(), Some(want));
        }
        for (field, want) in [
            ("min", 2.),
            ("p50", 3.),
            ("p95", 3.9),
            ("max", 4.),
            ("mean", 3.),
        ] {
            assert_eq!(session["poll_gap_seconds"][field].as_f64(), Some(want));
        }
        let coin = &session["per_coin"]["BTC"];
        let close = |v: &Value, want: f64| {
            assert!((v.as_f64().unwrap() - want).abs() < 1e-8, "{v} vs {want}")
        };
        close(&coin["okx_spread_bps"]["p50"], 0.4);
        close(&coin["hl_spread_bps"]["p95"], 0.4);
        close(&coin["okx_mark_mid_diverge_bps"]["p95"], 10.);
        close(&coin["hl_mark_mid_diverge_bps"]["max"], 20.);
        close(&coin["okx_book_age_ms"]["max"], 25.);
        close(&coin["hl_book_age_ms"]["p95"], 50.);
        close(&coin["min_okx_top_notional_usd"], 99_998.);
        close(&coin["min_hl_top_notional_usd"], 99_998.);
        close(&coin["raw_basis_abs_bps_max"], 0.);
        Ok(())
    }

    #[test]
    fn invalid_sessions_are_reported_independently() -> Result<()> {
        let root = report_directory(&std::env::temp_dir())?;
        let input = root.join("snapshots.jsonl");
        let cfg = load_config(None)?;
        assert!(inspect_snapshots(&cfg, &[]).is_err());
        let valid = "{\"schema_version\":1,\"ts_ms\":1,\"markets\":{}}\n";
        for (content, issue) in [
            (String::new(), "0 frames"),
            (format!("{valid}{{"), "market frame line 2"),
            (
                format!(
                    "{valid}{}",
                    valid.replace("\"schema_version\":1", "\"schema_version\":99")
                ),
                "unsupported market frame schema_version",
            ),
            (
                format!("{valid}{valid}"),
                "line 2: non-increasing timestamp",
            ),
        ] {
            fs::write(&input, content)?;
            let report = inspect_snapshots(&cfg, std::slice::from_ref(&input))?;
            assert!(!report.ok);
            assert!(report.sessions[0]
                .issues
                .iter()
                .any(|text| text.contains(issue)));
        }
        fs::write(&input, [])?;
        let mut markets = fixture(1, 100., 100.);
        markets.get_mut("BTC").unwrap().snap.coin = "skhx".into();
        append_frame(&input, 1, &markets)?;
        let report = inspect_snapshots(&cfg, &[input])?;
        fs::remove_dir_all(root)?;
        assert!(!report.ok);
        assert_eq!(report.sessions[0].per_coin["BTC"].blacklisted_count, 1);
        assert!(report.sessions[0].issues[0].contains("line 1: blacklisted"));
        Ok(())
    }
}
