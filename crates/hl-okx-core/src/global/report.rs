//! Global scan rendering and report publication.
use super::scoring::{GlobalScanStage1, L2Verification};
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug, Serialize)]
pub struct VenueHealth {
    pub venue: String,
    pub ok: bool,
    pub quote_count: usize,
    pub canonical_assets: BTreeSet<String>,
    pub error: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct GlobalScanReport {
    pub orders_submitted: bool,
    pub ts_ms: i64,
    pub notional_usd: f64,
    pub report_dir: Option<PathBuf>,
    pub venue_health: Vec<VenueHealth>,
    #[serde(flatten)]
    pub stage1: GlobalScanStage1,
    pub l2_verified_opportunities: Vec<L2Verification>,
}
impl GlobalScanReport {
    /// Render the venue health and three rankings as Markdown tables.
    pub fn markdown(&self) -> String {
        let cell = |s: &str| s.replace(['\r', '\n'], " ").replace('|', "&#124;");
        let num = |v: Option<f64>| v.map_or_else(|| "—".into(), |x| format!("{x:.4}"));
        let warnings = |tags: &[String]| {
            if tags.is_empty() {
                "—".into()
            } else {
                cell(&tags.join(", "))
            }
        };
        let mut md=format!("# Global market scan\n\nDepth check per leg: {} USD. Funding bps/h are rate-normalized. APR is indicative and uncompounded. Cross-currency raw spreads are indicative. USD depth uses stablecoin reference FX midpoints.\n\n## Venue Health\n\n| Venue | OK | Quotes | Error |\n|---|---|---:|---|\n",self.notional_usd);
        for h in &self.venue_health {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} |",
                cell(&h.venue),
                h.ok,
                h.quote_count,
                cell(h.error.as_deref().unwrap_or("—"))
            );
        }
        md.push_str("\n## L2-Verified Opportunities\n\n| Asset | Long | Short | Long VWAP USD | Short VWAP USD | Net bps | Breakeven h | Warnings | Verified | Issue |\n|---|---|---|---:|---:|---:|---:|---|---|---|\n");
        for r in &self.l2_verified_opportunities {
            let o = &r.opportunity;
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                cell(&o.canonical_asset),
                cell(&o.long_venue),
                cell(&o.short_venue),
                num(r.l2_long_vwap),
                num(r.l2_short_vwap),
                num(r.l2_net_spread_bps),
                num(r.l2_fee_breakeven_hours),
                warnings(&o.comparability_warnings),
                r.l2_verified,
                cell(r.l2_issue.as_deref().unwrap_or("—"))
            );
        }
        for (title, rows) in [
            (
                "Top Cash & Carry (Spot-Perp)",
                &self.stage1.cash_and_carry_opportunities,
            ),
            (
                "Top Funding Differentials",
                &self.stage1.funding_opportunities,
            ),
            ("Top Raw Spreads", &self.stage1.spread_opportunities),
        ] {
            let _=writeln!(md,"\n## {title}\n\n| Asset | Long | Short | Raw bps | Net bps | Funding bps/h | Indicative APR % | Hours warning | Quote mismatch | Breakeven h | Warnings |\n|---|---|---|---:|---:|---:|---:|---|---|---:|---|");
            for o in rows.iter().take(20) {
                let _ = writeln!(
                    md,
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                    cell(&o.canonical_asset),
                    cell(&o.long_venue),
                    cell(&o.short_venue),
                    num(Some(o.raw_spread_bps)),
                    num(o.net_spread_bps),
                    num(o.funding_edge_per_hour_bps),
                    num(o.indicative_funding_apr_pct),
                    o.market_hours_warning,
                    o.quote_currency_mismatch,
                    num(o.fee_breakeven_hours),
                    warnings(&o.comparability_warnings)
                );
            }
        }
        if self
            .stage1
            .spread_opportunities
            .iter()
            .any(super::scoring::Opportunity::requires_pre_ipo_review)
        {
            md.push_str("\nPre-IPO candidates require independent verification of the reference asset and settlement terms.\n");
        }
        md
    }
}

/// Render without I/O so callers can display the same report without publishing it.
pub fn render_markdown(report: &GlobalScanReport) -> String {
    report.markdown()
}

/// Publish both report files together by renaming a staged directory on the same filesystem.
pub fn write_global_scan_report(report: &mut GlobalScanReport, destination: &Path) -> Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(destination)?;
    let clock = chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ");
    let name = format!(
        "run_{clock}_{}_{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let published = destination.join(&name);
    let staging = destination.join(format!(".{name}"));
    fs::create_dir(&staging)?;
    let result = (|| {
        report.report_dir = Some(published.clone());
        fs::write(
            staging.join("global_scan.json"),
            serde_json::to_vec_pretty(report)?,
        )?;
        fs::write(staging.join("global_scan.md"), render_markdown(report))?;
        fs::rename(&staging, &published).context("publish global scan report")?;
        Ok(())
    })();
    if result.is_err() {
        report.report_dir = None;
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_both_files_in_one_final_directory() -> Result<()> {
        let root = crate::download::report_directory(&std::env::temp_dir())?;
        let mut report = GlobalScanReport {
            orders_submitted: false,
            ts_ms: 0,
            notional_usd: 1000.0,
            report_dir: None,
            venue_health: vec![],
            stage1: GlobalScanStage1::default(),
            l2_verified_opportunities: vec![],
        };
        write_global_scan_report(&mut report, &root)?;
        let dir = report
            .report_dir
            .as_ref()
            .context("missing published directory")?;
        assert_eq!(fs::read_dir(&root)?.count(), 1);
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("global_scan.json"))?)?;
        assert_eq!(json, serde_json::to_value(&report)?);
        assert_eq!(
            fs::read_to_string(dir.join("global_scan.md"))?,
            render_markdown(&report)
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
