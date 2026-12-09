//! Offline greedy funding-carry allocation and settlement-time risk accounting.

use super::{
    carry::{evaluate_carry, points, CarryArchive, CarryEvalConfig},
    carry_matrix::load_archive_bundle,
};
use crate::{
    download::report_directory, paper::runtime::csv_row, timeutil::DAY_MS,
    venues::paths::resolve_output_dir, Config,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize)]
pub struct PortfolioConfig {
    pub capital_usd: f64,
    pub extra_slip_bps: f64,
    pub max_per_asset_pct: f64,
    pub max_per_venue_pct: f64,
    pub max_long_venue_pct: Option<f64>,
    pub max_short_venue_pct: Option<f64>,
    pub max_pairs: usize,
    pub min_net_apr_pct: f64,
    pub max_carry_dd_bps: f64,
    pub export_csv: bool,
}

impl Default for PortfolioConfig {
    fn default() -> Self {
        Self {
            capital_usd: 100_000.,
            extra_slip_bps: 4.,
            max_per_asset_pct: 25.,
            max_per_venue_pct: 40.,
            max_long_venue_pct: None,
            max_short_venue_pct: None,
            max_pairs: 8,
            min_net_apr_pct: 3.,
            max_carry_dd_bps: 25.,
            export_csv: false,
        }
    }
}

impl PortfolioConfig {
    fn validate(&self) -> Result<()> {
        self.eval(self.capital_usd)
            .validate()
            .context("invalid capital-usd or extra-slip-bps")?;
        for (name, value) in [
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
            ensure!(value > 0. && value <= 100., "{name} must be in (0, 100]");
        }
        ensure!(self.max_pairs >= 1, "max-pairs must be at least 1");
        ensure!(
            self.min_net_apr_pct.is_finite(),
            "min-net-apr-pct must be finite"
        );
        ensure!(
            self.max_carry_dd_bps.is_finite() && self.max_carry_dd_bps >= 0.,
            "max-carry-dd-bps must be finite and nonnegative"
        );
        Ok(())
    }

    fn eval(&self, notional_usd: f64) -> CarryEvalConfig {
        CarryEvalConfig {
            notional_usd,
            extra_slip_bps: self.extra_slip_bps,
        }
    }
}

#[derive(Serialize)]
pub struct ExposureRow {
    pub usd: f64,
    pub pct_of_capital: f64,
}

#[derive(Serialize)]
pub struct PortfolioAllocation {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub notional_usd: f64,
    pub net_apr_pct: f64,
    pub max_carry_drawdown_bps: f64,
    pub round_trip_cost_bps: f64,
    pub round_trip_cost_usd: f64,
    pub gross_funding_usd: f64,
    pub net_carry_usd: f64,
    pub first_breakeven_hours: Option<f64>,
}

#[derive(Serialize)]
pub struct ExcludedCandidate {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub reasons: Vec<&'static str>,
    pub net_apr_pct: f64,
    pub max_carry_drawdown_bps: f64,
}

#[derive(Serialize)]
pub struct PortfolioDailyRow {
    pub utc_date: String,
    pub daily_gross_usd: f64,
    pub cumulative_net_usd: f64,
    pub cumulative_net_pct: f64,
}

#[derive(Serialize)]
pub struct PortfolioReport {
    pub report_dir: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub config: PortfolioConfig,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub actual_span_days: f64,
    pub capital_usd: f64,
    pub allocated_capital_usd: f64,
    pub idle_capital_usd: f64,
    pub utilization_pct: f64,
    pub total_round_trip_cost_usd: f64,
    pub total_gross_funding_usd: f64,
    pub total_net_carry_usd: f64,
    pub portfolio_net_return_pct: f64,
    pub deployed_net_return_pct: Option<f64>,
    pub portfolio_net_apr_pct: f64,
    pub deployed_net_apr_pct: Option<f64>,
    pub portfolio_max_carry_dd_bps: f64,
    pub daily_carry_sharpe_ann: Option<f64>,
    pub asset_exposure: BTreeMap<String, ExposureRow>,
    pub venue_exposure: BTreeMap<String, ExposureRow>,
    pub long_venue_exposure: BTreeMap<String, ExposureRow>,
    pub short_venue_exposure: BTreeMap<String, ExposureRow>,
    pub allocations: Vec<PortfolioAllocation>,
    pub daily_curve: Vec<PortfolioDailyRow>,
    pub excluded: Vec<ExcludedCandidate>,
    pub return_scope: &'static str,
}

fn key(a: &CarryArchive) -> (String, &str, &str) {
    (
        a.canonical_asset.to_ascii_uppercase(),
        &a.long_venue,
        &a.short_venue,
    )
}

/// Allocate pair notional against capital, one asset budget and both venue budgets.
pub fn allocate_portfolio(
    archives: &[CarryArchive],
    cfg: &PortfolioConfig,
) -> Result<PortfolioReport> {
    cfg.validate()?;
    let window = archives.first().map(|a| (a.start_ms, a.end_ms));
    let mut keys = BTreeSet::new();
    let mut eligible = Vec::new();
    let mut excluded = Vec::new();
    for a in archives {
        ensure!(
            Some((a.start_ms, a.end_ms)) == window,
            "portfolio archives must share the same UTC window"
        );
        ensure!(
            keys.insert(key(a)),
            "duplicate portfolio pair {} {} → {}",
            a.canonical_asset,
            a.long_venue,
            a.short_venue
        );
        let r = evaluate_carry(a, &cfg.eval(10_000.)).with_context(|| {
            format!(
                "evaluate {} {} → {}",
                a.canonical_asset, a.long_venue, a.short_venue
            )
        })?;
        let candidate = ExcludedCandidate {
            canonical_asset: key(a).0,
            long_venue: a.long_venue.clone(),
            short_venue: a.short_venue.clone(),
            reasons: Vec::new(),
            net_apr_pct: r.net_apr_pct,
            max_carry_drawdown_bps: r.max_carry_drawdown_bps,
        };
        let mut candidate = candidate;
        if r.net_apr_pct < cfg.min_net_apr_pct {
            candidate.reasons.push("net_apr_below_min");
        }
        if r.max_carry_drawdown_bps > cfg.max_carry_dd_bps {
            candidate.reasons.push("carry_dd_above_max");
        }
        if candidate.reasons.is_empty() {
            eligible.push((a, candidate));
        } else {
            excluded.push(candidate);
        }
    }
    eligible.sort_by(|(a, x), (b, y)| {
        y.net_apr_pct
            .total_cmp(&x.net_apr_pct)
            .then_with(|| {
                x.max_carry_drawdown_bps
                    .total_cmp(&y.max_carry_drawdown_bps)
            })
            .then_with(|| key(a).cmp(&key(b)))
    });
    let capital = cfg.capital_usd;
    let asset_cap = capital * (cfg.max_per_asset_pct / 100.);
    let venue_cap = capital * (cfg.max_per_venue_pct / 100.);
    let split = cfg.max_long_venue_pct.is_some() || cfg.max_short_venue_pct.is_some();
    let long_cap = capital * (cfg.max_long_venue_pct.unwrap_or(cfg.max_per_venue_pct) / 100.);
    let short_cap = capital * (cfg.max_short_venue_pct.unwrap_or(cfg.max_per_venue_pct) / 100.);
    let mut long_venues = BTreeMap::<String, f64>::new();
    let mut short_venues = BTreeMap::<String, f64>::new();
    let mut assets = BTreeMap::<String, f64>::new();
    let mut venues = BTreeMap::<String, f64>::new();
    let mut allocations = Vec::new();
    let mut events = BTreeMap::<i64, f64>::new();
    let mut allocated = 0.;
    for (a, mut candidate) in eligible {
        let remaining = capital - allocated;
        let asset = asset_cap
            - assets
                .get(&candidate.canonical_asset)
                .copied()
                .unwrap_or_default();
        let remaining_at = |used: &BTreeMap<String, f64>, venue: &str, cap| {
            cap - used.get(venue).copied().unwrap_or_default()
        };
        // The carry evaluator has already rejected identical venues within a pair.
        let (long, short) = if split {
            (
                remaining_at(&long_venues, &a.long_venue, long_cap),
                remaining_at(&short_venues, &a.short_venue, short_cap),
            )
        } else {
            (
                remaining_at(&venues, &a.long_venue, venue_cap),
                remaining_at(&venues, &a.short_venue, venue_cap),
            )
        };
        let venue = long.min(short);
        for (reached, reason) in [
            (allocations.len() >= cfg.max_pairs, "max_pairs_reached"),
            (remaining <= 1e-6, "capital_exhausted"),
            (asset <= 1e-6, "asset_cap_reached"),
            (!split && venue <= 1e-6, "venue_cap_reached"),
            (split && long <= 1e-6, "long_venue_cap_reached"),
            (split && short <= 1e-6, "short_venue_cap_reached"),
        ] {
            if reached {
                candidate.reasons.push(reason);
            }
        }
        if !candidate.reasons.is_empty() {
            excluded.push(candidate);
            continue;
        }
        let notional = remaining.min(asset).min(venue);
        let r = evaluate_carry(a, &cfg.eval(notional))?;
        allocated += notional;
        *assets.entry(candidate.canonical_asset.clone()).or_default() += notional;
        *long_venues.entry(a.long_venue.clone()).or_default() += notional;
        *short_venues.entry(a.short_venue.clone()).or_default() += notional;
        for v in [&a.long_venue, &a.short_venue] {
            *venues.entry(v.clone()).or_default() += notional;
        }
        for (stream, sign) in [(&a.long_funding, -1.), (&a.short_funding, 1.)] {
            for (ts, rate) in points(stream, a.start_ms, a.end_ms)? {
                *events.entry(ts).or_default() += rate * notional * sign;
            }
        }
        allocations.push(PortfolioAllocation {
            canonical_asset: candidate.canonical_asset,
            long_venue: r.long_venue,
            short_venue: r.short_venue,
            long_symbol: r.long_symbol,
            short_symbol: r.short_symbol,
            notional_usd: notional,
            net_apr_pct: r.net_apr_pct,
            max_carry_drawdown_bps: r.max_carry_drawdown_bps,
            round_trip_cost_bps: r.round_trip_cost_bps,
            round_trip_cost_usd: r.round_trip_cost_usd,
            gross_funding_usd: r.gross_funding_usd,
            net_carry_usd: r.net_carry_usd,
            first_breakeven_hours: r.first_breakeven_hours,
        });
    }
    excluded.sort_by(|a, b| {
        (&a.canonical_asset, &a.long_venue, &a.short_venue).cmp(&(
            &b.canonical_asset,
            &b.long_venue,
            &b.short_venue,
        ))
    });
    let cost: f64 = allocations.iter().map(|a| a.round_trip_cost_usd).sum();
    let gross: f64 = allocations.iter().map(|a| a.gross_funding_usd).sum();
    let net: f64 = allocations.iter().map(|a| a.net_carry_usd).sum();
    let pct = |usd: f64| usd / capital * 100.;
    let exposure = |used: BTreeMap<String, f64>| {
        used.into_iter()
            .map(|(k, usd)| {
                (
                    k,
                    ExposureRow {
                        usd,
                        pct_of_capital: pct(usd),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let mut curve = Vec::new();
    let mut cumulative = -cost;
    let mut peak = cumulative;
    let mut dd: f64 = 0.;
    if let Some((start, end)) = window {
        for day in start.div_euclid(DAY_MS)..=(end - 1).div_euclid(DAY_MS) {
            let mut daily = 0.;
            for (_, payment) in events.range(day * DAY_MS..(day + 1) * DAY_MS) {
                daily += payment;
                cumulative += payment;
                peak = peak.max(cumulative);
                dd = dd.max((peak - cumulative) / capital * 10_000.);
            }
            let utc_date = DateTime::<Utc>::from_timestamp_millis(day * DAY_MS)
                .context("invalid UTC day")?
                .format("%Y-%m-%d")
                .to_string();
            ensure!(
                daily.is_finite() && cumulative.is_finite() && pct(cumulative).is_finite(),
                "portfolio curve overflow"
            );
            curve.push(PortfolioDailyRow {
                utc_date,
                daily_gross_usd: daily,
                cumulative_net_usd: cumulative,
                cumulative_net_pct: pct(cumulative),
            });
        }
    }
    let span = window.map_or(0., |(a, b)| (b - a) as f64 / DAY_MS as f64);
    let annualize = |ret| if span > 0. { ret * (365. / span) } else { 0. };
    let deployed = (allocated > 0.).then(|| net / allocated * 100.);
    let portfolio_apr = annualize(pct(net));
    let deployed_apr = deployed.map(annualize);
    ensure!(
        [cost, gross, net, dd, portfolio_apr]
            .into_iter()
            .all(f64::is_finite)
            && deployed_apr.is_none_or(f64::is_finite),
        "portfolio accounting overflow"
    );
    Ok(PortfolioReport {
        report_dir:None,csv_path:None,orders_submitted:false, config:cfg.clone(),
        start_ms:window.map(|w| w.0),end_ms:window.map(|w| w.1),actual_span_days:span,capital_usd:capital,
        allocated_capital_usd:allocated,idle_capital_usd:capital-allocated,utilization_pct:pct(allocated),
        total_round_trip_cost_usd:cost,total_gross_funding_usd:gross,total_net_carry_usd:net,
        portfolio_net_return_pct:pct(net),deployed_net_return_pct:deployed,portfolio_net_apr_pct:portfolio_apr,
        deployed_net_apr_pct:deployed_apr,portfolio_max_carry_dd_bps:dd,daily_carry_sharpe_ann:carry_sharpe(&curve,capital),
        asset_exposure:exposure(assets),venue_exposure:exposure(venues),long_venue_exposure:exposure(long_venues),short_venue_exposure:exposure(short_venues),allocations,daily_curve:curve,excluded,
        return_scope:"Settled funding carry only. Returns and consistency ratio exclude price-basis mark-to-market.",
    })
}

fn carry_sharpe(curve: &[PortfolioDailyRow], capital: f64) -> Option<f64> {
    if curve.len() < 2 {
        return None;
    }
    let returns = || curve.iter().map(|d| d.daily_gross_usd / capital);
    let n = curve.len() as f64;
    let mean = returns().sum::<f64>() / n;
    let sd = (returns().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.)).sqrt();
    let ratio = mean / sd * 365_f64.sqrt();
    (sd > 0. && ratio.is_finite()).then_some(ratio)
}

pub fn run_portfolio(
    cfg: &Config,
    options: &PortfolioConfig,
    archive_file: &Path,
    reports_dir: Option<&Path>,
) -> Result<PortfolioReport> {
    options.validate()?;
    ensure!(
        !options.export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|d| resolve_output_dir(&cfg.repo_root, d, false))
        .transpose()?;
    let bundle = load_archive_bundle(archive_file)?;
    for archive in &bundle.archives {
        archive.validate_blacklist(cfg)?;
    }
    for row in &bundle.skipped {
        ensure!(
            !crate::universe::is_banned_from_cfg(&row.canonical_asset, cfg),
            "blacklisted carry symbol {}",
            row.canonical_asset
        );
    }
    let mut report = allocate_portfolio(&bundle.archives, options)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        if options.export_csv {
            let path = dir.join("global_portfolio_daily.csv");
            fs::write(&path, report.csv())?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_portfolio.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_portfolio.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl PortfolioReport {
    fn csv(&self) -> String {
        let mut out =
            String::from("utc_date,daily_gross_usd,cumulative_net_usd,cumulative_net_pct\r\n");
        for r in &self.daily_curve {
            out.push_str(&csv_row([
                r.utc_date.clone(),
                r.daily_gross_usd.to_string(),
                r.cumulative_net_usd.to_string(),
                r.cumulative_net_pct.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    fn markdown(&self) -> Result<String> {
        let mut out=format!("# Global carry portfolio\n\n## Portfolio Summary\n\n{}\n\n| Metric | Value |\n|---|---:|\n",self.return_scope);
        for (metric, value) in [
            ("Capital USD", self.capital_usd),
            ("Allocated USD", self.allocated_capital_usd),
            ("Idle USD", self.idle_capital_usd),
            ("Utilization %", self.utilization_pct),
            ("Gross funding USD", self.total_gross_funding_usd),
            ("Round-trip costs USD", self.total_round_trip_cost_usd),
            ("Net carry USD", self.total_net_carry_usd),
            ("Full capital net APR %", self.portfolio_net_apr_pct),
            (
                "Portfolio max drawdown bps",
                self.portfolio_max_carry_dd_bps,
            ),
        ] {
            writeln!(out, "| {metric} | {value:.6} |")?;
        }
        for (metric, value) in [
            ("Deployed net APR %", self.deployed_net_apr_pct),
            (
                "Annualized carry-only consistency ratio",
                self.daily_carry_sharpe_ann,
            ),
        ] {
            writeln!(
                out,
                "| {metric} | {} |",
                value.map_or_else(|| "—".into(), |v| format!("{v:.6}"))
            )?;
        }
        out.push_str("\n## Selected Allocations\n\n| Asset | Long | Short | Notional USD | Net carry USD |\n|---|---|---|---:|---:|\n");
        for a in &self.allocations {
            writeln!(
                out,
                "| {} | {} | {} | {:.4} | {:.4} |",
                a.canonical_asset, a.long_venue, a.short_venue, a.notional_usd, a.net_carry_usd
            )?;
        }
        out.push_str("\n## Asset & Venue Exposure\n\n| Scope | Name | USD | Capital % |\n|---|---|---:|---:|\n");
        for (scope, rows) in [
            ("Asset", &self.asset_exposure),
            ("Venue combined", &self.venue_exposure),
            ("Venue long", &self.long_venue_exposure),
            ("Venue short", &self.short_venue_exposure),
        ] {
            for (name, r) in rows {
                writeln!(
                    out,
                    "| {scope} | {name} | {:.4} | {:.4} |",
                    r.usd, r.pct_of_capital
                )?;
            }
        }
        out.push_str("\n## Daily Carry Curve\n\n| UTC date | Gross USD | Cumulative net USD | Cumulative net % |\n|---|---:|---:|---:|\n");
        for r in &self.daily_curve {
            writeln!(
                out,
                "| {} | {:.6} | {:.6} | {:.6} |",
                r.utc_date, r.daily_gross_usd, r.cumulative_net_usd, r.cumulative_net_pct
            )?;
        }
        out.push_str(
            "\n## Excluded Candidates\n\n| Asset | Long | Short | Reasons |\n|---|---|---|---|\n",
        );
        for r in &self.excluded {
            writeln!(
                out,
                "| {} | {} | {} | {} |",
                r.canonical_asset,
                r.long_venue,
                r.short_venue,
                r.reasons.join(", ")
            )?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::carry::FundingPoint;

    fn pair(asset: &str, long: &str, short: &str, rate: f64) -> CarryArchive {
        CarryArchive {
            canonical_asset: asset.into(),
            long_venue: long.into(),
            short_venue: short.into(),
            long_symbol: asset.into(),
            short_symbol: asset.into(),
            start_ms: 0,
            end_ms: 2 * DAY_MS,
            days: 2,
            long_taker_bps: 0.,
            short_taker_bps: 0.,
            long_funding: vec![],
            short_funding: vec![
                FundingPoint { ts_ms: 1, rate },
                FundingPoint {
                    ts_ms: 2,
                    rate: -0.001,
                },
            ],
        }
    }

    #[test]
    fn caps_and_chronological_accounting_conserve_capital() -> Result<()> {
        let config = PortfolioConfig {
            capital_usd: 10_000.,
            max_pairs: 3,
            ..PortfolioConfig::default()
        };
        let archives = [
            pair("BTC", "ondo_spot", "aster", 0.012),
            pair("btc", "hl_perp", "bitget_perp", 0.011),
            pair("ETH", "ondo_spot", "hl_perp", 0.010),
            pair("SOL", "aster", "hl_perp", 0.009),
            pair("ADA", "gate_perp", "ondo_perp", 0.008),
        ];
        let r = allocate_portfolio(&archives, &config)?;
        assert_eq!(r.allocations.len(), 3);
        assert_eq!(r.allocated_capital_usd, 5500.);
        assert_eq!(
            r.allocated_capital_usd + r.idle_capital_usd,
            config.capital_usd
        );
        assert!(r
            .asset_exposure
            .values()
            .all(|e| e.pct_of_capital <= 25. + 1e-9));
        assert!(r
            .venue_exposure
            .values()
            .all(|e| e.pct_of_capital <= 40. + 1e-9));
        assert_eq!(r.venue_exposure["ondo_spot"].usd, 4000.);
        assert!(r
            .excluded
            .iter()
            .any(|e| e.reasons.contains(&"asset_cap_reached")));
        assert!(r
            .excluded
            .iter()
            .any(|e| e.reasons.contains(&"max_pairs_reached")));
        assert_eq!(
            r.total_net_carry_usd,
            r.allocations.iter().map(|a| a.net_carry_usd).sum::<f64>()
        );
        assert!((r.daily_curve[1].cumulative_net_usd - r.total_net_carry_usd).abs() < 1e-9);
        assert!((r.portfolio_max_carry_dd_bps - 5.5).abs() < 1e-9);
        assert!(r.portfolio_net_return_pct < r.deployed_net_return_pct.context("deployed return")?);
        assert!(r.daily_carry_sharpe_ann.is_some());
        assert_eq!(r.csv().lines().count(), 3);
        assert!(r.csv_path.is_none());
        Ok(())
    }

    #[test]
    fn split_caps_release_spot_custody_budget_and_limit_each_short() -> Result<()> {
        let archives = [
            pair("BTC", "ondo_spot", "aster", 0.015),
            pair("ETH", "ondo_spot", "aster", 0.014),
            pair("SOL", "ondo_spot", "aster", 0.013),
            pair("NVDA", "ondo_spot", "lighter", 0.012),
            pair("MU", "ondo_spot", "lighter", 0.011),
            pair("GOOGL", "ondo_spot", "ondo_perp", 0.010),
            pair("AAPL", "ondo_spot", "bitget_perp", 0.009),
            pair("SPY", "ondo_spot", "gate_perp", 0.008),
        ];
        let cfg = PortfolioConfig {
            max_long_venue_pct: Some(100.),
            max_short_venue_pct: Some(35.),
            ..PortfolioConfig::default()
        };
        let r = allocate_portfolio(&archives, &cfg)?;
        assert_eq!(r.long_venue_exposure["ondo_spot"].pct_of_capital, 100.);
        assert_eq!(r.short_venue_exposure["aster"].pct_of_capital, 35.);
        assert_eq!(r.short_venue_exposure["lighter"].pct_of_capital, 35.);
        assert!(r
            .excluded
            .iter()
            .any(|e| e.reasons.contains(&"short_venue_cap_reached")));
        assert!(r
            .excluded
            .iter()
            .any(|e| e.reasons.contains(&"long_venue_cap_reached")));
        for invalid in [0., -1., 101., f64::NAN, f64::INFINITY] {
            for options in [
                PortfolioConfig {
                    max_long_venue_pct: Some(invalid),
                    ..cfg.clone()
                },
                PortfolioConfig {
                    max_short_venue_pct: Some(invalid),
                    ..cfg.clone()
                },
            ] {
                assert!(allocate_portfolio(&archives, &options).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn quality_empty_and_invalid_inputs_are_handled() -> Result<()> {
        let config = PortfolioConfig::default();
        let r = allocate_portfolio(&[pair("BTC", "ondo_spot", "aster", 0.)], &config)?;
        assert!(r.allocations.is_empty());
        assert_eq!(r.allocated_capital_usd, 0.);
        assert_eq!(r.total_net_carry_usd, 0.);
        assert_eq!(r.excluded[0].reasons, ["net_apr_below_min"]);
        assert!(r.daily_carry_sharpe_ann.is_none());
        assert!(
            allocate_portfolio(&[pair("SKHYNIX", "ondo_spot", "aster", 0.01)], &config).is_err()
        );
        let invalid = PortfolioConfig {
            max_per_venue_pct: 101.,
            ..config
        };
        assert!(allocate_portfolio(&[], &invalid).is_err());
        Ok(())
    }
}
