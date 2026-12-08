use crate::paths::validate_report_dir_under_with_rust_output;
use anyhow::{bail, Result};
use hl_okx_core::{config::load_config, strategy::list_strategies};
use std::path::PathBuf;

pub(crate) fn list() -> i32 {
    for row in list_strategies() {
        let default = if row.default { " default" } else { "" };
        let directional = if row.directional { " directional" } else { "" };
        println!("{}{default}{directional}", row.name);
        if !row.summary.is_empty() {
            println!("  {}", row.summary);
        }
    }
    0
}

pub(crate) fn doctor(reports_dir: Option<PathBuf>) -> Result<i32> {
    if let Some(dir) = reports_dir.as_deref() {
        let root = hl_okx_core::config::default_repo_root()?;
        validate_report_dir_under_with_rust_output(&root, dir, true)?;
    }
    let report = hl_okx_core::doctor::run_doctor(reports_dir.as_deref())?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(i32::from(!report.ok))
}

pub(crate) fn config_check(config: Option<PathBuf>) -> Result<i32> {
    let report = hl_okx_core::config_check::check_config(config.as_deref())?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if !report.ok {
        let failed = report
            .checks
            .iter()
            .filter(|check| !check.ok)
            .map(|check| check.name)
            .collect::<Vec<_>>();
        bail!("configuration failed checks: {}", failed.join(", "));
    }
    Ok(0)
}

pub(crate) fn accept() -> Result<i32> {
    let result = hl_okx_core::paper::acceptance::check(&load_config(None)?)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(0)
}
