//! Indicative global rankings and public depth checks.
use super::{
    adapters::{fetch_venue_l2_book, fetch_venue_snapshot, vwap_fill_price},
    canonical_asset_from_cfg, is_rwa_class, AssetClass, GlobalVenueId, InstrumentKind, MarketQuote,
    VenueSnapshot,
};
use crate::{
    download::report_directory,
    http::PublicClient,
    types::{Book, Level},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Datelike, Utc, Weekday};
use serde::Serialize;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub const VENUES: [GlobalVenueId; 7] = [
    GlobalVenueId::OndoPerp,
    GlobalVenueId::OndoSpot,
    GlobalVenueId::HlHip3,
    GlobalVenueId::Lighter,
    GlobalVenueId::Paradex,
    GlobalVenueId::Aster,
    GlobalVenueId::Ostium,
];

pub struct GlobalScanConfig {
    pub venues: Vec<GlobalVenueId>,
    pub hip3_dex: String,
    pub asset_classes: Vec<AssetClass>,
    pub assets: Vec<String>,
    pub notional_usd: f64,
    pub verify_top: usize,
    pub depth_levels: usize,
    pub min_quote_volume_usd: f64,
}
impl Default for GlobalScanConfig {
    fn default() -> Self {
        Self {
            venues: VENUES.to_vec(),
            hip3_dex: "xyz".into(),
            asset_classes: vec![],
            assets: vec![],
            notional_usd: 1000.,
            verify_top: 10,
            depth_levels: 20,
            min_quote_volume_usd: 0.,
        }
    }
}
impl GlobalScanConfig {
    fn validate(&self, cfg: &Config) -> Result<()> {
        ensure!(!self.venues.is_empty(), "at least one venue is required");
        ensure!(
            self.venues
                .iter()
                .map(|v| v.as_str())
                .collect::<BTreeSet<_>>()
                .len()
                == self.venues.len(),
            "duplicate --venue"
        );
        ensure!(
            !self.hip3_dex.is_empty()
                && self
                    .hip3_dex
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "invalid --hip3-dex"
        );
        ensure!(
            self.notional_usd.is_finite() && self.notional_usd > 0.,
            "--notional-usd must be finite and positive"
        );
        ensure!(
            (1..=1000).contains(&self.depth_levels),
            "depth_levels must be between 1 and 1000"
        );
        ensure!(
            self.min_quote_volume_usd.is_finite() && self.min_quote_volume_usd >= 0.,
            "invalid minimum quote volume"
        );
        for asset in &self.assets {
            ensure!(
                canonical_asset_from_cfg(asset, "", cfg)
                    .is_some_and(|a| a.eq_ignore_ascii_case(asset)),
                "invalid or blacklisted --asset {asset:?}"
            );
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpportunityKind {
    PerpPerp,
    PerpOracle,
    CashAndCarry,
}

#[derive(Clone, Debug, Serialize)]
pub struct Opportunity {
    pub canonical_asset: String,
    pub asset_class: AssetClass,
    pub kind: OpportunityKind,
    pub long_venue: String,
    pub short_venue: String,
    pub long_leg: MarketQuote,
    pub short_leg: MarketQuote,
    pub raw_spread_bps: f64,
    pub round_trip_fee_bps: Option<f64>,
    pub net_spread_bps: Option<f64>,
    /// Rate-normalized hourly differential, independent of settlement timing.
    pub funding_edge_per_hour_bps: Option<f64>,
    /// Indicative, uncompounded annualization.
    pub indicative_funding_apr_pct: Option<f64>,
    pub market_hours_warning: bool,
    pub executable_both_top: bool,
    pub quote_currency_mismatch: bool,
}
#[derive(Default, Debug, Serialize)]
pub struct GlobalScanStage1 {
    pub spread_opportunities: Vec<Opportunity>,
    pub cash_and_carry_opportunities: Vec<Opportunity>,
    pub funding_opportunities: Vec<Opportunity>,
}
fn finite(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}
fn spread(buy: f64, sell: f64) -> Option<f64> {
    finite((sell - buy) / (buy / 2. + sell / 2.) * 10000.)
}
fn hourly(q: &MarketQuote) -> Option<f64> {
    if q.instrument_kind == InstrumentKind::Spot {
        return Some(0.);
    }
    let hours = q
        .funding_interval_hours
        .filter(|h| h.is_finite() && *h > 0.)?;
    finite(q.funding_rate_period? / hours)
}
fn descending(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}
fn spread_rank(a: &Opportunity, b: &Opportunity) -> Ordering {
    descending(a.net_spread_bps, b.net_spread_bps)
        .then_with(|| b.raw_spread_bps.total_cmp(&a.raw_spread_bps))
        .then_with(|| {
            (
                &a.canonical_asset,
                &a.long_venue,
                &a.short_venue,
                &a.long_leg.raw_symbol,
                &a.short_leg.raw_symbol,
            )
                .cmp(&(
                    &b.canonical_asset,
                    &b.long_venue,
                    &b.short_venue,
                    &b.long_leg.raw_symbol,
                    &b.short_leg.raw_symbol,
                ))
        })
}

/// Score snapshots without network or filesystem access.
pub fn score_snapshots(
    cfg: &Config,
    snapshots: &[VenueSnapshot],
    config: &GlobalScanConfig,
    ts_ms: i64,
) -> GlobalScanStage1 {
    use InstrumentKind::{Oracle, Perpetual, Spot};
    let weekend = DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .is_some_and(|ts| matches!(ts.weekday(), Weekday::Sat | Weekday::Sun));
    let mut groups = BTreeMap::<String, Vec<&MarketQuote>>::new();
    let mut closed = BTreeSet::new();
    for q in snapshots.iter().flat_map(|s| &s.quotes) {
        let asset = q.canonical_asset.to_ascii_uppercase();
        if canonical_asset_from_cfg(&q.raw_symbol, &q.venue, cfg).as_deref() != Some(&asset) {
            continue;
        }
        if q.venue_id == GlobalVenueId::Ostium && q.market_open == Some(false) {
            closed.insert(asset.clone());
        }
        if !q.bid.is_finite()
            || !q.ask.is_finite()
            || q.bid <= 0.
            || q.ask < q.bid
            || (!config.asset_classes.is_empty() && !config.asset_classes.contains(&q.asset_class))
            || (!config.assets.is_empty()
                && !config.assets.iter().any(|a| a.eq_ignore_ascii_case(&asset)))
            || q.quote_volume_24h
                .is_some_and(|v| !v.is_finite() || v < config.min_quote_volume_usd)
        {
            continue;
        }
        groups.entry(asset).or_default().push(q);
    }
    let mut stage = GlobalScanStage1::default();
    for (asset, quotes) in groups {
        for &long in &quotes {
            for &short in &quotes {
                if long.venue == short.venue {
                    continue;
                }
                let kind = match (long.instrument_kind, short.instrument_kind) {
                    (Perpetual, Perpetual) => OpportunityKind::PerpPerp,
                    (Spot, Perpetual) => OpportunityKind::CashAndCarry,
                    (Perpetual, Oracle) | (Oracle, Perpetual) => OpportunityKind::PerpOracle,
                    _ => continue,
                };
                let class = [long.asset_class, short.asset_class]
                    .into_iter()
                    .find(|a| is_rwa_class(*a))
                    .unwrap_or(if long.asset_class == AssetClass::Unknown {
                        short.asset_class
                    } else {
                        long.asset_class
                    });
                let Some(raw) = spread(long.ask, short.bid) else {
                    continue;
                };
                let fees = long
                    .taker_bps
                    .zip(short.taker_bps)
                    .and_then(|(l, s)| finite(2. * (l + s)));
                let funding = if kind == OpportunityKind::PerpOracle {
                    None
                } else {
                    hourly(short)
                        .zip(hourly(long))
                        .and_then(|(s, l)| finite((s - l) * 10000.))
                };
                let opportunity = Opportunity {
                    canonical_asset: asset.clone(),
                    asset_class: class,
                    kind,
                    long_venue: long.venue.clone(),
                    short_venue: short.venue.clone(),
                    long_leg: long.clone(),
                    short_leg: short.clone(),
                    raw_spread_bps: raw,
                    round_trip_fee_bps: fees,
                    net_spread_bps: fees.and_then(|fee| finite(raw - fee)),
                    funding_edge_per_hour_bps: funding,
                    indicative_funding_apr_pct: funding
                        .and_then(|v| finite(v / 10000. * 24. * 365. * 100.)),
                    market_hours_warning: is_rwa_class(class)
                        && (weekend
                            || closed.contains(&asset)
                            || long.market_open == Some(false)
                            || short.market_open == Some(false)),
                    executable_both_top: long.executable_top && short.executable_top,
                    quote_currency_mismatch: !long
                        .quote_currency
                        .eq_ignore_ascii_case(&short.quote_currency),
                };
                match kind {
                    OpportunityKind::PerpPerp => {
                        stage.funding_opportunities.push(opportunity.clone())
                    }
                    OpportunityKind::CashAndCarry => {
                        stage.cash_and_carry_opportunities.push(opportunity.clone())
                    }
                    OpportunityKind::PerpOracle => {}
                }
                stage.spread_opportunities.push(opportunity);
            }
        }
    }
    stage.spread_opportunities.sort_by(spread_rank);
    for list in [
        &mut stage.funding_opportunities,
        &mut stage.cash_and_carry_opportunities,
    ] {
        list.sort_by(|a, b| {
            descending(a.funding_edge_per_hour_bps, b.funding_edge_per_hour_bps)
                .then_with(|| spread_rank(a, b))
        });
    }
    stage
}

#[derive(Debug, Serialize)]
pub struct L2Verification {
    #[serde(flatten)]
    pub opportunity: Opportunity,
    pub l2_long_vwap: Option<f64>,
    pub l2_short_vwap: Option<f64>,
    pub l2_exec_spread_bps: Option<f64>,
    pub l2_net_spread_bps: Option<f64>,
    pub l2_long_depth_usd: Option<f64>,
    pub l2_short_depth_usd: Option<f64>,
    pub l2_verified: bool,
    pub l2_issue: Option<String>,
}
fn usd_levels(book: &Book, buy: bool, fx: f64) -> Result<Vec<Level>> {
    ensure!(
        book.bid().zip(book.ask()).is_some_and(|(b, a)| b <= a)
            && book.bids.windows(2).all(|p| p[0].px >= p[1].px)
            && book.asks.windows(2).all(|p| p[0].px <= p[1].px)
            && book
                .bids
                .iter()
                .chain(&book.asks)
                .all(|l| l.px.is_finite() && l.px > 0. && l.sz_base.is_finite() && l.sz_base > 0.),
        "invalid, unsorted or crossed book"
    );
    let side = if buy { &book.asks } else { &book.bids };
    side.iter()
        .map(|level| {
            let px = finite(level.px * fx)
                .filter(|v| *v > 0.)
                .context("invalid USD depth price")?;
            Ok(Level {
                px,
                sz_base: level.sz_base,
            })
        })
        .collect()
}
fn verify_books(
    opportunity: Opportunity,
    long: Result<&Book, &str>,
    short: Result<&Book, &str>,
    rates: &BTreeMap<String, f64>,
    notional: f64,
) -> L2Verification {
    let mut r = L2Verification {
        opportunity,
        l2_long_vwap: None,
        l2_short_vwap: None,
        l2_exec_spread_bps: None,
        l2_net_spread_bps: None,
        l2_long_depth_usd: None,
        l2_short_depth_usd: None,
        l2_verified: false,
        l2_issue: None,
    };
    let mut issues = Vec::new();
    for (side, quote, book, buy, depth, vwap) in [
        (
            "long",
            &r.opportunity.long_leg,
            long,
            true,
            &mut r.l2_long_depth_usd,
            &mut r.l2_long_vwap,
        ),
        (
            "short",
            &r.opportunity.short_leg,
            short,
            false,
            &mut r.l2_short_depth_usd,
            &mut r.l2_short_vwap,
        ),
    ] {
        let levels = book
            .map_err(|error| anyhow::anyhow!("{error}"))
            .and_then(|book| {
                let rate = rates
                    .get(&quote.quote_currency.to_ascii_uppercase())
                    .copied()
                    .with_context(|| {
                        format!("USD conversion unavailable for {}", quote.quote_currency)
                    })?;
                usd_levels(book, buy, rate)
            });
        match levels {
            Ok(levels) => {
                *depth = finite(levels.iter().map(|l| l.px * l.sz_base).sum());
                *vwap = vwap_fill_price(&levels, notional).map(|fill| fill.average_price);
                if vwap.is_none() {
                    issues.push(format!("{side}: insufficient depth"));
                }
            }
            Err(error) => issues.push(format!("{side}: {error:#}")),
        }
    }
    r.l2_exec_spread_bps = r
        .l2_long_vwap
        .zip(r.l2_short_vwap)
        .and_then(|(l, s)| spread(l, s));
    r.l2_verified = r.l2_exec_spread_bps.is_some();
    r.l2_net_spread_bps = r
        .l2_exec_spread_bps
        .zip(r.opportunity.round_trip_fee_bps)
        .and_then(|(s, f)| finite(s - f));
    if !issues.is_empty() {
        r.l2_issue = Some(issues.join("; "));
    }
    r
}
fn selected_candidates(stage: &GlobalScanStage1, limit: usize) -> Vec<&Opportunity> {
    let mut rankings = [
        &stage.spread_opportunities,
        &stage.cash_and_carry_opportunities,
        &stage.funding_opportunities,
    ]
    .map(|rows| {
        rows.iter()
            .filter(|o| o.long_leg.has_l2_book && o.short_leg.has_l2_book)
    });
    let mut seen = BTreeSet::new();
    let mut selected = Vec::new();
    while selected.len() < limit {
        let before = selected.len();
        for ranking in &mut rankings {
            if let Some(o) = ranking.find(|o| {
                seen.insert((
                    &o.long_venue,
                    &o.long_leg.raw_symbol,
                    &o.short_venue,
                    &o.short_leg.raw_symbol,
                ))
            }) {
                selected.push(o);
                if selected.len() == limit {
                    break;
                }
            }
        }
        if selected.len() == before {
            break;
        }
    }
    selected
}
fn usd_reference_rates(http: &PublicClient, selected: &[&Opportunity]) -> BTreeMap<String, f64> {
    let mut rates = BTreeMap::from([("USD".into(), 1.)]);
    if !selected
        .iter()
        .flat_map(|o| [&o.long_leg, &o.short_leg])
        .any(|q| matches!(q.quote_currency.as_str(), "USDC" | "USDT"))
    {
        return rates;
    }
    let url = "https://api.kraken.com/0/public/Ticker?pair=USDTZUSD,USDCUSD";
    if let Ok(doc) = http.get_json(url, Duration::from_secs(10)) {
        if let Some(rows) = doc["result"].as_object() {
            for (pair, row) in rows {
                let currency = match pair.as_str() {
                    "USDTZUSD" | "USDTUSD" => "USDT",
                    "USDCZUSD" | "USDCUSD" => "USDC",
                    _ => continue,
                };
                let side = |k| {
                    row.get(k)?
                        .get(0)?
                        .as_str()?
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v > 0.)
                };
                if let Some((bid, ask)) = side("b").zip(side("a")).filter(|(b, a)| b <= a) {
                    rates.insert(currency.into(), bid / 2. + ask / 2.);
                }
            }
        }
    }
    rates
}
/// Verify a unique selection from the three rankings, caching depth per market.
pub fn verify_top_opportunities(
    http: &PublicClient,
    stage: &GlobalScanStage1,
    config: &GlobalScanConfig,
) -> Vec<L2Verification> {
    let candidates = selected_candidates(stage, config.verify_top);
    let rates = usd_reference_rates(http, &candidates);
    let key = |q: &MarketQuote| (q.venue.clone(), q.raw_symbol.clone());
    let mut books = BTreeMap::new();
    for q in candidates.iter().flat_map(|o| [&o.long_leg, &o.short_leg]) {
        books.entry(key(q)).or_insert_with(|| {
            fetch_venue_l2_book(http, q, config.depth_levels).map_err(|e| format!("{e:#}"))
        });
    }
    let book = |q: &MarketQuote| {
        books
            .get(&key(q))
            .ok_or("book unavailable")?
            .as_ref()
            .map_err(String::as_str)
    };
    candidates
        .into_iter()
        .map(|o| {
            verify_books(
                o.clone(),
                book(&o.long_leg),
                book(&o.short_leg),
                &rates,
                config.notional_usd,
            )
        })
        .collect()
}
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
        md.push_str("\n## L2-Verified Opportunities\n\n| Asset | Long | Short | Long VWAP USD | Short VWAP USD | Net bps | Verified | Issue |\n|---|---|---|---:|---:|---:|---|---|\n");
        for r in &self.l2_verified_opportunities {
            let o = &r.opportunity;
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} | {} | {} |",
                cell(&o.canonical_asset),
                cell(&o.long_venue),
                cell(&o.short_venue),
                num(r.l2_long_vwap),
                num(r.l2_short_vwap),
                num(r.l2_net_spread_bps),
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
            let _=writeln!(md,"\n## {title}\n\n| Asset | Long | Short | Raw bps | Net bps | Funding bps/h | Indicative APR % | Hours warning | Quote mismatch |\n|---|---|---|---:|---:|---:|---:|---|---|");
            for o in rows.iter().take(20) {
                let _ = writeln!(
                    md,
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                    cell(&o.canonical_asset),
                    cell(&o.long_venue),
                    cell(&o.short_venue),
                    num(Some(o.raw_spread_bps)),
                    num(o.net_spread_bps),
                    num(o.funding_edge_per_hour_bps),
                    num(o.indicative_funding_apr_pct),
                    o.market_hours_warning,
                    o.quote_currency_mismatch
                );
            }
        }
        md
    }
}
/// Validate inputs, query public venues concurrently, and optionally write a report.
pub fn run_global_scan(
    cfg: &Config,
    config: &GlobalScanConfig,
    reports_dir: Option<&Path>,
) -> Result<GlobalScanReport> {
    config.validate(cfg)?;
    let destination = reports_dir
        .map(|dir| resolve_output_dir(&cfg.repo_root, dir, true))
        .transpose()?;
    let http = PublicClient::new()?;
    let ts_ms = Utc::now().timestamp_millis();
    let (venue_health, snapshots): (Vec<_>, Vec<_>) = std::thread::scope(|scope| {
        let workers: Vec<_> = config
            .venues
            .iter()
            .map(|&id| {
                let http = &http;
                (
                    id,
                    scope
                        .spawn(move || fetch_venue_snapshot(http, cfg, id, Some(&config.hip3_dex))),
                )
            })
            .collect();
        workers
            .into_iter()
            .map(|(id, handle)| {
                let result = handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("venue worker panicked"))
                    .and_then(|r| r)
                    .and_then(|s| {
                        ensure!(!s.quotes.is_empty(), "no valid public quotes");
                        Ok(s)
                    });
                let venue = if id == GlobalVenueId::HlHip3 {
                    format!("hl_hip3_{}", config.hip3_dex)
                } else {
                    id.as_str().into()
                };
                match result {
                    Ok(s) => (
                        VenueHealth {
                            venue,
                            ok: true,
                            quote_count: s.quotes.len(),
                            canonical_assets: s
                                .quotes
                                .iter()
                                .map(|quote| quote.canonical_asset.clone())
                                .collect(),
                            error: None,
                        },
                        Some(s),
                    ),
                    Err(e) => (
                        VenueHealth {
                            venue,
                            ok: false,
                            quote_count: 0,
                            canonical_assets: BTreeSet::new(),
                            error: Some(format!("{e:#}")),
                        },
                        None,
                    ),
                }
            })
            .unzip()
    });
    let snapshots: Vec<_> = snapshots.into_iter().flatten().collect();
    ensure!(
        !snapshots.is_empty(),
        "all selected venues failed: {}",
        venue_health
            .iter()
            .filter_map(|h| h.error.as_ref().map(|e| format!("{}: {e}", h.venue)))
            .collect::<Vec<_>>()
            .join("; ")
    );
    let stage1 = score_snapshots(cfg, &snapshots, config, ts_ms);
    let l2_verified_opportunities = verify_top_opportunities(&http, &stage1, config);
    let mut report = GlobalScanReport {
        orders_submitted: false,
        ts_ms,
        notional_usd: config.notional_usd,
        report_dir: None,
        venue_health,
        stage1,
        l2_verified_opportunities,
    };
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        fs::write(
            dir.join("global_scan.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_scan.md"), report.markdown())?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::load_config, global::classify_asset};

    fn quote(
        id: GlobalVenueId,
        asset: &str,
        bid: f64,
        rate: f64,
        hours: f64,
        fee: Option<f64>,
    ) -> MarketQuote {
        let (venue, raw, currency, kind) = match id {
            GlobalVenueId::OndoPerp => (
                "ondo_perp",
                format!("{asset}-USD.P"),
                "USD",
                InstrumentKind::Perpetual,
            ),
            GlobalVenueId::OndoSpot => (
                "ondo_spot",
                format!("{asset}-USDC"),
                "USDC",
                InstrumentKind::Spot,
            ),
            GlobalVenueId::HlHip3 => (
                "hl_hip3_xyz",
                format!("xyz:{asset}"),
                "USD",
                InstrumentKind::Perpetual,
            ),
            GlobalVenueId::Aster => (
                "aster",
                format!("{asset}USDT"),
                "USDT",
                InstrumentKind::Perpetual,
            ),
            GlobalVenueId::Ostium => (
                "ostium",
                format!("{asset}/USD"),
                "USD",
                InstrumentKind::Oracle,
            ),
            _ => (
                id.as_str(),
                asset.to_owned(),
                "USDC",
                InstrumentKind::Perpetual,
            ),
        };
        MarketQuote {
            venue_id: id,
            venue: venue.into(),
            raw_symbol: raw,
            canonical_asset: asset.into(),
            quote_currency: currency.into(),
            asset_class: classify_asset(asset),
            instrument_kind: kind,
            bid,
            ask: bid + 1.,
            executable_top: !matches!(id, GlobalVenueId::Ostium | GlobalVenueId::HlHip3),
            mark_price: None,
            index_price: None,
            funding_rate_period: Some(rate),
            funding_interval_hours: Some(hours),
            maker_bps: None,
            taker_bps: fee,
            market_id: None,
            market_open: Some(true),
            has_l2_book: id != GlobalVenueId::Ostium,
            ts_ms: None,
            quote_volume_24h: None,
            open_interest: None,
        }
    }

    fn score(
        cfg: &Config,
        quotes: Vec<MarketQuote>,
        options: &GlobalScanConfig,
        ts_ms: i64,
    ) -> GlobalScanStage1 {
        let snapshots = quotes
            .into_iter()
            .map(|q| VenueSnapshot {
                venue: q.venue.clone(),
                quotes: vec![q],
            })
            .collect::<Vec<_>>();
        score_snapshots(cfg, &snapshots, options, ts_ms)
    }

    #[test]
    fn ranks_spreads_funding_and_spot_long_only() -> Result<()> {
        use GlobalVenueId::*;
        let cfg = load_config(None)?;
        let quotes = vec![
            quote(OndoPerp, "NVDA", 100., 0.0001, 1., Some(5.)),
            quote(HlHip3, "NVDA", 103., 0.0004, 1., Some(4.5)),
            quote(OndoSpot, "NVDA", 99., 0.01, 1., Some(6.)),
            quote(Lighter, "BTC", 100., 0.0001, 1., Some(0.)),
            quote(Aster, "BTC", 102., 0.004, 8., Some(4.)),
            quote(Paradex, "BTC", 105., 0., 1., None),
            quote(OndoPerp, "SKHYNIX", 10., 0., 1., Some(0.)),
            quote(HlHip3, "SKHYNIX", 20., 0., 1., Some(0.)),
        ];
        let options = GlobalScanConfig::default();
        let stage = score(&cfg, quotes.clone(), &options, 0);
        assert_eq!(
            stage.spread_opportunities[0].kind,
            OpportunityKind::CashAndCarry
        );
        assert!(stage
            .spread_opportunities
            .iter()
            .all(|o| o.canonical_asset != "SKHYNIX"));
        assert!(stage
            .spread_opportunities
            .iter()
            .skip_while(|o| o.net_spread_bps.is_some())
            .all(|o| o.net_spread_bps.is_none()));
        let btc = stage
            .funding_opportunities
            .iter()
            .find(|o| o.long_venue == "lighter" && o.short_venue == "aster")
            .unwrap();
        assert_eq!(btc.round_trip_fee_bps, Some(8.));
        assert_eq!(btc.funding_edge_per_hour_bps, Some(4.));
        assert!(btc.quote_currency_mismatch);
        assert_eq!(btc.short_leg.funding_rate_period, Some(0.004));
        assert_eq!(btc.short_leg.funding_interval_hours, Some(8.));
        assert!((btc.indicative_funding_apr_pct.unwrap() - 350.4).abs() < 1e-12);
        let nvda = stage
            .funding_opportunities
            .iter()
            .find(|o| o.long_venue == "ondo_perp" && o.short_venue == "hl_hip3_xyz")
            .unwrap();
        assert!((nvda.funding_edge_per_hour_bps.unwrap() - 3.).abs() < 1e-12);
        assert!(!nvda.executable_both_top);
        assert_eq!(nvda.round_trip_fee_bps, Some(19.));
        assert!(stage
            .spread_opportunities
            .iter()
            .any(|o| o.short_venue == "paradex" && o.net_spread_bps.is_none()));
        assert_eq!(stage.cash_and_carry_opportunities.len(), 2);
        assert_eq!(
            stage.cash_and_carry_opportunities[0].short_venue,
            "hl_hip3_xyz"
        );
        assert!(stage
            .spread_opportunities
            .iter()
            .all(|o| o.short_leg.instrument_kind != InstrumentKind::Spot));
        let selected = selected_candidates(&stage, 4);
        assert_eq!(selected.len(), 4);
        assert_eq!(
            selected
                .iter()
                .map(|o| (&o.long_venue, &o.short_venue, &o.canonical_asset))
                .collect::<BTreeSet<_>>()
                .len(),
            4
        );
        let filtered = GlobalScanConfig {
            assets: vec!["nvda".into()],
            asset_classes: vec![AssetClass::Equity],
            ..options
        };
        assert!(score(&cfg, quotes, &filtered, 0)
            .spread_opportunities
            .iter()
            .all(|o| o.canonical_asset == "NVDA"));
        Ok(())
    }

    #[test]
    fn rwa_hours_and_oracle_are_indicative() -> Result<()> {
        use GlobalVenueId::*;
        let cfg = load_config(None)?;
        let options = GlobalScanConfig::default();
        let quotes = vec![
            quote(OndoPerp, "NVDA", 100., 0., 1., Some(5.)),
            quote(HlHip3, "NVDA", 101., 0., 1., Some(5.)),
            quote(Lighter, "BTC", 100., 0., 1., Some(0.)),
            quote(Aster, "BTC", 101., 0., 8., Some(4.)),
        ];
        let weekday = score(&cfg, quotes.clone(), &options, 0);
        assert!(weekday
            .spread_opportunities
            .iter()
            .all(|o| !o.market_hours_warning));
        let saturday = score(&cfg, quotes.clone(), &options, 2 * crate::timeutil::DAY_MS);
        assert!(saturday
            .spread_opportunities
            .iter()
            .all(|o| o.market_hours_warning == (o.canonical_asset == "NVDA")));
        let mut closed = quote(Ostium, "NVDA", 100., 0., 1., Some(4.));
        closed.market_open = Some(false);
        let stage = score(&cfg, [quotes, vec![closed]].concat(), &options, 0);
        assert!(stage
            .spread_opportunities
            .iter()
            .all(|o| o.market_hours_warning == (o.canonical_asset == "NVDA")));
        assert!(stage
            .spread_opportunities
            .iter()
            .any(|o| o.kind == OpportunityKind::PerpOracle));
        assert!(selected_candidates(&stage, usize::MAX)
            .iter()
            .all(|o| o.kind != OpportunityKind::PerpOracle));
        Ok(())
    }

    #[test]
    fn verifies_vwap_depth_and_renders_escaped_tables() -> Result<()> {
        use GlobalVenueId::*;
        let cfg = load_config(None)?;
        let stage = score(
            &cfg,
            vec![
                quote(OndoPerp, "NVDA", 9., 0., 1., Some(5.)),
                quote(HlHip3, "NVDA", 20., 0., 1., Some(4.5)),
            ],
            &GlobalScanConfig::default(),
            0,
        );
        let opp = stage.spread_opportunities[0].clone();
        let make_book = |bid, ask, size| Book {
            bids: vec![Level {
                px: bid,
                sz_base: size,
            }],
            asks: vec![Level {
                px: ask,
                sz_base: size,
            }],
            ts_ms: None,
            request_sent_ms: None,
        };
        let mut long = make_book(9., 10., 2.);
        long.asks.push(Level {
            px: 20.,
            sz_base: 3.,
        });
        let short = make_book(18., 19., 4.);
        let rates = BTreeMap::from([("USD".into(), 1.)]);
        let verified = verify_books(opp.clone(), Ok(&long), Ok(&short), &rates, 40.);
        assert!(verified.l2_verified);
        assert_eq!(verified.l2_long_vwap, Some(40. / 3.));
        assert_eq!(verified.l2_short_vwap, Some(18.));
        assert_eq!(verified.l2_long_depth_usd, Some(80.));
        assert_eq!(verified.l2_short_depth_usd, Some(72.));
        let insufficient = verify_books(opp.clone(), Ok(&long), Ok(&short), &rates, 75.);
        assert!(!insufficient.l2_verified);
        assert!(insufficient
            .l2_issue
            .unwrap()
            .contains("short: insufficient depth"));
        let crossed = make_book(22., 21., 10.);
        let failed = verify_books(opp, Ok(&long), Ok(&crossed), &rates, 40.);
        assert!(!failed.l2_verified);
        assert!(failed.l2_issue.unwrap().contains("crossed"));
        let report = GlobalScanReport {
            orders_submitted: false,
            ts_ms: 0,
            notional_usd: 40.,
            report_dir: None,
            venue_health: vec![VenueHealth {
                venue: "bad|venue".into(),
                ok: false,
                quote_count: 0,
                canonical_assets: BTreeSet::new(),
                error: Some("bad\n|reply".into()),
            }],
            stage1: stage,
            l2_verified_opportunities: vec![verified],
        };
        let md = report.markdown();
        for heading in [
            "Venue Health",
            "L2-Verified Opportunities",
            "Top Cash & Carry (Spot-Perp)",
            "Top Funding Differentials",
            "Top Raw Spreads",
        ] {
            assert!(md.contains(&format!("## {heading}")));
        }
        assert!(md.contains("bad&#124;venue | false | 0 | bad &#124;reply"));
        Ok(())
    }
}
