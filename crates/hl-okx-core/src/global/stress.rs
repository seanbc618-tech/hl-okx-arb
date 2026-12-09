//! Offline scenario and synchronized tail analysis of an exported portfolio.

use crate::{download::report_directory, timeutil::HOUR_MS, venues::paths::resolve_output_dir};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt::Write, fs, path::Path};

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct StressConfig {
    pub assumed_leverage: f64,
    pub max_tolerable_loss_pct: f64,
}

impl Default for StressConfig {
    fn default() -> Self {
        Self {
            assumed_leverage: 2.,
            max_tolerable_loss_pct: 5.,
        }
    }
}

impl StressConfig {
    pub(super) fn validate(self) -> Result<()> {
        ensure!(
            (0. ..=20.).contains(&self.assumed_leverage) && self.assumed_leverage > 0.,
            "leverage must be in (0, 20]"
        );
        ensure!(
            (0. ..=100.).contains(&self.max_tolerable_loss_pct),
            "max-loss-pct must be in [0, 100]"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
pub struct StressPortfolio {
    pub capital_usd: f64,
    pub allocated_capital_usd: f64,
    pub actual_span_days: f64,
    pub total_funding_gross_usd: f64,
    pub total_basis_pnl_usd: f64,
    pub total_round_trip_cost_usd: f64,
    pub total_combined_net_usd: f64,
    pub allocations: Vec<StressAllocation>,
    pub venue_exposure: BTreeMap<String, Exposure>,
    pub asset_exposure: BTreeMap<String, Exposure>,
    #[serde(default)]
    pub hourly_curve: Vec<HourlyMark>,
}

#[derive(Deserialize)]
pub struct StressAllocation {
    #[serde(default)]
    pub long_symbol: String,
    #[serde(default)]
    pub short_symbol: String,
    pub long_venue: String,
    pub short_venue: String,
    pub notional_usd: f64,
}

#[derive(Clone, Deserialize)]
pub struct Exposure {
    pub usd: f64,
}

#[derive(Clone, Deserialize)]
pub struct HourlyMark {
    pub ts_ms: i64,
    pub cumulative_net_usd: f64,
}

#[derive(Deserialize, Serialize)]
pub struct Concentration {
    pub name: String,
    pub exposure_usd: f64,
    pub pct_of_capital: f64,
}

#[derive(Deserialize, Serialize)]
pub struct StressScenario {
    pub id: String,
    pub pnl_usd: f64,
    pub pnl_pct_of_capital: f64,
    pub delta_vs_baseline_usd: Option<f64>,
    pub stressed_apr_pct: Option<f64>,
    pub remains_profitable: Option<bool>,
    pub remaining_collateral_usd: Option<f64>,
    pub remaining_collateral_pct_of_allocated: Option<f64>,
    pub within_loss_limit: Option<bool>,
}

#[derive(Deserialize, Serialize)]
pub struct HistoricalTail {
    pub start_ms: i64,
    pub end_ms: i64,
    pub pnl_usd: f64,
    pub pnl_bps_of_capital: f64,
}

#[derive(Deserialize, Serialize)]
pub struct HistoricalTailMetrics {
    pub worst_1h: Option<HistoricalTail>,
    pub worst_24h: Option<HistoricalTail>,
    pub worst_168h: Option<HistoricalTail>,
}

#[derive(Deserialize, Serialize)]
pub struct GlobalStressReport {
    #[serde(default)]
    pub quote_mismatch_notional_usd: f64,
    #[serde(default)]
    pub quote_mismatch_pct_of_allocated: f64,
    pub orders_submitted: bool,
    pub config: StressConfig,
    pub capital_usd: f64,
    pub allocated_capital_usd: f64,
    pub utilization_pct: f64,
    pub baseline_net_usd: f64,
    pub baseline_apr_pct: Option<f64>,
    pub modeled_collateral_usd: f64,
    pub largest_venue: Option<Concentration>,
    pub largest_long_venue: Option<Concentration>,
    pub largest_short_venue: Option<Concentration>,
    pub largest_asset: Option<Concentration>,
    pub scenarios: Vec<StressScenario>,
    pub historical_tails: HistoricalTailMetrics,
    pub market_shocks_within_limit: bool,
}

fn largest(exposures: &BTreeMap<String, Exposure>, capital: f64) -> Option<Concentration> {
    exposures
        .iter()
        .filter(|(_, e)| e.usd > 0.)
        .max_by(|(a, x), (b, y)| x.usd.total_cmp(&y.usd).then_with(|| b.cmp(a)))
        .map(|(name, e)| Concentration {
            name: name.clone(),
            exposure_usd: e.usd,
            pct_of_capital: e.usd / capital * 100.,
        })
}

fn worst_window(
    curve: &BTreeMap<i64, f64>,
    hours: i64,
    capital: f64,
) -> Result<Option<HistoricalTail>> {
    let mut worst: Option<HistoricalTail> = None;
    for (&start, &value) in curve {
        let Some(end) = start.checked_add(hours * HOUR_MS) else {
            continue;
        };
        let Some(&next) = curve.get(&end) else {
            continue;
        };
        let change = next - value;
        ensure!(change.is_finite(), "historical tail overflow");
        let change = change.min(0.);
        let bps = change / capital * 10_000.;
        ensure!(
            change.is_finite() && bps.is_finite(),
            "historical tail overflow"
        );
        if worst.as_ref().is_none_or(|tail| change < tail.pnl_usd) {
            worst = Some(HistoricalTail {
                start_ms: start,
                end_ms: end,
                pnl_usd: change,
                pnl_bps_of_capital: bps,
            });
        }
    }
    Ok(worst)
}

/// Evaluate shocks using observed portfolio marks and fixed capital.
pub fn evaluate_stress(p: &StressPortfolio, cfg: StressConfig) -> Result<GlobalStressReport> {
    cfg.validate()?;
    let capital = p.capital_usd;
    let allocated = p.allocated_capital_usd;
    let baseline = p.total_combined_net_usd;
    let funding = p.total_funding_gross_usd;
    let basis = p.total_basis_pnl_usd;
    let cost = p.total_round_trip_cost_usd;
    let span = p.actual_span_days;
    ensure!(
        [capital, allocated, baseline, funding, basis, cost, span]
            .into_iter()
            .all(f64::is_finite)
            && capital > 0.
            && allocated >= 0.
            && allocated - capital <= 1e-6
            && cost >= 0.
            && span >= 0.,
        "invalid portfolio metrics"
    );
    let mut longs = BTreeMap::<String, Exposure>::new();
    let mut shorts = BTreeMap::<String, Exposure>::new();
    let mut quote_mismatch_notional_usd = 0.;
    for a in &p.allocations {
        ensure!(
            a.notional_usd.is_finite()
                && (0. ..=allocated + 1e-6).contains(&a.notional_usd)
                && !a.long_venue.is_empty()
                && !a.short_venue.is_empty()
                && a.long_venue != a.short_venue,
            "invalid portfolio allocation"
        );
        if a.notional_usd > 0. {
            let quote = |venue: &str, symbol: &str| {
                super::model::instrument_settlement_quote(venue, symbol)
                    .with_context(|| format!("unknown settlement quote for {venue}"))
            };
            if quote(&a.long_venue, &a.long_symbol)? != quote(&a.short_venue, &a.short_symbol)? {
                quote_mismatch_notional_usd += a.notional_usd;
            }
        }
        for (map, venue) in [(&mut longs, &a.long_venue), (&mut shorts, &a.short_venue)] {
            map.entry(venue.clone()).or_insert(Exposure { usd: 0. }).usd += a.notional_usd;
        }
    }
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-6_f64.max(a.abs() * 1e-12);
    ensure!(
        near(
            allocated,
            p.allocations.iter().map(|a| a.notional_usd).sum()
        ) && near(baseline, funding + basis - cost),
        "portfolio totals do not reconcile"
    );
    for map in [&p.venue_exposure, &p.asset_exposure, &longs, &shorts] {
        ensure!(
            map.iter().all(|(name, e)| !name.is_empty()
                && e.usd.is_finite()
                && (0. ..=allocated + 1e-6).contains(&e.usd)),
            "invalid portfolio exposure"
        );
    }
    ensure!(
        near(allocated, p.asset_exposure.values().map(|e| e.usd).sum())
            && longs
                .keys()
                .chain(shorts.keys())
                .all(|venue| { p.venue_exposure.contains_key(venue) })
            && p.venue_exposure.iter().all(|(venue, e)| {
                near(
                    e.usd,
                    longs.get(venue).map_or(0., |x| x.usd)
                        + shorts.get(venue).map_or(0., |x| x.usd),
                )
            }),
        "portfolio exposures do not reconcile"
    );
    let largest_venue = largest(&p.venue_exposure, capital);
    let mut curve = BTreeMap::new();
    for mark in &p.hourly_curve {
        ensure!(
            mark.cumulative_net_usd.is_finite()
                && curve.insert(mark.ts_ms, mark.cumulative_net_usd).is_none(),
            "invalid or duplicate hourly mark"
        );
    }
    let historical_tails = HistoricalTailMetrics {
        worst_1h: worst_window(&curve, 1, capital)?,
        worst_24h: worst_window(&curve, 24, capital)?,
        worst_168h: worst_window(&curve, 168, capital)?,
    };
    let pct = |usd: f64| usd / capital * 100.;
    let apr = |usd| (span > 0.).then(|| pct(usd) * (365. / span));
    // One shared collateral budget per pair, with no second allocation for the other leg.
    let collateral = allocated / cfg.assumed_leverage;
    let mut scenarios = Vec::new();
    let mut add =
        |id: &str, pnl: f64, repriced: bool, basis_shock: bool, market: bool| -> Result<()> {
            let delta = repriced.then_some(pnl - baseline);
            let apr = if repriced { apr(pnl) } else { None };
            let remaining = basis_shock.then_some(collateral + pnl);
            let remaining_pct = remaining
                .filter(|_| allocated > 0.)
                .map(|v| v / allocated * 100.);
            let pnl_pct = pct(pnl);
            let limit = market.then(|| pct(delta.unwrap_or(pnl)) >= -cfg.max_tolerable_loss_pct);
            ensure!(
                [
                    Some(pnl),
                    Some(pnl_pct),
                    delta,
                    apr,
                    remaining,
                    remaining_pct
                ]
                .into_iter()
                .flatten()
                .all(f64::is_finite),
                "stress scenario overflow: {id}"
            );
            scenarios.push(StressScenario {
                id: id.into(),
                pnl_usd: pnl,
                pnl_pct_of_capital: pnl_pct,
                delta_vs_baseline_usd: delta,
                stressed_apr_pct: apr,
                remains_profitable: repriced.then_some(pnl > 0.),
                remaining_collateral_usd: remaining,
                remaining_collateral_pct_of_allocated: remaining_pct,
                within_loss_limit: limit,
            });
            Ok(())
        };
    add(
        "funding_haircut_50pct",
        funding * 0.5 + basis - cost,
        true,
        false,
        true,
    )?;
    add(
        "funding_inversion_7d",
        -allocated * 0.10 * (7. / 365.),
        false,
        false,
        true,
    )?;
    for bps in [50, 100, 200] {
        add(
            &format!("basis_blowout_{bps}bps"),
            -allocated * (f64::from(bps) / 10_000.),
            false,
            true,
            true,
        )?;
    }
    for factor in [2, 3] {
        add(
            &format!("execution_cost_{factor}x"),
            funding + basis - cost * f64::from(factor),
            true,
            false,
            true,
        )?;
    }
    let custody = largest_venue.as_ref().map_or(0., |v| v.exposure_usd);
    for (id, fraction) in [
        ("largest_venue_custody_shock_10pct", 0.1),
        ("largest_venue_custody_shock_25pct", 0.25),
        ("largest_venue_insolvency_100pct", 1.),
    ] {
        add(id, -custody * fraction, false, false, false)?;
    }
    for bps in [50, 100, 200] {
        let loss = if quote_mismatch_notional_usd == 0. {
            0.
        } else {
            -quote_mismatch_notional_usd * (f64::from(bps) / 10_000.)
        };
        add(&format!("quote_depeg_{bps}bps"), loss, false, false, true)?;
    }
    let baseline_apr_pct = apr(baseline);
    ensure!(
        collateral.is_finite() && baseline_apr_pct.is_none_or(f64::is_finite),
        "baseline stress metric overflow"
    );
    Ok(GlobalStressReport {
        quote_mismatch_notional_usd,
        quote_mismatch_pct_of_allocated: if allocated > 0. {
            quote_mismatch_notional_usd / allocated * 100.
        } else {
            0.
        },
        orders_submitted: false,
        config: cfg,
        capital_usd: capital,
        allocated_capital_usd: allocated,
        utilization_pct: pct(allocated),
        baseline_net_usd: baseline,
        baseline_apr_pct,
        modeled_collateral_usd: collateral,
        largest_venue,
        largest_long_venue: largest(&longs, capital),
        largest_short_venue: largest(&shorts, capital),
        largest_asset: largest(&p.asset_exposure, capital),
        market_shocks_within_limit: scenarios
            .iter()
            .all(|s| s.within_loss_limit.unwrap_or(true)),
        scenarios,
        historical_tails,
    })
}

pub fn run_stress(
    portfolio: &Path,
    cfg: StressConfig,
    repo_root: &Path,
    reports_dir: Option<&Path>,
) -> Result<GlobalStressReport> {
    cfg.validate()?;
    let output = reports_dir
        .map(|p| resolve_output_dir(repo_root, p, false))
        .transpose()?;
    let bytes = fs::read(portfolio).with_context(|| format!("read {}", portfolio.display()))?;
    let input =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", portfolio.display()))?;
    let report = evaluate_stress(&input, cfg)?;
    if let Some(output) = output {
        let json = report.json()?;
        let md = report.markdown()?;
        let dir = report_directory(&output)?;
        fs::write(dir.join("global_stress.json"), json)?;
        fs::write(dir.join("global_stress.md"), md)?;
    }
    Ok(report)
}

fn metric(value: Option<f64>) -> String {
    value.map_or_else(|| "—".into(), |v| format!("{v:.2}"))
}

impl GlobalStressReport {
    pub fn json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn markdown(&self) -> Result<String> {
        let mut out = format!("# Global portfolio stress\n\nCapital USD {:.2} · allocated USD {:.2} ({:.2}%) · baseline net USD {:.2} · annualized APR {}%.\n\nMarket shocks within {:.2}% loss limit: {}.\n",
            self.capital_usd,self.allocated_capital_usd,self.utilization_pct,self.baseline_net_usd,metric(self.baseline_apr_pct),self.config.max_tolerable_loss_pct,self.market_shocks_within_limit);
        self.write_risk_section(&mut out)?;
        writeln!(
            out,
            "\nCross-quote notional USD {:.2} ({:.2}% of allocated).",
            self.quote_mismatch_notional_usd, self.quote_mismatch_pct_of_allocated
        )?;
        writeln!(out,"\nModeled collateral USD {:.2} at {:.2}× leverage. Haircuts use gross venue exposure. This model omits maintenance margin and cross-margin offsets.",self.modeled_collateral_usd,self.config.assumed_leverage)?;
        for (label, largest) in [
            ("Venue", &self.largest_venue),
            ("Long venue", &self.largest_long_venue),
            ("Short venue", &self.largest_short_venue),
            ("Asset", &self.largest_asset),
        ] {
            if let Some(e) = largest {
                writeln!(
                    out,
                    "- Largest {} {} · USD {:.2} ({:.2}%)",
                    label.to_lowercase(),
                    e.name,
                    e.exposure_usd,
                    e.pct_of_capital
                )?;
            }
        }
        Ok(out)
    }

    pub(super) fn write_risk_section(&self, out: &mut String) -> Result<()> {
        writeln!(out,"\n## Portfolio Stress & Tail Risk\n\n| Scenario | PnL USD | Capital % | Delta vs baseline USD | APR % | Collateral left USD | Within loss limit |\n|---|---:|---:|---:|---:|---:|---|")?;
        for s in &self.scenarios {
            let limit = s
                .within_loss_limit
                .map_or("—", |ok| if ok { "yes" } else { "no" });
            writeln!(
                out,
                "| {} | {:.2} | {:.2} | {} | {} | {} | {} |",
                s.id,
                s.pnl_usd,
                s.pnl_pct_of_capital,
                metric(s.delta_vs_baseline_usd),
                metric(s.stressed_apr_pct),
                metric(s.remaining_collateral_usd),
                limit
            )?;
        }
        writeln!(out,"\n| Exact window | Start UTC ms | End UTC ms | Loss USD | PnL bps |\n|---|---:|---:|---:|---:|")?;
        for (label, tail) in [
            ("1h", &self.historical_tails.worst_1h),
            ("24h", &self.historical_tails.worst_24h),
            ("168h", &self.historical_tails.worst_168h),
        ] {
            if let Some(t) = tail {
                writeln!(
                    out,
                    "| {label} | {} | {} | {:.2} | {:.2} |",
                    t.start_ms,
                    t.end_ms,
                    if t.pnl_usd == 0. { 0. } else { -t.pnl_usd },
                    t.pnl_bps_of_capital
                )?;
            } else {
                writeln!(out, "| {label} | — | — | — | — |")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn portfolio() -> StressPortfolio {
        StressPortfolio {
            capital_usd: 100_000.,
            allocated_capital_usd: 50_000.,
            actual_span_days: 30.,
            total_funding_gross_usd: 1000.,
            total_basis_pnl_usd: -100.,
            total_round_trip_cost_usd: 200.,
            total_combined_net_usd: 700.,
            allocations: vec![StressAllocation {
                long_symbol: String::new(),
                short_symbol: String::new(),
                long_venue: "binance_spot".into(),
                short_venue: "binance_perp".into(),
                notional_usd: 50_000.,
            }],
            venue_exposure: BTreeMap::from([
                ("binance_spot".into(), Exposure { usd: 50_000. }),
                ("binance_perp".into(), Exposure { usd: 50_000. }),
            ]),
            asset_exposure: BTreeMap::from([("BTC".into(), Exposure { usd: 50_000. })]),
            hourly_curve: (0..=170)
                .rev()
                .map(|h| HourlyMark {
                    ts_ms: h * HOUR_MS,
                    cumulative_net_usd: -(h as f64) * 2.,
                })
                .collect(),
        }
    }

    #[test]
    fn instrument_quote_drives_depeg_notional_and_loss_limit() -> Result<()> {
        use crate::global::{model::venue_settlement_quote, venues::VENUES};
        assert!(VENUES
            .iter()
            .all(|id| venue_settlement_quote(id.as_str()).is_some()));
        assert_eq!(venue_settlement_quote("hl_hip3_xyz"), Some("USD"));
        let mut p = portfolio();
        p.allocations[0].short_symbol = "BTCUSDC".into();
        let r = evaluate_stress(
            &p,
            StressConfig {
                max_tolerable_loss_pct: 0.4,
                ..Default::default()
            },
        )?;
        assert_eq!(r.quote_mismatch_notional_usd, 50_000.);
        assert_eq!(r.quote_mismatch_pct_of_allocated, 100.);
        let scenarios = &r.scenarios[10..];
        assert_eq!(
            scenarios.iter().map(|s| s.pnl_usd).collect::<Vec<_>>(),
            [-250., -500., -1000.]
        );
        assert_eq!(scenarios[0].within_loss_limit, Some(true));
        assert_eq!(scenarios[1].within_loss_limit, Some(false));
        Ok(())
    }

    #[test]
    fn zero_tail_loss_formats_without_negative_zero() -> Result<()> {
        let mut p = portfolio();
        for (i, mark) in p.hourly_curve.iter_mut().rev().enumerate() {
            mark.cumulative_net_usd = i as f64;
        }
        let md = evaluate_stress(&p, StressConfig::default())?.markdown()?;
        assert!(md
            .lines()
            .any(|l| l.starts_with("| 168h |") && l.ends_with("| 0.00 | 0.00 |")));
        assert!(!md.contains("-0.00"));
        Ok(())
    }

    #[test]
    fn exact_scenarios_tie_break_and_tail_endpoints() -> Result<()> {
        let r = evaluate_stress(&portfolio(), StressConfig::default())?;
        assert_eq!(
            r.largest_venue.context("largest venue")?.name,
            "binance_perp"
        );
        let values: Vec<_> = r.scenarios.iter().map(|s| s.pnl_usd).collect();
        assert_eq!(
            values,
            [
                200.,
                -5000. * (7. / 365.),
                -250.,
                -500.,
                -1000.,
                500.,
                300.,
                -5000.,
                -12500.,
                -50000.,
                0.,
                0.,
                0.
            ]
        );
        assert_eq!(r.scenarios[4].remaining_collateral_usd, Some(24_000.));
        assert_eq!(r.scenarios[0].delta_vs_baseline_usd, Some(-500.));
        assert!(r.market_shocks_within_limit);
        for (h, tail) in [
            (1, r.historical_tails.worst_1h),
            (24, r.historical_tails.worst_24h),
            (168, r.historical_tails.worst_168h),
        ] {
            let tail = tail.context("missing tail")?;
            assert_eq!((tail.start_ms, tail.end_ms), (0, h * HOUR_MS));
            assert_eq!(tail.pnl_usd, -2. * h as f64);
        }
        Ok(())
    }

    #[test]
    fn empty_portfolio_and_invalid_inputs() -> Result<()> {
        let p: StressPortfolio = serde_json::from_str(
            r#"{"capital_usd":1000,"allocated_capital_usd":0,"actual_span_days":0,
            "total_funding_gross_usd":0,"total_basis_pnl_usd":0,"total_round_trip_cost_usd":0,"total_combined_net_usd":0,
            "allocations":[],"venue_exposure":{},"asset_exposure":{}}"#,
        )?;
        let r = evaluate_stress(&p, StressConfig::default())?;
        assert!(r.scenarios.iter().all(|s| s.pnl_usd == 0.));
        assert!(r.largest_venue.is_none() && r.historical_tails.worst_168h.is_none());
        assert!(evaluate_stress(
            &p,
            StressConfig {
                assumed_leverage: f64::NAN,
                ..StressConfig::default()
            }
        )
        .is_err());
        assert!(evaluate_stress(
            &p,
            StressConfig {
                max_tolerable_loss_pct: 101.,
                ..StressConfig::default()
            }
        )
        .is_err());
        assert!(serde_json::from_str::<StressPortfolio>("{}").is_err());
        let mut broken = portfolio();
        broken.hourly_curve.push(broken.hourly_curve[0].clone());
        assert!(evaluate_stress(&broken, StressConfig::default()).is_err());
        Ok(())
    }
}
