//! Offline preflight checks and optional report output.

use crate::{
    config::load_config,
    config_check::check_config,
    download::report_directory,
    inspect::inspect_archives,
    paper::{acceptance, stress_l2},
};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks_passed: usize,
    pub checks_total: usize,
    pub elapsed_ms: u64,
    pub report_dir: Option<PathBuf>,
    pub default_lock_present: bool,
    pub checks: Vec<DoctorCheck>,
}

#[derive(Serialize)]
pub struct DoctorCheck {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
    pub metrics: Value,
}

fn check(name: &'static str, outcome: Result<(bool, Value)>) -> DoctorCheck {
    match outcome {
        Ok((ok, metrics)) => DoctorCheck {
            name,
            ok,
            detail: if ok {
                "passed"
            } else {
                "check reported failure"
            }
            .into(),
            metrics,
        },
        Err(error) => DoctorCheck {
            name,
            ok: false,
            detail: format!("{error:#}"),
            metrics: Value::Null,
        },
    }
}

pub fn run_doctor(reports_dir: Option<&Path>) -> Result<DoctorReport> {
    let start = Instant::now();
    let cfg = load_config(None);
    let repo_root = crate::config::default_repo_root();
    let config = || {
        cfg.as_ref()
            .map_err(|error| anyhow::anyhow!("load configuration: {error:#}"))
    };
    let root = || {
        repo_root
            .as_deref()
            .map_err(|error| anyhow::anyhow!("locate repository: {error:#}"))
    };
    let default_lock_present =
        root().is_ok_and(|root| root.join("paper/state/paper.lock").exists());
    let checks = vec![
        check("config_check", check_config(None).and_then(|report| Ok((report.ok, serde_json::to_value(report)?)))),
        check("paper_acceptance", config().and_then(acceptance::check).map(|doc| (doc["ok"] == true, doc))),
        check("stress_l2", config().and_then(|cfg| stress_l2::run_stress_l2(cfg, None))
            .and_then(|report| Ok((report.ok && report.scenarios_passed == 6 && report.scenarios_total == 6, serde_json::to_value(report)?)))),
        check("frozen_btc_archive", root().and_then(|root| inspect_archives(&root.join("backtest/data/btc_30d.json")))
            .map(|doc| (doc["complete"] == true, doc))),
        check("protected_artifacts", root().map(|root| {
            let dirs: Vec<_> = ["backtest/data", "paper/reports", "research"].into_iter().map(|name| {
                let result = fs::read_dir(root.join(name)).and_then(|mut entries| entries.try_for_each(|entry| entry.map(|_| ())));
                json!({"path": name, "readable": result.is_ok(), "error": result.err().map(|e| e.to_string())})
            }).collect();
            (dirs.iter().all(|dir| dir["readable"] == true), json!({"directories":dirs,"default_lock_present":default_lock_present}))
        })),
    ];
    let checks_passed = checks.iter().filter(|check| check.ok).count();
    let report = DoctorReport {
        ok: checks_passed == checks.len(),
        checks_passed,
        checks_total: checks.len(),
        elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        report_dir: reports_dir.map(report_directory).transpose()?,
        default_lock_present,
        checks,
    };
    if let Some(dir) = &report.report_dir {
        fs::write(dir.join("doctor.json"), serde_json::to_vec_pretty(&report)?)
            .context("write doctor.json")?;
        let mut markdown = format!(
            "# Offline preflight\n\nChecks passed: {}/{}\n\nDefault paper lock present: {}\n",
            report.checks_passed, report.checks_total, report.default_lock_present
        );
        for item in &report.checks {
            writeln!(
                markdown,
                "\n## {}\n\n{} — {}\n\n```json\n{}\n```",
                item.name,
                if item.ok { "PASS" } else { "FAIL" },
                item.detail,
                serde_json::to_string_pretty(&item.metrics)?
            )?;
        }
        fs::write(dir.join("doctor.md"), markdown).context("write doctor.md")?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_checks_pass_and_reports_are_written() -> Result<()> {
        let root = report_directory(&std::env::temp_dir())?;
        let result = run_doctor(Some(&root));
        let report = result?;
        let dir = report.report_dir.as_ref().context("missing report path")?;
        let json: Value = serde_json::from_slice(&fs::read(dir.join("doctor.json"))?)?;
        let markdown = fs::read_to_string(dir.join("doctor.md"))?;
        fs::remove_dir_all(root)?;
        assert!(report.ok, "{json:#}");
        assert_eq!((report.checks_passed, report.checks_total), (5, 5));
        assert_eq!(json, serde_json::to_value(report)?);
        assert!(markdown.contains("Checks passed: 5/5"));
        Ok(())
    }
}
