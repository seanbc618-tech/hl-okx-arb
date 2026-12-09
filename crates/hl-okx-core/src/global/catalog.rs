//! Registered venue capabilities and optional public discovery latency.

use super::{
    basis_carry::SUPPORTED_BASIS_CARRY_VENUES,
    carry::SUPPORTED_CARRY_VENUES,
    venues::{build_adapter, GlobalVenueAdapter, VENUES},
    GlobalScanConfig, GlobalVenueId, InstrumentKind,
};
use crate::{
    download::report_directory, http::PublicClient, venues::paths::resolve_output_dir, Config,
};
use anyhow::{ensure, Result};
use serde::Serialize;
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    thread,
    time::Instant,
};

#[derive(Serialize)]
pub struct VenueCapability {
    pub venue_id: &'static str,
    pub venue_kind: InstrumentKind,
    pub supports_live_l2: bool,
    pub supports_historical_carry: bool,
    pub supports_historical_basis_carry: bool,
    pub default_taker_fee_bps: f64,
    pub notes: &'static str,
}

fn capability(adapter: &dyn GlobalVenueAdapter) -> VenueCapability {
    let id = adapter.id();
    let venue_id = id.as_str();
    let venue_kind = adapter.instrument_kind();
    let carry = SUPPORTED_CARRY_VENUES.contains(&venue_id);
    let basis = SUPPORTED_BASIS_CARRY_VENUES.contains(&venue_id);
    VenueCapability {
        venue_id,
        venue_kind,
        supports_live_l2: adapter.supports_live_l2(),
        supports_historical_carry: carry,
        supports_historical_basis_carry: basis,
        default_taker_fee_bps: id.default_taker_fee_bps(),
        notes: match venue_kind {
            InstrumentKind::Spot if venue_id == "kraken_spot" => {
                "Fiat USD spot; public hourly OHLC is limited to about 30 days."
            }
            InstrumentKind::Spot if venue_id == "htx_spot" => {
                "USDT spot, zero funding. Public hourly candles cover at most 83 days."
            }
            InstrumentKind::Spot if venue_id == "mexc_spot" => {
                "USDT spot, modeled 5 bps taker, public hourly candles."
            }
            InstrumentKind::Spot if venue_id == "bitfinex_spot" => {
                "Fiat USD spot with public hourly candles."
            }
            InstrumentKind::Spot if venue_id == "coinbase_spot" => {
                "Fiat USD spot majors with public hourly candles."
            }
            InstrumentKind::Spot => "Spot, long-only for carry with zero funding.",
            InstrumentKind::Oracle => "Public oracle quotes without an L2 order book.",
            InstrumentKind::Perpetual if basis => {
                "Historical settlements and public hourly candles."
            }
            InstrumentKind::Perpetual if carry => "Historical settlements available.",
            InstrumentKind::Perpetual => "Public discovery and L2 depth.",
        },
    }
}

pub fn venue_catalog() -> Vec<VenueCapability> {
    VENUES
        .into_iter()
        .map(|id| capability(build_adapter(id, "xyz").as_ref()))
        .collect()
}

pub struct VenueCatalogConfig {
    pub venues: Vec<GlobalVenueId>,
    pub hip3_dexs: Vec<String>,
    pub probe_rtt: bool,
    pub samples: usize,
}

impl Default for VenueCatalogConfig {
    fn default() -> Self {
        Self {
            venues: vec![],
            hip3_dexs: vec!["xyz".into()],
            probe_rtt: false,
            samples: 3,
        }
    }
}

#[derive(Serialize)]
pub struct VenueRtt {
    pub samples_requested: usize,
    pub samples_ok: usize,
    pub samples_err: usize,
    pub healthy: bool,
    pub last_quote_count: usize,
    pub min_ms: Option<f64>,
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub last_error: Option<String>,
}

impl VenueRtt {
    fn from_samples(
        requested: usize,
        mut durations: Vec<f64>,
        last_quote_count: usize,
        last_error: Option<String>,
    ) -> Self {
        durations.retain(|value| value.is_finite());
        durations.sort_by(f64::total_cmp);
        Self {
            samples_requested: requested,
            samples_ok: durations.len(),
            samples_err: requested - durations.len(),
            healthy: !durations.is_empty(),
            last_quote_count,
            min_ms: durations.first().copied(),
            p50_ms: nearest_rank(&durations, 50),
            p95_ms: nearest_rank(&durations, 95),
            max_ms: durations.last().copied(),
            last_error,
        }
    }
}

fn nearest_rank(sorted: &[f64], percentile: usize) -> Option<f64> {
    let rank = (sorted.len() * percentile).div_ceil(100);
    sorted.get(rank.checked_sub(1)?).copied()
}

fn probe(
    adapter: &dyn GlobalVenueAdapter,
    cfg: &Config,
    client: &PublicClient,
    samples: usize,
) -> VenueRtt {
    let mut durations = Vec::new();
    let mut count = 0;
    let mut error = None;
    for _ in 0..samples {
        let start = Instant::now();
        match adapter.fetch_snapshot(cfg, client) {
            Ok(snapshot) if !snapshot.quotes.is_empty() => {
                durations.push(start.elapsed().as_secs_f64() * 1000.);
                count = snapshot.quotes.len();
            }
            Ok(_) => error = Some("discovery returned no quotes".into()),
            Err(err) => error = Some(format!("{err:#}")),
        }
    }
    VenueRtt::from_samples(samples, durations, count, error)
}

#[derive(Serialize)]
pub struct VenueCatalogRow {
    pub venue: String,
    pub capability: VenueCapability,
    pub rtt: Option<VenueRtt>,
}

#[derive(Serialize)]
pub struct VenueCatalogSummary {
    pub total_venues: usize,
    pub historical_carry_venues: usize,
    pub historical_basis_carry_venues: usize,
    pub healthy_venues: Option<usize>,
}

#[derive(Serialize)]
pub struct VenueCatalogReport {
    pub orders_submitted: bool,
    pub probed: bool,
    pub report_dir: Option<PathBuf>,
    pub venues: Vec<VenueCatalogRow>,
    pub summary: VenueCatalogSummary,
}

pub fn run_venue_catalog(
    cfg: &Config,
    options: &VenueCatalogConfig,
    reports_dir: Option<&Path>,
) -> Result<VenueCatalogReport> {
    ensure!(
        (1..=10).contains(&options.samples),
        "--samples must be in 1..=10"
    );
    let scan = GlobalScanConfig {
        venues: if options.venues.is_empty() {
            VENUES.to_vec()
        } else {
            options.venues.clone()
        },
        hip3_dexs: options.hip3_dexs.clone(),
        ..GlobalScanConfig::default()
    };
    scan.validate(cfg)?;
    let destination = reports_dir
        .map(|p| resolve_output_dir(&cfg.repo_root, p, false))
        .transpose()?;
    let mut adapters = Vec::new();
    for id in scan.venues {
        if id == GlobalVenueId::HlHip3 {
            adapters.extend(scan.hip3_dexs.iter().map(|dex| build_adapter(id, dex)));
        } else {
            adapters.push(build_adapter(id, "xyz"));
        }
    }
    let rtts = if options.probe_rtt {
        let client = PublicClient::new()?;
        thread::scope(|scope| {
            let handles: Vec<_> = adapters
                .iter()
                .map(|adapter| {
                    let client = &client;
                    thread::Builder::new().spawn_scoped(scope, move || {
                        probe(adapter.as_ref(), cfg, client, options.samples)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    let rtt = match handle {
                        Ok(handle) => handle.join().unwrap_or_else(|_| {
                            VenueRtt::from_samples(
                                options.samples,
                                vec![],
                                0,
                                Some("discovery worker panicked".into()),
                            )
                        }),
                        Err(err) => VenueRtt::from_samples(
                            options.samples,
                            vec![],
                            0,
                            Some(format!("could not start discovery worker: {err}")),
                        ),
                    };
                    Some(rtt)
                })
                .collect::<Vec<_>>()
        })
    } else {
        adapters.iter().map(|_| None).collect()
    };
    let venues: Vec<_> = adapters
        .iter()
        .zip(rtts)
        .map(|(adapter, rtt)| VenueCatalogRow {
            venue: adapter.venue_name(),
            capability: capability(adapter.as_ref()),
            rtt,
        })
        .collect();
    let summary = VenueCatalogSummary {
        total_venues: venues.len(),
        historical_carry_venues: venues
            .iter()
            .filter(|r| r.capability.supports_historical_carry)
            .count(),
        historical_basis_carry_venues: venues
            .iter()
            .filter(|r| r.capability.supports_historical_basis_carry)
            .count(),
        healthy_venues: options.probe_rtt.then(|| {
            venues
                .iter()
                .filter(|r| r.rtt.as_ref().is_some_and(|rtt| rtt.healthy))
                .count()
        }),
    };
    let mut report = VenueCatalogReport {
        orders_submitted: false,
        probed: options.probe_rtt,
        report_dir: None,
        venues,
        summary,
    };
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        fs::write(
            dir.join("global_venues.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_venues.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl VenueCatalogReport {
    fn markdown(&self) -> Result<String> {
        let mut out = String::from("# Global venue catalog\n\n");
        writeln!(
            out,
            "{} venues, {} historical carry, {} historical basis carry.",
            self.summary.total_venues,
            self.summary.historical_carry_venues,
            self.summary.historical_basis_carry_venues
        )?;
        if let Some(healthy) = self.summary.healthy_venues {
            writeln!(
                out,
                "Healthy discovery: {healthy}/{}.",
                self.summary.total_venues
            )?;
        }
        out.push_str("\n| Venue | Kind | L2 | Historical carry | Historical basis | Baseline taker bps | Notes |\n|---|---|---|---|---|---:|---|\n");
        for row in &self.venues {
            let c = &row.capability;
            writeln!(
                out,
                "| {} | {:?} | {} | {} | {} | {} | {} |",
                row.venue,
                c.venue_kind,
                c.supports_live_l2,
                c.supports_historical_carry,
                c.supports_historical_basis_carry,
                c.default_taker_fee_bps,
                c.notes
            )?;
        }
        if self.probed {
            out.push_str("\n## Public discovery RTT\n\n| Venue | OK / requested | Quotes | Min ms | P50 ms | P95 ms | Max ms | Last error |\n|---|---:|---:|---:|---:|---:|---:|---|\n");
            let ms = |v: Option<f64>| v.map_or_else(|| "—".into(), |v| format!("{v:.2}"));
            for row in &self.venues {
                if let Some(r) = &row.rtt {
                    let error = r
                        .last_error
                        .as_deref()
                        .unwrap_or("—")
                        .replace('|', "\\|")
                        .replace(['\r', '\n'], " ");
                    writeln!(
                        out,
                        "| {} | {} / {} | {} | {} | {} | {} | {} | {} |",
                        row.venue,
                        r.samples_ok,
                        r.samples_requested,
                        r.last_quote_count,
                        ms(r.min_ms),
                        ms(r.p50_ms),
                        ms(r.p95_ms),
                        ms(r.max_ms),
                        error
                    )?;
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_catalog_matches_registries_and_validates_samples() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let options = VenueCatalogConfig::default();
        let report = run_venue_catalog(&cfg, &options, None)?;
        assert!(!report.probed && !report.orders_submitted);
        assert_eq!(report.summary.total_venues, VENUES.len());
        assert_eq!(
            report.summary.historical_carry_venues,
            SUPPORTED_CARRY_VENUES.len()
        );
        assert_eq!(
            report.summary.historical_basis_carry_venues,
            SUPPORTED_BASIS_CARRY_VENUES.len()
        );
        assert_eq!(report.summary.healthy_venues, None);
        assert!(report.venues.iter().all(|r| r.rtt.is_none()));
        for c in venue_catalog() {
            assert!(c.default_taker_fee_bps.is_finite() && c.default_taker_fee_bps >= 0.);
            assert_eq!(c.supports_live_l2, c.venue_id != "ostium");
            if c.venue_id == "lighter" {
                assert_eq!(c.default_taker_fee_bps, 0.);
            }
        }
        for samples in [0, 11] {
            assert!(run_venue_catalog(
                &cfg,
                &VenueCatalogConfig {
                    samples,
                    ..VenueCatalogConfig::default()
                },
                None
            )
            .is_err());
        }
        Ok(())
    }

    #[test]
    fn nearest_rank_uses_sorted_valid_samples_and_tracks_errors() {
        let one = VenueRtt::from_samples(1, vec![12.], 5, None);
        assert_eq!(
            (one.min_ms, one.p50_ms, one.p95_ms, one.max_ms),
            (Some(12.), Some(12.), Some(12.), Some(12.))
        );
        let three =
            VenueRtt::from_samples(4, vec![30., 10., 20., f64::NAN], 7, Some("upstream".into()));
        assert_eq!((three.samples_ok, three.samples_err), (3, 1));
        assert_eq!(
            (three.min_ms, three.p50_ms, three.p95_ms, three.max_ms),
            (Some(10.), Some(20.), Some(30.), Some(30.))
        );
        assert!(three.healthy);
        let failed = VenueRtt::from_samples(3, vec![], 0, Some("timeout".into()));
        assert!(!failed.healthy);
        assert_eq!((failed.p50_ms, failed.p95_ms), (None, None));
    }
}
