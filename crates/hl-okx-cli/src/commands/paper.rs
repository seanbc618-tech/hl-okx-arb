use crate::paths::{
    default_reports_dir, validate_report_dir, validate_report_dir_under_with_rust_output,
};
use anyhow::{bail, Result};
use hl_okx_core::{config::load_config, strategy::resolve_strategy_name};
use std::path::PathBuf;

#[derive(clap::Args)]
pub(crate) struct SnapshotsPackArgs {
    #[arg(long, required = true)]
    input: Vec<PathBuf>,
    #[arg(long)]
    output: PathBuf,
    #[arg(long, allow_negative_numbers = true)]
    start_ms: Option<i64>,
    #[arg(long, allow_negative_numbers = true)]
    end_ms: Option<i64>,
    #[arg(long, value_delimiter = ',')]
    coins: Option<Vec<String>>,
}

#[derive(clap::Args)]
pub(crate) struct ReplayL2Args {
    #[arg(long, required = true)]
    input: Vec<PathBuf>,
    #[arg(long, allow_negative_numbers = true)]
    start_ms: Option<i64>,
    #[arg(long, allow_negative_numbers = true)]
    end_ms: Option<i64>,
    #[arg(long)]
    strategy: Option<String>,
    #[arg(long, conflicts_with = "strategy")]
    compare_strategies: bool,
    #[arg(long)]
    entry_bps_grid: Option<String>,
    /// Export per-frame equity and simulated trade and funding CSVs.
    #[arg(long)]
    export_csv: bool,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

#[derive(clap::Args)]
pub(crate) struct PaperArgs {
    #[arg(long, default_value_t = 120)]
    duration_seconds: u64,
    #[arg(long, default_value_t = 10.0, allow_negative_numbers = true)]
    interval_seconds: f64,
    #[arg(long)]
    strategy: Option<String>,
    /// Use an isolated directory for logs and state.
    #[arg(long)]
    run_dir: Option<PathBuf>,
    /// Append complete public L2 frames to snapshots.jsonl.
    #[arg(long)]
    record_books: bool,
}

pub(crate) fn stress_l2(reports_dir: Option<PathBuf>) -> Result<i32> {
    let cfg = load_config(None)?;
    if let Some(dir) = reports_dir.as_deref() {
        validate_report_dir_under_with_rust_output(&cfg.repo_root, dir, true)?;
    }
    let report = hl_okx_core::paper::stress_l2::run_stress_l2(&cfg, reports_dir.as_deref())?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if !report.ok {
        bail!(
            "L2 stress suite passed {} of {} scenarios",
            report.scenarios_passed,
            report.scenarios_total
        );
    }
    Ok(0)
}

pub(crate) fn snapshots_pack(args: SnapshotsPackArgs) -> Result<i32> {
    let SnapshotsPackArgs {
        input,
        output,
        start_ms,
        end_ms,
        coins,
    } = args;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    validate_report_dir(parent)?;
    let cfg = load_config(None)?;
    let summary = hl_okx_core::paper::pack::pack_snapshots(
        &cfg,
        &input,
        &output,
        start_ms,
        end_ms,
        coins.as_deref(),
    )?;
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(0)
}

pub(crate) fn snapshots_inspect(
    input: Vec<PathBuf>,
    reports_dir: Option<PathBuf>,
    strict: bool,
) -> Result<i32> {
    use hl_okx_core::paper::inspect_snapshots::{inspect_snapshots, write_report};
    let cfg = load_config(None)?;
    if let Some(dir) = reports_dir.as_deref() {
        validate_report_dir_under_with_rust_output(&cfg.repo_root, dir, true)?;
    }
    let mut report = inspect_snapshots(&cfg, &input)?;
    let failed = strict && !report.ok;
    if let Some(dir) = reports_dir.as_deref().filter(|_| !failed) {
        write_report(&mut report, dir)?;
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    if failed {
        bail!("snapshot inspection failed strict validation");
    }
    Ok(0)
}

pub(crate) fn paper_report(
    run_dir: PathBuf,
    compare_dir: Vec<PathBuf>,
    reports_dir: Option<PathBuf>,
) -> Result<i32> {
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
    let destination = reports_dir.as_deref().unwrap_or(&default);
    validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
    let summary = if compare_dir.is_empty() {
        serde_json::to_string_pretty(&hl_okx_core::paper::report::summarize_run(
            &run_dir,
            destination,
        )?)?
    } else {
        let dirs: Vec<_> = std::iter::once(run_dir).chain(compare_dir).collect();
        serde_json::to_string_pretty(&hl_okx_core::paper::report::compare_runs(
            &dirs,
            destination,
        )?)?
    };
    println!("{summary}");
    Ok(0)
}

pub(crate) fn replay_l2(args: ReplayL2Args) -> Result<i32> {
    let ReplayL2Args {
        input,
        start_ms,
        end_ms,
        strategy,
        compare_strategies,
        entry_bps_grid,
        export_csv,
        reports_dir,
    } = args;
    let mut cfg = load_config(None)?;
    cfg.strategy = resolve_strategy_name(&cfg, strategy.as_deref())?;
    let default = default_reports_dir(&cfg);
    let destination = reports_dir.as_deref().unwrap_or(&default);
    validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
    let options = hl_okx_core::paper::replay::ReplayOptions {
        start_ms,
        end_ms,
        export_csv,
    };
    let summary = if compare_strategies || entry_bps_grid.is_some() {
        serde_json::to_string_pretty(&hl_okx_core::paper::replay::replay_batch_with_options(
            &cfg,
            &input,
            destination,
            compare_strategies,
            entry_bps_grid.as_deref(),
            options,
        )?)?
    } else {
        serde_json::to_string_pretty(&hl_okx_core::paper::replay::replay_with_options(
            cfg,
            &input,
            destination,
            options,
        )?)?
    };
    println!("{summary}");
    Ok(0)
}

pub(crate) fn paper(args: PaperArgs) -> Result<i32> {
    let PaperArgs {
        duration_seconds,
        interval_seconds,
        strategy,
        run_dir,
        record_books,
    } = args;
    if let Some(dir) = &run_dir {
        validate_report_dir(dir)?;
    }
    let mut cfg = load_config(None)?;
    cfg.strategy = resolve_strategy_name(&cfg, strategy.as_deref())?;
    hl_okx_core::paper::runtime::run(
        cfg,
        duration_seconds,
        interval_seconds,
        run_dir.as_deref(),
        record_books,
    )?;
    Ok(0)
}
