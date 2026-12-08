//! Shared report-path validation and allocation.

use anyhow::Result;
use hl_okx_core::{config::load_config, Config};
use std::path::{Path, PathBuf};

pub(crate) fn default_reports_dir(cfg: &Config) -> PathBuf {
    hl_okx_core::sim::default_reports(cfg)
}

pub(crate) fn output(destination: Option<&Path>) -> Result<PathBuf> {
    let cfg = load_config(None)?;
    let default = default_reports_dir(&cfg);
    let dir = hl_okx_core::download::report_directory(destination.unwrap_or(&default))?;
    println!("reports {}", dir.display());
    Ok(dir)
}

pub(crate) fn validated_output(destination: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = destination {
        validate_report_dir(dir)?;
    }
    output(destination)
}

pub(crate) fn validate_report_dir(dir: &std::path::Path) -> Result<()> {
    let cfg = load_config(None)?;
    validate_report_dir_under(&cfg.repo_root, dir)
}

fn validate_report_dir_under(repo_root: &std::path::Path, dir: &std::path::Path) -> Result<()> {
    validate_report_dir_under_with_rust_output(repo_root, dir, false)
}

pub(crate) fn validate_report_dir_under_with_rust_output(
    repo_root: &std::path::Path,
    dir: &std::path::Path,
    allow_rust: bool,
) -> Result<()> {
    hl_okx_core::venues::paths::resolve_output_dir(repo_root, dir, allow_rust).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::validate_report_dir_under;
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn validate_report_dir_rejects_protected_and_parent_traversal() {
        let root = repo_root();
        assert!(validate_report_dir_under(&root, &root.join("backtest/data")).is_err());
        assert!(validate_report_dir_under(&root, &root.join("paper/reports/new_sub")).is_err());
        assert!(
            validate_report_dir_under(&root, &root.join("nonexistent_dir/../backtest/data"))
                .is_err()
        );
        assert!(
            validate_report_dir_under(&root, &root.join("nonexistent_dir/../research/sub"))
                .is_err()
        );
        assert!(
            validate_report_dir_under(&root, &std::env::temp_dir().join("hl-okx-test-out")).is_ok()
        );
    }
}
