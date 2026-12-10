//! Offline multi-pair portfolio allocation and hourly combined basis/funding MTM.
use super::{
    basis_carry::BasisCarryArchive, basis_matrix::BasisMatrixArchiveBundle, carry::CarryEvalConfig,
    portfolio::ExposureRow, regime::RegimeClass,
};
use crate::{
    download::report_directory,
    paper::runtime::csv_row,
    universe::{is_banned, is_banned_from_cfg},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RankBy {
    #[default]
    Apr,
    Calmar,
    #[serde(rename = "funding-apr")]
    FundingApr,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WeightMode {
    #[default]
    Greedy,
    InvVol,
}

impl WeightMode {
    fn is_greedy(&self) -> bool {
        *self == Self::Greedy
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct BasisPortfolioConfig {
    #[serde(default, skip_serializing_if = "WeightMode::is_greedy")]
    pub weight_mode: WeightMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_per_pair_pct: Option<f64>,
    pub capital_usd: f64,
    pub extra_slip_bps: f64,
    pub max_per_asset_pct: f64,
    pub max_per_venue_pct: f64,
    pub max_long_venue_pct: Option<f64>,
    pub max_short_venue_pct: Option<f64>,
    pub max_pairs: usize,
    pub min_combined_apr_pct: f64,
    pub max_combined_dd_bps: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_persistence_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_pair_corr: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_quote_mismatch_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_regime: Option<RegimeClass>,
    pub rank_by: RankBy,
    pub export_csv: bool,
}
impl Default for BasisPortfolioConfig {
    fn default() -> Self {
        Self {
            weight_mode: WeightMode::Greedy,
            max_per_pair_pct: None,
            capital_usd: 100_000.,
            extra_slip_bps: 4.,
            max_per_asset_pct: 25.,
            max_per_venue_pct: 40.,
            max_long_venue_pct: None,
            max_short_venue_pct: None,
            max_pairs: 8,
            min_combined_apr_pct: 2.,
            max_combined_dd_bps: 100.,
            min_persistence_pct: None,
            max_pair_corr: None,
            max_quote_mismatch_pct: None,
            min_regime: None,
            rank_by: RankBy::Apr,
            export_csv: false,
        }
    }
}
impl BasisPortfolioConfig {
    pub(super) fn eval(&self, notional_usd: f64) -> CarryEvalConfig {
        CarryEvalConfig {
            notional_usd,
            extra_slip_bps: self.extra_slip_bps,
        }
    }
    pub(crate) fn validate(&self) -> Result<()> {
        self.eval(self.capital_usd)
            .validate()
            .context("invalid capital-usd or extra-slip-bps")?;
        for (name, v) in [
            ("max-per-pair-pct", self.max_per_pair_pct.unwrap_or(100.)),
            ("max-per-asset-pct", self.max_per_asset_pct),
            ("max-per-venue-pct", self.max_per_venue_pct),
            (
                "max-long-venue-pct",
                self.max_long_venue_pct.unwrap_or(self.max_per_venue_pct),
            ),
            (
                "max-short-venue-pct",
                self.max_short_venue_pct.unwrap_or(self.max_per_venue_pct),
            ),
        ] {
            ensure!(v > 0. && v <= 100., "{name} must be in (0, 100]");
        }
        ensure!(
            self.min_persistence_pct
                .is_none_or(|v| (0. ..=100.).contains(&v)),
            "min-persistence-pct must be in [0, 100]"
        );
        ensure!(
            self.max_pair_corr.is_none_or(|v| v > 0. && v <= 1.),
            "max-pair-corr must be in (0, 1]"
        );
        ensure!(
            self.max_quote_mismatch_pct
                .is_none_or(|v| (0. ..=100.).contains(&v)),
            "max-quote-mismatch-pct must be in [0, 100]"
        );
        ensure!(
            self.min_regime != Some(RegimeClass::Negative),
            "invalid min-regime"
        );
        ensure!(self.max_pairs > 0, "max-pairs must be at least 1");
        ensure!(
            self.min_combined_apr_pct.is_finite(),
            "min-combined-apr-pct must be finite"
        );
        ensure!(
            self.max_combined_dd_bps.is_finite() && self.max_combined_dd_bps >= 0.,
            "max-combined-dd-bps must be finite and nonnegative"
        );
        Ok(())
    }
    fn split(&self) -> bool {
        self.max_long_venue_pct.is_some() || self.max_short_venue_pct.is_some()
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct PairKey {
    canonical_asset: String,
    long_venue: String,
    short_venue: String,
}
impl PairKey {
    fn new(a: &BasisCarryArchive) -> Self {
        Self {
            canonical_asset: a.carry.canonical_asset.to_ascii_uppercase(),
            long_venue: a.carry.long_venue.clone(),
            short_venue: a.carry.short_venue.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct BasisPortfolioAllocation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hourly_vol_bps: Option<f64>,
    pub long_symbol: String,
    pub short_symbol: String,
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub notional_usd: f64,
    pub combined_net_apr_pct: f64,
    pub funding_net_apr_pct: f64,
    pub combined_max_dd_bps: f64,
    pub combined_calmar_ratio: Option<f64>,
    pub funding_gross_usd: f64,
    pub basis_pnl_usd: f64,
    pub round_trip_cost_usd: f64,
    pub combined_net_usd: f64,
}
#[derive(Serialize)]
pub struct BasisPortfolioExcluded {
    #[serde(flatten)]
    key: PairKey,
    pub reasons: Vec<&'static str>,
}
#[derive(Clone, Copy, Serialize)]
pub struct BasisPortfolioHourlyRow {
    pub ts_ms: i64,
    pub cumulative_funding_usd: f64,
    pub cumulative_basis_usd: f64,
    pub cumulative_net_usd: f64,
}
#[derive(Serialize)]
pub struct BasisPortfolioDailyRow {
    pub utc_date: String,
    pub daily_net_change_usd: f64,
    pub cumulative_funding_usd: f64,
    pub cumulative_basis_usd: f64,
    pub cumulative_net_usd: f64,
    pub cumulative_net_pct: f64,
}
#[derive(Serialize)]
pub struct BasisPortfolioReport {
    pub report_dir: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub config: BasisPortfolioConfig,
    pub capital_usd: f64,
    pub allocated_capital_usd: f64,
    pub idle_capital_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote_mismatch_notional_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote_mismatch_pct_of_capital: Option<f64>,
    pub utilization_pct: f64,
    pub held_start_ms: Option<i64>,
    pub held_end_ms: Option<i64>,
    pub actual_span_days: f64,
    pub total_funding_gross_usd: f64,
    pub total_basis_pnl_usd: f64,
    pub total_round_trip_cost_usd: f64,
    pub total_combined_net_usd: f64,
    pub portfolio_combined_net_return_pct: f64,
    pub portfolio_combined_net_apr_pct: f64,
    pub portfolio_combined_max_dd_usd: f64,
    pub portfolio_combined_max_dd_bps: f64,
    pub weighted_pair_dd_bps: f64,
    pub diversification_ratio: Option<f64>,
    pub daily_mtm_sharpe_ann: Option<f64>,
    pub portfolio_combined_calmar: Option<f64>,
    pub asset_exposure: BTreeMap<String, ExposureRow>,
    pub venue_exposure: BTreeMap<String, ExposureRow>,
    pub long_venue_exposure: BTreeMap<String, ExposureRow>,
    pub short_venue_exposure: BTreeMap<String, ExposureRow>,
    pub allocations: Vec<BasisPortfolioAllocation>,
    pub hourly_curve: Vec<BasisPortfolioHourlyRow>,
    pub daily_curve: Vec<BasisPortfolioDailyRow>,
    pub excluded: Vec<BasisPortfolioExcluded>,
    pub return_scope: &'static str,
}

pub(crate) fn ensure_not_banned(a: &BasisCarryArchive, config: Option<&Config>) -> Result<()> {
    for symbol in [
        &a.carry.canonical_asset,
        &a.carry.long_symbol,
        &a.carry.short_symbol,
    ] {
        ensure!(
            !is_banned(symbol, None, None)
                && !config.is_some_and(|cfg| is_banned_from_cfg(symbol, cfg)),
            "blacklisted carry symbol {symbol}"
        );
    }
    Ok(())
}

pub(crate) fn load_basis_archives(
    config: &Config,
    inputs: &[PathBuf],
) -> Result<Vec<BasisCarryArchive>> {
    let mut archives = Vec::new();
    for path in inputs {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum ArchiveInput {
            Matrix(BasisMatrixArchiveBundle),
            Pair(BasisCarryArchive),
        }
        let input = serde_json::from_slice(
            &fs::read(path).with_context(|| format!("read {}", path.display()))?,
        )
        .with_context(|| format!("parse {}", path.display()))?;
        let bundle = match input {
            ArchiveInput::Matrix(bundle) => bundle,
            ArchiveInput::Pair(pair) => BasisMatrixArchiveBundle {
                archives: vec![pair],
                skipped: Vec::new(),
                window: None,
            },
        };
        for a in &bundle.archives {
            ensure_not_banned(a, Some(config))?;
        }
        for row in &bundle.skipped {
            ensure!(
                !is_banned(&row.canonical_asset, None, None)
                    && !is_banned_from_cfg(&row.canonical_asset, config),
                "blacklisted asset {}",
                row.canonical_asset
            );
        }
        archives.extend(bundle.archives);
    }
    Ok(archives)
}

pub fn run_basis_portfolio(
    config: &Config,
    inputs: &[PathBuf],
    cfg: &BasisPortfolioConfig,
    reports_dir: Option<&Path>,
) -> Result<BasisPortfolioReport> {
    cfg.validate()?;
    ensure!(!inputs.is_empty(), "at least one archive-file is required");
    ensure!(
        !cfg.export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|dir| resolve_output_dir(&config.repo_root, dir, false))
        .transpose()?;
    let archives = load_basis_archives(config, inputs)?;
    let mut report = allocate_basis_portfolio(&archives, cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        if cfg.export_csv {
            let path = dir.join("global_basis_portfolio_daily.csv");
            fs::write(&path, report.csv())?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_basis_portfolio.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_basis_portfolio.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl BasisPortfolioReport {
    fn csv(&self) -> String {
        let mut out=String::from("utc_date,daily_net_change_usd,cumulative_funding_usd,cumulative_basis_usd,cumulative_net_usd,cumulative_net_pct\r\n");
        for row in &self.daily_curve {
            out.push_str(&csv_row([
                row.utc_date.clone(),
                row.daily_net_change_usd.to_string(),
                row.cumulative_funding_usd.to_string(),
                row.cumulative_basis_usd.to_string(),
                row.cumulative_net_usd.to_string(),
                row.cumulative_net_pct.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    pub(super) fn markdown(&self) -> Result<String> {
        let mut out=format!("# Global basis portfolio\n\n{}\n\n## Portfolio Summary\n\n| Metric | Value |\n|---|---:|\n",self.return_scope);
        for (label, value) in [
            ("Allocated USD", Some(self.allocated_capital_usd)),
            ("Idle USD", Some(self.idle_capital_usd)),
            ("Net USD", Some(self.total_combined_net_usd)),
            ("Net APR %", Some(self.portfolio_combined_net_apr_pct)),
            ("MTM drawdown bps", Some(self.portfolio_combined_max_dd_bps)),
            (
                "Weighted pair drawdown bps",
                Some(self.weighted_pair_dd_bps),
            ),
            ("Diversification ratio", self.diversification_ratio),
            ("Combined Calmar", self.portfolio_combined_calmar),
            ("Daily MTM Sharpe", self.daily_mtm_sharpe_ann),
        ] {
            let text = value.map_or_else(|| "—".into(), |v| format!("{v:.6}"));
            writeln!(out, "| {label} | {text} |")?;
        }
        if let Some((usd, pct)) = self
            .quote_mismatch_notional_usd
            .zip(self.quote_mismatch_pct_of_capital)
        {
            writeln!(out, "| Cross-quote notional USD | {usd:.6} |")?;
            writeln!(out, "| Cross-quote % of total capital | {pct:.6} |")?;
        }
        if self.config.weight_mode == WeightMode::InvVol {
            out.push_str("\nWeight mode **inv-vol**. Sample hourly MTM volatility uses a 0.01 bps floor for sizing.\n\n| Asset | Long | Short | Hourly volatility bps |\n|---|---|---|---:|\n");
            for a in &self.allocations {
                if let Some(vol) = a.hourly_vol_bps {
                    writeln!(
                        out,
                        "| {} | {} | {} | {:.6} |",
                        a.canonical_asset, a.long_venue, a.short_venue, vol
                    )?;
                }
            }
        }
        out.push_str("\n## Selected Allocations\n\n| Asset | Long | Short | Notional USD | Net USD | APR % | Drawdown bps |\n|---|---|---|---:|---:|---:|---:|\n");
        for r in &self.allocations {
            writeln!(
                out,
                "| {} | {} | {} | {:.2} | {:.6} | {:.6} | {:.6} |",
                r.canonical_asset,
                r.long_venue,
                r.short_venue,
                r.notional_usd,
                r.combined_net_usd,
                r.combined_net_apr_pct,
                r.combined_max_dd_bps
            )?;
        }
        out.push_str("\n## Exposure\n\n| Scope | Name | USD | Capital % |\n|---|---|---:|---:|\n");
        for (scope, rows) in [
            ("Asset", &self.asset_exposure),
            ("Venue combined", &self.venue_exposure),
            ("Venue long", &self.long_venue_exposure),
            ("Venue short", &self.short_venue_exposure),
        ] {
            for (name, r) in rows {
                writeln!(
                    out,
                    "| {scope} | {name} | {:.2} | {:.4} |",
                    r.usd, r.pct_of_capital
                )?;
            }
        }
        out.push_str("\n## Daily MTM\n\n| UTC date | Net change USD | Cumulative funding USD | Cumulative basis USD | Cumulative net USD |\n|---|---:|---:|---:|---:|\n");
        for r in &self.daily_curve {
            writeln!(
                out,
                "| {} | {:.6} | {:.6} | {:.6} | {:.6} |",
                r.utc_date,
                r.daily_net_change_usd,
                r.cumulative_funding_usd,
                r.cumulative_basis_usd,
                r.cumulative_net_usd
            )?;
        }
        out.push_str(
            "\n## Excluded Candidates\n\n| Asset | Long | Short | Reasons |\n|---|---|---|---|\n",
        );
        for r in &self.excluded {
            writeln!(
                out,
                "| {} | {} | {} | {} |",
                r.key.canonical_asset,
                r.key.long_venue,
                r.key.short_venue,
                r.reasons.join(", ")
            )?;
        }
        Ok(out)
    }
}

mod accounting;
mod allocator;
pub(crate) use accounting::{evaluate_fixed_basis_portfolio, PairTurnoverFees, PortfolioFeeTiming};
pub(super) use accounting::{summarize_timed_basis, ScheduledBasisFees};
pub use allocator::allocate_basis_portfolio;
#[cfg(test)]
mod tests;
