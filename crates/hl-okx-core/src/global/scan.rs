//! Public HTTP orchestration for global scans.
use super::{
    scoring::selected_candidates,
    venues::{build_adapter, hip3::HlHip3Adapter, GlobalVenueAdapter},
    GlobalVenueId, MarketQuote,
};
use crate::{http::PublicClient, venues::paths::resolve_output_dir, Config};
use anyhow::{ensure, Result};
use chrono::Utc;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub use super::{
    model::GlobalScanConfig,
    report::{GlobalScanReport, VenueHealth},
    scoring::{score_snapshots, GlobalScanStage1, L2Verification, Opportunity, OpportunityKind},
    venues::VENUES,
};
use super::{report::write_global_scan_report, scoring::verify_books};

impl Default for GlobalScanConfig {
    fn default() -> Self {
        Self {
            venues: VENUES.to_vec(),
            hip3_dexs: vec!["xyz".into()],
            asset_classes: vec![],
            assets: vec![],
            notional_usd: 1000.,
            verify_top: 10,
            depth_levels: 20,
            min_quote_volume_usd: 0.,
            max_index_diverge_bps: super::risk::DEFAULT_MAX_INDEX_DIVERGE_BPS,
            clean_only: false,
        }
    }
}
/// Verify a unique selection from the three rankings, caching depth per market.
pub fn verify_top_opportunities(
    http: &PublicClient,
    stage: &GlobalScanStage1,
    config: &GlobalScanConfig,
) -> Vec<L2Verification> {
    let adapters = make_adapters(config);
    verify_candidates(http, stage, config, &adapters)
}

fn verify_candidates(
    http: &PublicClient,
    stage: &GlobalScanStage1,
    config: &GlobalScanConfig,
    adapters: &[Box<dyn GlobalVenueAdapter>],
) -> Vec<L2Verification> {
    let candidates = selected_candidates(stage, config.verify_top);
    let needs_fx = candidates
        .iter()
        .flat_map(|o| [&o.long_leg, &o.short_leg])
        .any(|q| matches!(q.quote_currency.as_str(), "USDC" | "USDT"));
    let rates = super::venues::fx::usd_reference_rates(http, needs_fx);
    let key = |q: &MarketQuote| (q.venue.clone(), q.raw_symbol.clone());
    let mut books = BTreeMap::new();
    for q in candidates.iter().flat_map(|o| [&o.long_leg, &o.short_leg]) {
        books.entry(key(q)).or_insert_with(|| {
            adapters
                .iter()
                .find(|adapter| adapter.id() == q.venue_id && adapter.venue_name() == q.venue)
                .ok_or_else(|| "venue adapter unavailable".to_owned())?
                .fetch_l2_book(http, q, config.depth_levels)
                .map_err(|e| format!("{e:#}"))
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
    let adapters = make_adapters(config);
    let (venue_health, snapshots): (Vec<_>, Vec<_>) = std::thread::scope(|scope| {
        let workers: Vec<_> = adapters
            .iter()
            .map(|adapter| {
                let http = &http;
                (
                    adapter.venue_name(),
                    scope.spawn(move || adapter.fetch_snapshot(cfg, http)),
                )
            })
            .collect();
        workers
            .into_iter()
            .map(|(venue, handle)| {
                let result = handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("venue worker panicked"))
                    .and_then(|r| r)
                    .and_then(|s| {
                        ensure!(!s.quotes.is_empty(), "no valid public quotes");
                        Ok(s)
                    });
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
    let l2_verified_opportunities = verify_candidates(&http, &stage1, config, &adapters);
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
        write_global_scan_report(&mut report, &destination)?;
    }
    Ok(report)
}

fn make_adapters(config: &GlobalScanConfig) -> Vec<Box<dyn GlobalVenueAdapter>> {
    let mut adapters: Vec<Box<dyn GlobalVenueAdapter>> = Vec::with_capacity(config.venue_count());
    for &id in &config.venues {
        if id == GlobalVenueId::HlHip3 {
            for dex in &config.hip3_dexs {
                adapters.push(Box::new(HlHip3Adapter::new(dex)));
            }
        } else {
            adapters.push(build_adapter(id, ""));
        }
    }
    adapters
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::load_config, global::venues::hip3::parse_hl_hip3};
    use serde_json::json;

    #[test]
    fn multiple_hip3_builders_are_distinct_venues() -> Result<()> {
        let cfg = load_config(None)?;
        let options = GlobalScanConfig {
            venues: vec![GlobalVenueId::HlHip3, GlobalVenueId::KrakenPerp],
            hip3_dexs: vec!["xyz".into(), "flx".into()],
            ..GlobalScanConfig::default()
        };
        options.validate(&cfg)?;
        assert_eq!(options.venue_count(), 3);
        let adapters = make_adapters(&options);
        assert_eq!(
            adapters.iter().map(|a| a.venue_name()).collect::<Vec<_>>(),
            ["hl_hip3_xyz", "hl_hip3_flx", "kraken_perp"]
        );
        assert_eq!(GlobalScanConfig::default().venue_count(), VENUES.len());
        let snapshots = ["xyz","flx"].map(|dex| parse_hl_hip3(&cfg,dex,&json!([
            {"universe":[{"name":format!("{dex}:NVDA")}]},[{"midPx":"100","funding":"0.0001"}]
        ])));
        let opportunities = score_snapshots(&cfg, &snapshots, &options, 0).spread_opportunities;
        assert_eq!(opportunities.len(), 2);
        assert!(opportunities
            .iter()
            .any(|o| o.long_venue == "hl_hip3_xyz" && o.short_venue == "hl_hip3_flx"));
        Ok(())
    }

    #[test]
    fn selected_hip3_rejects_missing_invalid_and_case_insensitive_duplicates() -> Result<()> {
        let cfg = load_config(None)?;
        for (dexs, expected) in [
            (vec![], "at least one"),
            (vec![""], "invalid --hip3-dex"),
            (vec!["x/y"], "invalid --hip3-dex"),
            (vec!["é"], "invalid --hip3-dex"),
            (vec!["xyz", "XYZ"], "duplicate --hip3-dex"),
        ] {
            let options = GlobalScanConfig {
                venues: vec![GlobalVenueId::HlHip3],
                hip3_dexs: dexs.into_iter().map(str::to_owned).collect(),
                ..GlobalScanConfig::default()
            };
            assert!(options
                .validate(&cfg)
                .unwrap_err()
                .to_string()
                .contains(expected));
        }
        let options = GlobalScanConfig {
            venues: vec![GlobalVenueId::KrakenPerp],
            hip3_dexs: vec![],
            ..GlobalScanConfig::default()
        };
        options.validate(&cfg)?;
        assert_eq!(options.venue_count(), 1);
        Ok(())
    }
}
