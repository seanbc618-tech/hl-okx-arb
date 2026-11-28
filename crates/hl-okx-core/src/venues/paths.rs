//! Refuse writes that would replace a locked cache or an already-landed report.

use anyhow::{bail, Result};
use std::path::Path;

const LOCKED_NAMES: &[&str] = &["btc_30d.json", "btc_30d_refresh.json"];
const LOCKED_SUFFIXES: &[&str] = &["_30d.json", "_90d.json", "_180d.json"];
const BLOCKED_REPORT_PREFIXES: &[&str] = &[
    "MULTI_PAIR",
    "BTC_BACKTEST",
    "backtest_hl_okx",
    "backtest_funding",
    "backtest_grid",
    "backtest_ma_trend",
    "backtest_patient",
    "backtest_overlap",
    "backtest_okx_perp",
    "stress_alt_basis",
    "CROSS_VENUE_PAIRS",
];

pub fn assert_safe_cache_path(path: &Path) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if LOCKED_NAMES.contains(&name) || LOCKED_SUFFIXES.iter().any(|s| name.ends_with(s)) {
        bail!("refusing to write locked or legacy cache name {name}");
    }
    let in_xvenue = path.components().any(|c| c.as_os_str() == "xvenue");
    if !in_xvenue {
        bail!(
            "venue caches must live under backtest/data/xvenue, not {}",
            path.display()
        );
    }
    Ok(())
}

pub fn assert_safe_report_path(path: &Path) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if BLOCKED_REPORT_PREFIXES.iter().any(|p| name.starts_with(p)) {
        bail!("refusing to rewrite locked report {name}");
    }
    Ok(())
}

/// Reports this port is allowed to refresh land under `paper/reports/rust/`
/// unless the caller passes an explicit directory that is not the locked tree.
pub fn rust_reports_dir(repo: &Path) -> std::path::PathBuf {
    repo.join("paper/reports/rust")
}
