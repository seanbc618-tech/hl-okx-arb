use crate::paths::{
    default_reports_dir, validate_report_dir, validate_report_dir_under_with_rust_output,
    validated_output,
};
use anyhow::{bail, Context, Result};
use hl_okx_core::{
    config::load_config,
    venues::{edge_report::run_edge_search, scan::run_scan},
};
use std::path::PathBuf;

#[derive(clap::Args)]
pub(crate) struct DownloadVenueArgs {
    #[arg(long)]
    venue: String,
    #[arg(long)]
    coin: String,
    #[arg(long, allow_negative_numbers = true)]
    start_ms: i64,
    #[arg(long, allow_negative_numbers = true)]
    end_ms: i64,
    #[arg(long)]
    output_dir: PathBuf,
}

#[derive(clap::Args)]
pub(crate) struct ScanArgs {
    #[arg(long)]
    watch: bool,
    #[arg(long, default_value_t = 300, requires = "watch")]
    duration_seconds: u64,
    #[arg(
        long,
        default_value_t = 15.0,
        allow_negative_numbers = true,
        requires = "watch"
    )]
    interval_seconds: f64,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
}

pub(crate) fn archive_inspect(
    path: PathBuf,
    reports_dir: Option<PathBuf>,
    strict: bool,
) -> Result<i32> {
    if let Some(dir) = reports_dir.as_deref() {
        let cfg = load_config(None)?;
        validate_report_dir_under_with_rust_output(&cfg.repo_root, dir, true)?;
    }
    let mut doc = hl_okx_core::inspect::inspect_archives(&path)?;
    let failed = strict && doc["complete"] != true;
    if !failed {
        if let Some(dir) = reports_dir.as_deref() {
            hl_okx_core::inspect::write_inspection(&mut doc, dir)?;
        }
    }
    println!("{}", serde_json::to_string_pretty(&doc)?);
    if failed {
        bail!("archive inspection failed strict validation");
    }
    Ok(0)
}

pub(crate) fn watch_report(input: Vec<PathBuf>, reports_dir: Option<PathBuf>) -> Result<i32> {
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
    let destination = reports_dir.as_deref().unwrap_or(&default);
    validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
    let doc = hl_okx_core::venues::watch::summarize_watch_logs(&cfg, &input, destination)?;
    println!("{}", serde_json::to_string_pretty(&doc)?);
    Ok(0)
}

pub(crate) fn download(coin: String, days: i64, output_dir: PathBuf) -> Result<i32> {
    validate_report_dir(&output_dir)?;
    let file = hl_okx_core::download::linear(&load_config(None)?, &coin, days, &output_dir)?;
    println!("{}", file.display());
    Ok(0)
}

pub(crate) fn download_venue(args: DownloadVenueArgs) -> Result<i32> {
    let DownloadVenueArgs {
        venue,
        coin,
        start_ms,
        end_ms,
        output_dir,
    } = args;
    validate_report_dir(&output_dir)?;
    let cfg = load_config(None)?;
    let path =
        hl_okx_core::download::venue_history(&cfg, &venue, &coin, start_ms, end_ms, &output_dir)?;
    println!("{}", path.display());
    Ok(0)
}

pub(crate) fn download_fx(start_ms: i64, end_ms: i64, output_dir: PathBuf) -> Result<i32> {
    validate_report_dir(&output_dir)?;
    println!(
        "{}",
        hl_okx_core::download::fx_history(start_ms, end_ms, &output_dir)?.display()
    );
    Ok(0)
}

pub(crate) fn research_snapshot(detailed: bool, reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
    let cfg = load_config(None)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .try_into()?;
    let snapshot = hl_okx_core::venues::scan::fetch_public_snapshot(&cfg, now)?;
    let dir = report_dir
        .as_deref()
        .context("missing research snapshot report directory")?;
    hl_okx_core::download::write_new_json(&dir.join("public_snapshot.json"), &snapshot)?;
    if detailed {
        hl_okx_core::research::collect(&cfg, dir)?;
    }
    Ok(0)
}

fn scan_watch(
    duration_seconds: u64,
    interval_seconds: f64,
    reports_dir: Option<PathBuf>,
) -> Result<i32> {
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
    let destination = reports_dir.as_deref().unwrap_or(&default);
    validate_report_dir_under_with_rust_output(&cfg.repo_root, destination, true)?;
    let doc = hl_okx_core::venues::watch::run_scan_watch(
        &cfg,
        duration_seconds,
        interval_seconds,
        destination,
    )?;
    println!("{}", serde_json::to_string_pretty(&doc)?);
    Ok(0)
}

pub(crate) fn scan(args: ScanArgs) -> Result<i32> {
    let ScanArgs {
        watch,
        duration_seconds,
        interval_seconds,
        reports_dir,
    } = args;
    if watch {
        return scan_watch(duration_seconds, interval_seconds, reports_dir);
    }
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
    let cfg = load_config(None)?;
    let doc = run_scan(&cfg, true, report_dir.as_deref(), None)?;
    let counts = &doc["counts"];
    println!(
        "scan {} beijing {} scanned {} skipped {} basis_clears {} funding_clears {} orders_submitted {}",
        doc["clock"]["utc"].as_str().unwrap_or(""),
        doc["clock"]["beijing"].as_str().unwrap_or(""),
        counts["scanned"],
        counts["skipped"],
        counts["basis_clears"],
        counts["funding_clears"],
        doc["orders_submitted"]
    );
    if let Some(wrote) = doc.get("wrote") {
        println!("wrote {}", wrote["markdown"].as_str().unwrap_or(""));
        println!("wrote {}", wrote["json"].as_str().unwrap_or(""));
    }
    Ok(0)
}

pub(crate) fn edge_search(reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
    let cfg = load_config(None)?;
    let doc = run_edge_search(&cfg, true, report_dir.as_deref())?;
    println!("{}", doc["verdict"].as_str().unwrap_or(""));
    if let Some(wrote) = doc.get("wrote") {
        println!("wrote {}", wrote["markdown"].as_str().unwrap_or(""));
        println!("wrote {}", wrote["json"].as_str().unwrap_or(""));
    }
    Ok(0)
}

pub(crate) fn rtt(reports_dir: Option<PathBuf>) -> Result<i32> {
    let report_dir = Some(validated_output(reports_dir.as_deref())?);
    if hl_okx_core::paper::runtime::rtt(&load_config(None)?, report_dir.as_deref())? {
        Ok(0)
    } else {
        Ok(2)
    }
}
