use anyhow::Result;
use hl_okx_core::{
    config::load_config,
    global::paper::{report, runtime},
};
use std::path::PathBuf;

#[derive(clap::Args)]
pub(crate) struct GlobalPaperArgs {
    #[arg(
        long,
        required_unless_present = "replay_snapshots",
        conflicts_with = "replay_snapshots"
    )]
    targets_file: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["targets_file", "resume_dir", "max_polls", "stop_on_hard_circuit"])]
    replay_snapshots: Option<PathBuf>,
    #[arg(
        long,
        required_unless_present = "resume_dir",
        conflicts_with = "resume_dir"
    )]
    reports_dir: Option<PathBuf>,
    #[arg(long)]
    resume_dir: Option<PathBuf>,
    #[arg(long, default_value_t = 60)]
    interval_seconds: u64,
    #[arg(long, default_value_t = 3600)]
    duration_seconds: u64,
    #[arg(long)]
    max_polls: Option<u64>,
    #[arg(long)]
    stop_on_hard_circuit: bool,
}

pub(crate) fn global_paper(args: GlobalPaperArgs) -> Result<i32> {
    let config = load_config(None)?;
    let dir = match (args.replay_snapshots, args.targets_file) {
        (Some(input), None) => runtime::replay(
            &config,
            &input,
            args.reports_dir
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("missing reports-dir"))?,
        )?,
        (None, Some(input)) => runtime::run_live(
            &config,
            &input,
            args.reports_dir.as_deref(),
            args.resume_dir.as_deref(),
            &runtime::PaperRunOptions {
                interval_seconds: args.interval_seconds,
                duration_seconds: args.duration_seconds,
                max_polls: args.max_polls,
                stop_on_hard_circuit: args.stop_on_hard_circuit,
            },
        )?,
        _ => anyhow::bail!("choose targets-file or replay-snapshots"),
    };
    println!("{}", dir.display());
    Ok(0)
}

#[derive(clap::Args)]
pub(crate) struct GlobalPaperReportArgs {
    #[arg(long)]
    run_dir: PathBuf,
    #[arg(long)]
    reports_dir: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

pub(crate) fn global_paper_report(args: GlobalPaperReportArgs) -> Result<i32> {
    let config = load_config(None)?;
    let report = report::write_report(
        &config,
        &args.run_dir,
        args.reports_dir.as_deref().unwrap_or(&args.run_dir),
    )?;
    println!(
        "{}",
        if args.json {
            serde_json::to_string_pretty(&report)?
        } else {
            report.markdown()?
        }
    );
    Ok(0)
}
