//! Exact-target verification using public quotes and order books.

use super::{
    rebalance::{load_positions, positions, PairKey, PositionSpec},
    report::VenueHealth,
    risk::{has_hard_comparability_hazard, DEFAULT_MAX_INDEX_DIVERGE_BPS},
    scoring::{score_snapshots, verify_books, L2Verification, Opportunity},
    venues::{build_adapter, fx::usd_reference_rates, LiveFundingQuote, VENUES},
    GlobalScanConfig, GlobalVenueId, InstrumentKind, MarketQuote, VenueSnapshot,
};
use crate::{
    download::report_directory, http::PublicClient, types::Book, universe::is_banned_from_cfg,
    venues::paths::resolve_output_dir, Config,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct PreflightConfig {
    pub hip3_dexs: Vec<String>,
    pub max_index_diverge_bps: f64,
    pub notional_override_usd: Option<f64>,
    pub book_depth: usize,
}

impl Default for PreflightConfig {
    fn default() -> Self {
        Self {
            hip3_dexs: vec!["xyz".into()],
            max_index_diverge_bps: DEFAULT_MAX_INDEX_DIVERGE_BPS,
            notional_override_usd: None,
            book_depth: 25,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct TargetPreflightRow {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub requested_notional_usd: f64,
    pub ready: bool,
    #[serde(default)]
    pub l2_verified: bool,
    pub l2_long_depth_usd: Option<f64>,
    pub l2_short_depth_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_exit_vwap: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_exit_vwap: Option<f64>,
    pub l2_exec_spread_bps: Option<f64>,
    pub l2_net_spread_bps: Option<f64>,
    pub indicative_funding_apr_pct: Option<f64>,
    pub l2_fee_breakeven_hours: Option<f64>,
    #[serde(default)]
    pub funding_warnings: Vec<String>,
    #[serde(default)]
    pub market_hours_warning: bool,
    #[serde(default)]
    pub comparability_warnings: Vec<String>,
    pub issues: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct PreflightReport {
    pub orders_submitted: bool,
    pub ts_ms: i64,
    pub report_dir: Option<PathBuf>,
    pub venue_health: Vec<VenueHealth>,
    pub targets_requested: usize,
    pub targets_ready: usize,
    pub targets_blocked: usize,
    pub target_checks: Vec<TargetPreflightRow>,
    pub l2_verified_opportunities: Vec<L2Verification>,
}

pub type PreflightSnapshots = BTreeMap<String, Result<VenueSnapshot, String>>;
pub type PreflightBooks = BTreeMap<(String, String), Result<Book, String>>;

fn valid_dex(dex: &str) -> bool {
    !dex.is_empty() && dex.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn venue(name: &str, cfg: &PreflightConfig) -> Result<(GlobalVenueId, String)> {
    if name == "hl_hip3" {
        return Ok((
            GlobalVenueId::HlHip3,
            cfg.hip3_dexs
                .first()
                .context("hl_hip3 needs at least one --hip3-dex")?
                .to_ascii_lowercase(),
        ));
    }
    if let Some(dex) = name.strip_prefix("hl_hip3_") {
        ensure!(valid_dex(dex), "invalid HIP-3 venue {name}");
        return Ok((GlobalVenueId::HlHip3, dex.into()));
    }
    let id = VENUES
        .iter()
        .copied()
        .find(|v| v.as_str() == name)
        .with_context(|| format!("unknown venue {name}"))?;
    Ok((id, String::new()))
}

fn live_name((id, dex): &(GlobalVenueId, String)) -> String {
    if *id == GlobalVenueId::HlHip3 {
        format!("hl_hip3_{dex}")
    } else {
        id.as_str().into()
    }
}

struct Target {
    key: PairKey,
    long: (GlobalVenueId, String),
    short: (GlobalVenueId, String),
    notional: f64,
}

pub(super) fn validate_config(cfg: &PreflightConfig) -> Result<()> {
    ensure!(
        cfg.max_index_diverge_bps.is_finite() && cfg.max_index_diverge_bps > 0.,
        "invalid max-index-diverge-bps"
    );
    ensure!(
        cfg.notional_override_usd
            .is_none_or(|v| v.is_finite() && v > 0.),
        "invalid notional-override-usd"
    );
    ensure!(cfg.book_depth > 0, "book depth must be positive");
    let mut dexs = BTreeSet::new();
    for dex in &cfg.hip3_dexs {
        ensure!(
            valid_dex(dex) && dexs.insert(dex.to_ascii_lowercase()),
            "invalid or duplicate --hip3-dex {dex}"
        );
    }
    Ok(())
}

fn prepare(config: &Config, input: &[PositionSpec], cfg: &PreflightConfig) -> Result<Vec<Target>> {
    validate_config(cfg)?;
    positions(input)?
        .into_iter()
        .map(|(key, size)| {
            ensure!(
                !is_banned_from_cfg(&key.0, config),
                "blacklisted canonical asset {}",
                key.0
            );
            let long = venue(&key.1, cfg)?;
            let short = venue(&key.2, cfg)?;
            ensure!(
                !super::model::is_spot_venue(&key.2),
                "spot short is unsupported in preflight"
            );
            ensure!(
                long != short,
                "preflight requires distinct live venues for {}",
                key.0
            );
            Ok(Target {
                key,
                long,
                short,
                notional: cfg.notional_override_usd.unwrap_or(if size == 0. {
                    1000.
                } else {
                    size
                }),
            })
        })
        .collect()
}

pub(super) fn validate_targets(
    config: &Config,
    input: &[PositionSpec],
    cfg: &PreflightConfig,
) -> Result<()> {
    prepare(config, input, cfg).map(|_| ())
}

fn select_quote<'a>(
    snapshots: &'a PreflightSnapshots,
    venue: &str,
    asset: &str,
) -> Result<&'a MarketQuote, String> {
    let snapshot = snapshots
        .get(venue)
        .ok_or_else(|| format!("{venue}: venue discovery missing"))?
        .as_ref()
        .map_err(|e| format!("{venue}: discovery failed: {e}"))?;
    snapshot
        .quotes
        .iter()
        .filter(|q| q.venue == venue && q.canonical_asset == asset)
        .min_by(|a, b| {
            let volume =
                |q: &MarketQuote| q.quote_volume_24h.filter(|v| v.is_finite()).unwrap_or(0.);
            volume(b)
                .total_cmp(&volume(a))
                .then_with(|| a.raw_symbol.cmp(&b.raw_symbol))
        })
        .ok_or_else(|| format!("{venue}: missing live quote for {asset}"))
}

fn candidates(
    config: &Config,
    targets: &[Target],
    snapshots: &PreflightSnapshots,
    cfg: &PreflightConfig,
    ts: i64,
) -> Vec<Result<Opportunity, Vec<String>>> {
    let scan = GlobalScanConfig {
        max_index_diverge_bps: cfg.max_index_diverge_bps,
        ..GlobalScanConfig::default()
    };
    targets
        .iter()
        .map(|t| {
            let long = select_quote(snapshots, &live_name(&t.long), &t.key.0);
            let short = select_quote(snapshots, &live_name(&t.short), &t.key.0);
            match (long, short) {
                (Ok(long), Ok(short)) => {
                    let legs = [long, short].map(|q| VenueSnapshot {
                        venue: q.venue.clone(),
                        quotes: vec![q.clone()],
                    });
                    score_snapshots(config, &legs, &scan, ts)
                        .spread_opportunities
                        .into_iter()
                        .find(|o| o.long_venue == long.venue && o.short_venue == short.venue)
                        .ok_or_else(|| vec!["target direction or quote is unsupported".into()])
                }
                (long, short) => Err([long.err(), short.err()].into_iter().flatten().collect()),
            }
        })
        .collect()
}

fn book_key(q: &MarketQuote) -> (String, String) {
    (q.venue.clone(), q.raw_symbol.clone())
}

type FundingUpdates = BTreeMap<(String, String), Result<Option<LiveFundingQuote>, String>>;

fn needs_funding(q: &MarketQuote) -> bool {
    q.instrument_kind == InstrumentKind::Perpetual && q.funding_rate_period.is_none()
}

fn enrich_funding(snapshots: &mut PreflightSnapshots, updates: &FundingUpdates) {
    for q in snapshots
        .values_mut()
        .filter_map(|s| s.as_mut().ok())
        .flat_map(|s| &mut s.quotes)
        .filter(|q| needs_funding(q))
    {
        if let Some(Ok(Some(f))) = updates.get(&book_key(q)) {
            if f.funding_rate_period.is_finite()
                && f.funding_interval_hours.is_finite()
                && f.funding_interval_hours > 0.
            {
                q.mark_price = q
                    .mark_price
                    .or(f.mark_price.filter(|v| v.is_finite() && *v > 0.));
                q.index_price = q
                    .index_price
                    .or(f.index_price.filter(|v| v.is_finite() && *v > 0.));
                q.funding_rate_period = Some(f.funding_rate_period);
                q.funding_interval_hours = Some(f.funding_interval_hours);
            }
        }
    }
}

fn assemble(
    targets: &[Target],
    snapshots: &PreflightSnapshots,
    candidates: Vec<Result<Opportunity, Vec<String>>>,
    rates: &BTreeMap<String, f64>,
    books: &PreflightBooks,
    funding: &FundingUpdates,
    ts_ms: i64,
) -> PreflightReport {
    let mut target_checks = Vec::new();
    let mut l2_verified_opportunities = Vec::new();
    let book = |q: &MarketQuote| {
        books
            .get(&book_key(q))
            .ok_or("book unavailable")?
            .as_ref()
            .map_err(String::as_str)
    };
    for (t, candidate) in targets.iter().zip(candidates) {
        let mut row = TargetPreflightRow {
            canonical_asset: t.key.0.clone(),
            long_venue: t.key.1.clone(),
            short_venue: t.key.2.clone(),
            requested_notional_usd: t.notional,
            ready: false,
            l2_verified: false,
            l2_long_depth_usd: None,
            l2_short_depth_usd: None,
            long_exit_vwap: None,
            short_exit_vwap: None,
            l2_exec_spread_bps: None,
            l2_net_spread_bps: None,
            indicative_funding_apr_pct: None,
            l2_fee_breakeven_hours: None,
            funding_warnings: vec![],
            market_hours_warning: false,
            comparability_warnings: vec![],
            issues: vec![],
        };
        match candidate {
            Ok(op) => {
                for q in [&op.long_leg, &op.short_leg]
                    .into_iter()
                    .filter(|q| needs_funding(q))
                {
                    let reason = match funding.get(&book_key(q)) {
                        Some(Err(e)) => e.as_str(),
                        Some(Ok(_)) => "live funding unavailable",
                        None => continue,
                    };
                    row.funding_warnings
                        .push(format!("{} {}: {reason}", q.venue, q.raw_symbol));
                }
                let long = book(&op.long_leg);
                let short = book(&op.short_leg);
                let exit = |quote: &MarketQuote, book: &Book, buy| {
                    let rate = *rates.get(&quote.quote_currency.to_ascii_uppercase())?;
                    let levels = super::scoring::usd_levels(book, buy, rate).ok()?;
                    super::venues::util::vwap_fill_price(&levels, t.notional)
                        .map(|fill| fill.average_price)
                };
                row.long_exit_vwap = long
                    .as_ref()
                    .ok()
                    .and_then(|b| exit(&op.long_leg, b, false));
                row.short_exit_vwap = short
                    .as_ref()
                    .ok()
                    .and_then(|b| exit(&op.short_leg, b, true));
                let mut v = verify_books(op, long, short, rates, t.notional);
                row.l2_verified = v.l2_verified;
                row.l2_long_depth_usd = v.l2_long_depth_usd;
                row.l2_short_depth_usd = v.l2_short_depth_usd;
                row.l2_exec_spread_bps = v.l2_exec_spread_bps;
                row.l2_net_spread_bps = v.l2_net_spread_bps;
                row.indicative_funding_apr_pct = v.opportunity.indicative_funding_apr_pct;
                row.l2_fee_breakeven_hours = v.l2_fee_breakeven_hours;
                row.market_hours_warning = v.opportunity.market_hours_warning;
                row.comparability_warnings
                    .clone_from(&v.opportunity.comparability_warnings);
                if let Some(issue) = &v.l2_issue {
                    row.issues.push(issue.clone());
                }
                if has_hard_comparability_hazard(&row.comparability_warnings) {
                    row.issues.push("hard comparability hazard".into());
                }
                row.ready = row.l2_verified && row.issues.is_empty();
                // The book lookup uses concrete discovery names. The gate uses the target's exact key.
                v.opportunity.long_venue.clone_from(&t.key.1);
                v.opportunity.short_venue.clone_from(&t.key.2);
                l2_verified_opportunities.push(v);
            }
            Err(issues) => row.issues = issues,
        }
        target_checks.push(row);
    }
    let venue_health = targets
        .iter()
        .flat_map(|t| [live_name(&t.long), live_name(&t.short)])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|venue| {
            let snapshot = snapshots.get(&venue).map(Result::as_ref);
            let (canonical_assets, quote_count, error) = match snapshot {
                Some(Ok(s)) if !s.quotes.is_empty() => (
                    s.quotes.iter().map(|q| q.canonical_asset.clone()).collect(),
                    s.quotes.len(),
                    None,
                ),
                Some(Err(e)) => (BTreeSet::new(), 0, Some(e.clone())),
                _ => (BTreeSet::new(), 0, Some("no live quotes".into())),
            };
            VenueHealth {
                venue,
                ok: error.is_none(),
                quote_count,
                canonical_assets,
                error,
            }
        })
        .collect();
    let ready = target_checks.iter().filter(|r| r.ready).count();
    PreflightReport {
        orders_submitted: false,
        ts_ms,
        report_dir: None,
        venue_health,
        targets_requested: targets.len(),
        targets_ready: ready,
        targets_blocked: targets.len() - ready,
        target_checks,
        l2_verified_opportunities,
    }
}

pub fn evaluate_preflight(
    config: &Config,
    targets: &[PositionSpec],
    snapshots: &PreflightSnapshots,
    rates: &BTreeMap<String, f64>,
    books: &PreflightBooks,
    cfg: &PreflightConfig,
    ts_ms: i64,
) -> Result<PreflightReport> {
    let targets = prepare(config, targets, cfg)?;
    let candidates = candidates(config, &targets, snapshots, cfg, ts_ms);
    Ok(assemble(
        &targets,
        snapshots,
        candidates,
        rates,
        books,
        &FundingUpdates::new(),
        ts_ms,
    ))
}

impl PreflightReport {
    pub(super) fn markdown(&self) -> Result<String> {
        render_preflight(
            self.targets_ready,
            self.targets_requested,
            &self.target_checks,
        )
    }
}

pub(super) fn render_saved_preflight(doc: serde_json::Value) -> Result<String> {
    #[derive(Deserialize)]
    struct SavedPreflight {
        targets_ready: usize,
        targets_requested: usize,
        target_checks: Vec<TargetPreflightRow>,
    }
    let saved: SavedPreflight = serde_json::from_value(doc)?;
    render_preflight(
        saved.targets_ready,
        saved.targets_requested,
        &saved.target_checks,
    )
}

fn render_preflight(ready: usize, requested: usize, rows: &[TargetPreflightRow]) -> Result<String> {
    let mut md = format!("# Global preflight\n\nReady {}/{} · orders submitted false\n\n| Asset | Long | Short | Notional USD | Ready | L2 net bps | Warnings and issues |\n|---|---|---|---:|---|---:|---|\n",
            ready, requested);
    for row in rows {
        let issues = row
            .comparability_warnings
            .iter()
            .chain(&row.issues)
            .chain(&row.funding_warnings)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            md,
            "| {} | {} | {} | {:.2} | {} | {} | {} |",
            row.canonical_asset,
            row.long_venue,
            row.short_venue,
            row.requested_notional_usd,
            row.ready,
            row.l2_net_spread_bps
                .map_or_else(|| "—".into(), |v| format!("{v:.2}")),
            issues.replace('|', "\\|").replace(['\n', '\r'], " ")
        )?;
    }
    Ok(md)
}

mod live;
pub(super) use live::fetch_preflight;
pub use live::run_global_preflight;
#[cfg(test)]
mod tests;
