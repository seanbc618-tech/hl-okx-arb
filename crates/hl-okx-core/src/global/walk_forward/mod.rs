//! Rolling out-of-sample basis and funding validation using frozen training allocations.
use super::{
    basis_carry::validate_entry_basis,
    basis_portfolio::{load_basis_archives, BasisPortfolioConfig},
};
use crate::{
    download::report_directory, paper::runtime::csv_row, venues::paths::resolve_output_dir, Config,
};
use anyhow::{ensure, Result};
use serde::Serialize;
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize)]
pub struct WalkForwardConfig {
    pub train_days: u32,
    pub test_days: u32,
    pub step_days: u32,
    pub portfolio: BasisPortfolioConfig,
    pub carry_over: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_entry_basis_bps: Option<f64>,
}

impl Default for WalkForwardConfig {
    fn default() -> Self {
        Self {
            train_days: 7,
            test_days: 7,
            step_days: 7,
            portfolio: BasisPortfolioConfig::default(),
            carry_over: false,
            min_entry_basis_bps: None,
        }
    }
}

impl WalkForwardConfig {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.train_days > 0 && self.test_days > 0 && self.step_days > 0,
            "train-days, test-days and step-days must be at least 1"
        );
        ensure!(
            !self.carry_over || self.step_days == self.test_days,
            "carry-over requires step-days == test-days"
        );
        validate_entry_basis(self.min_entry_basis_bps)?;
        self.portfolio.validate()
    }
}

#[derive(Serialize)]
pub struct WalkForwardPairOos {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub notional_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub train_hourly_vol_bps: Option<f64>,
    pub train_net_apr_pct: f64,
    pub oos_net_apr_pct: f64,
    pub oos_net_usd: f64,
    pub oos_max_dd_bps: f64,
    pub positive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_notional_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_entry_ts_ms: Option<i64>,
}

#[derive(Serialize)]
pub struct WalkForwardFold {
    pub fold_index: usize,
    pub train_start_ms: i64,
    pub train_end_ms: i64,
    pub test_start_ms: i64,
    pub test_end_ms: i64,
    pub selected_pairs: usize,
    pub allocated_capital_usd: f64,
    pub train_net_apr_pct: f64,
    pub train_max_dd_bps: f64,
    pub oos_funding_gross_usd: f64,
    pub turnover_notional_usd: f64,
    pub oos_basis_pnl_usd: f64,
    pub oos_round_trip_cost_usd: f64,
    pub oos_combined_net_usd: f64,
    pub oos_net_return_pct: f64,
    pub oos_net_apr_pct: f64,
    pub oos_max_dd_bps: f64,
    pub oos_diversification_ratio: Option<f64>,
    pub pair_results: Vec<WalkForwardPairOos>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_basis_skipped_pairs: Option<usize>,
}

#[derive(Serialize)]
pub struct WalkForwardReport {
    pub report_dir: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub config: WalkForwardConfig,
    pub common_start_ms: i64,
    pub common_end_ms: i64,
    pub folds_evaluated: usize,
    pub positive_oos_folds: usize,
    pub fold_hit_rate_pct: f64,
    pub total_oos_funding_gross_usd: f64,
    pub total_oos_basis_pnl_usd: f64,
    pub total_oos_round_trip_cost_usd: f64,
    pub total_oos_combined_net_usd: f64,
    pub oos_total_return_pct: f64,
    pub oos_span_days: f64,
    pub oos_annualized_apr_pct: f64,
    pub worst_fold_oos_dd_bps: f64,
    pub avg_fold_utilization_pct: f64,
    pub total_turnover_notional_usd: f64,
    pub avg_fold_turnover_pct: f64,
    pub pair_oos_hit_rate_pct: Option<f64>,
    pub train_vs_oos_apr_decay_pct: f64,
    pub folds: Vec<WalkForwardFold>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_basis_skipped_pairs: Option<usize>,
    pub return_scope: &'static str,
}

pub fn run_walk_forward(
    config: &Config,
    inputs: &[PathBuf],
    cfg: &WalkForwardConfig,
    reports_dir: Option<&Path>,
) -> Result<WalkForwardReport> {
    cfg.validate()?;
    ensure!(
        !inputs.is_empty(),
        "at least one --archive-file is required"
    );
    ensure!(
        !cfg.portfolio.export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let archives = load_basis_archives(config, inputs)?;
    let mut report = run_walk_forward_eval(&archives, cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        if cfg.portfolio.export_csv {
            let path = dir.join("global_walk_forward_folds.csv");
            fs::write(&path, report.csv())?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_walk_forward.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_walk_forward.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl WalkForwardReport {
    fn csv(&self) -> String {
        let mut out=String::from("fold_index,train_start_ms,train_end_ms,test_start_ms,test_end_ms,selected_pairs,allocated_capital_usd,train_net_apr_pct,train_max_dd_bps,oos_funding_gross_usd,oos_basis_pnl_usd,oos_round_trip_cost_usd,oos_combined_net_usd,oos_net_return_pct,oos_net_apr_pct,oos_max_dd_bps,oos_diversification_ratio,turnover_notional_usd\r\n");
        for f in &self.folds {
            out.push_str(&csv_row([
                f.fold_index.to_string(),
                f.train_start_ms.to_string(),
                f.train_end_ms.to_string(),
                f.test_start_ms.to_string(),
                f.test_end_ms.to_string(),
                f.selected_pairs.to_string(),
                f.allocated_capital_usd.to_string(),
                f.train_net_apr_pct.to_string(),
                f.train_max_dd_bps.to_string(),
                f.oos_funding_gross_usd.to_string(),
                f.oos_basis_pnl_usd.to_string(),
                f.oos_round_trip_cost_usd.to_string(),
                f.oos_combined_net_usd.to_string(),
                f.oos_net_return_pct.to_string(),
                f.oos_net_apr_pct.to_string(),
                f.oos_max_dd_bps.to_string(),
                f.oos_diversification_ratio
                    .map_or_else(String::new, |v| v.to_string()),
                f.turnover_notional_usd.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    pub(super) fn markdown(&self) -> Result<String> {
        let entry_summary = self
            .entry_basis_skipped_pairs
            .map_or_else(String::new, |skipped| {
                format!("Entry gate skipped {skipped} pair-fold additions.\n\n")
            });
        let mut out=format!("# Global basis walk-forward\n\n{}\n\n{} folds, {} positive, {:.2}% fold hit rate. Net OOS USD {:.6}, fixed-capital annualized APR {:.6}%. One-way turnover USD {:.2}, average {:.2}% of capital per fold.\n\n{entry_summary}| Fold | Train start ms | Test start ms | Test end ms | Pairs | Allocated USD | Train APR % | OOS net USD | OOS APR % | OOS DD bps |\n|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n",self.return_scope,
            self.folds_evaluated,self.positive_oos_folds,self.fold_hit_rate_pct,self.total_oos_combined_net_usd,self.oos_annualized_apr_pct,self.total_turnover_notional_usd,self.avg_fold_turnover_pct);
        for f in &self.folds {
            writeln!(
                out,
                "| {} | {} | {} | {} | {} | {:.2} | {:.4} | {:.6} | {:.4} | {:.4} |",
                f.fold_index,
                f.train_start_ms,
                f.test_start_ms,
                f.test_end_ms,
                f.selected_pairs,
                f.allocated_capital_usd,
                f.train_net_apr_pct,
                f.oos_combined_net_usd,
                f.oos_net_apr_pct,
                f.oos_max_dd_bps
            )?;
        }
        Ok(out)
    }
}

mod engine;
pub use engine::run_walk_forward_eval;
#[cfg(test)]
mod tests;
