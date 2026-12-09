//! Batch settled-funding carry evaluation and reusable archive bundles.
use super::carry::{
    evaluate_carry, venue_fee, CarryArchive, CarryEvalConfig, CarryReport, CarryRequest,
    FundingClient, FundingPoint,
};
use super::model::is_spot_venue;
use crate::{
    download::report_directory, http::PublicClient, paper::runtime::csv_row,
    venues::paths::resolve_output_dir, Config,
};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct CarryMatrixConfig {
    pub assets: Vec<String>,
    pub long_venues: Vec<String>,
    pub short_venues: Vec<String>,
    pub hip3_dex: String,
    pub days: u32,
    pub eval: CarryEvalConfig,
    pub export_csv: bool,
}

impl Default for CarryMatrixConfig {
    fn default() -> Self {
        Self {
            assets: vec![],
            long_venues: vec![],
            short_venues: vec![],
            hip3_dex: "xyz".into(),
            days: 30,
            eval: CarryEvalConfig::default(),
            export_csv: false,
        }
    }
}

#[derive(Serialize)]
pub struct CarryMatrixRow {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub actual_span_days: f64,
    pub long_settlements: usize,
    pub short_settlements: usize,
    pub round_trip_cost_bps: f64,
    pub gross_funding_usd: f64,
    pub net_carry_usd: f64,
    pub gross_apr_pct: f64,
    pub net_apr_pct: f64,
    pub max_carry_drawdown_bps: f64,
    pub first_breakeven_hours: Option<f64>,
    pub positive_days: usize,
    pub total_days: usize,
}

impl From<CarryReport> for CarryMatrixRow {
    fn from(r: CarryReport) -> Self {
        Self {
            canonical_asset: r.canonical_asset,
            long_venue: r.long_venue,
            short_venue: r.short_venue,
            long_symbol: r.long_symbol,
            short_symbol: r.short_symbol,
            actual_span_days: r.actual_span_days,
            long_settlements: r.daily_breakdown.iter().map(|d| d.long_settlements).sum(),
            short_settlements: r.daily_breakdown.iter().map(|d| d.short_settlements).sum(),
            round_trip_cost_bps: r.round_trip_cost_bps,
            gross_funding_usd: r.gross_funding_usd,
            net_carry_usd: r.net_carry_usd,
            gross_apr_pct: r.gross_apr_pct,
            net_apr_pct: r.net_apr_pct,
            max_carry_drawdown_bps: r.max_carry_drawdown_bps,
            first_breakeven_hours: r.first_breakeven_hours,
            positive_days: r.positive_days,
            total_days: r.total_days,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CarryMatrixSkipped {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub reason: String,
}

#[derive(Serialize)]
pub struct CarryMatrixReport {
    pub report_dir: Option<PathBuf>,
    pub orders_submitted: bool,
    pub days: u32,
    pub notional_usd: f64,
    pub extra_slip_bps: f64,
    pub evaluated_count: usize,
    pub skipped_count: usize,
    pub positive_net_count: usize,
    pub rows: Vec<CarryMatrixRow>,
    pub skipped: Vec<CarryMatrixSkipped>,
    pub csv_path: Option<PathBuf>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct CarryMatrixBundle {
    pub archives: Vec<CarryArchive>,
    #[serde(default)]
    pub skipped: Vec<CarryMatrixSkipped>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ArchiveFile {
    Bundle(CarryMatrixBundle),
    Series(Vec<CarryArchive>),
}

pub fn load_archive_bundle(path: &Path) -> Result<CarryMatrixBundle> {
    let parsed: ArchiveFile = serde_json::from_slice(
        &fs::read(path).with_context(|| format!("read {}", path.display()))?,
    )?;
    Ok(match parsed {
        ArchiveFile::Bundle(bundle) => bundle,
        ArchiveFile::Series(archives) => CarryMatrixBundle {
            archives,
            skipped: Vec::new(),
        },
    })
}

fn skipped(a: &CarryArchive, reason: String) -> CarryMatrixSkipped {
    CarryMatrixSkipped {
        canonical_asset: a.canonical_asset.clone(),
        long_venue: a.long_venue.clone(),
        short_venue: a.short_venue.clone(),
        reason,
    }
}

pub fn evaluate_carry_matrix(
    archives: &[CarryArchive],
    eval: &CarryEvalConfig,
) -> Result<CarryMatrixReport> {
    evaluate(archives, Vec::new(), eval)
}

fn evaluate(
    archives: &[CarryArchive],
    mut skipped_rows: Vec<CarryMatrixSkipped>,
    eval: &CarryEvalConfig,
) -> Result<CarryMatrixReport> {
    eval.validate()?;
    let days = archives.first().map_or(0, |a| a.days);
    ensure!(
        archives.iter().all(|a| a.days == days),
        "matrix archives must have the same days value"
    );
    let mut rows = Vec::new();
    for a in archives {
        match evaluate_carry(a, eval) {
            Ok(report) => rows.push(CarryMatrixRow::from(report)),
            Err(err) => skipped_rows.push(skipped(a, format!("{err:#}"))),
        }
    }
    ensure!(
        !rows.is_empty(),
        "zero valid carry pairs{}",
        skipped_rows.first().map_or_else(String::new, |s| format!(
            " ({} {} → {}: {})",
            s.canonical_asset, s.long_venue, s.short_venue, s.reason
        ))
    );
    rows.sort_by(|a, b| {
        b.net_apr_pct
            .total_cmp(&a.net_apr_pct)
            .then_with(|| b.net_carry_usd.total_cmp(&a.net_carry_usd))
            .then_with(|| {
                (&a.canonical_asset, &a.long_venue, &a.short_venue).cmp(&(
                    &b.canonical_asset,
                    &b.long_venue,
                    &b.short_venue,
                ))
            })
    });
    skipped_rows.sort_by(|a, b| {
        (&a.canonical_asset, &a.long_venue, &a.short_venue, &a.reason).cmp(&(
            &b.canonical_asset,
            &b.long_venue,
            &b.short_venue,
            &b.reason,
        ))
    });
    Ok(CarryMatrixReport {
        report_dir: None,
        orders_submitted: false,
        days,
        notional_usd: eval.notional_usd,
        extra_slip_bps: eval.extra_slip_bps,
        evaluated_count: rows.len(),
        skipped_count: skipped_rows.len(),
        positive_net_count: rows.iter().filter(|r| r.net_carry_usd > 0.).count(),
        rows,
        skipped: skipped_rows,
        csv_path: None,
    })
}

fn plan(cfg: &Config, options: &CarryMatrixConfig, end_ms: i64) -> Result<Vec<CarryArchive>> {
    let normalize_venues = |venues: &[String]| {
        venues
            .iter()
            .map(|v| v.trim().to_ascii_lowercase())
            .collect::<BTreeSet<_>>()
    };
    let longs = normalize_venues(&options.long_venues);
    let shorts = normalize_venues(&options.short_venues);
    let assets: BTreeSet<_> = options
        .assets
        .iter()
        .map(|a| a.trim().to_ascii_uppercase())
        .collect();
    ensure!(
        !assets.is_empty() && !longs.is_empty() && !shorts.is_empty(),
        "asset, long-venue and short-venue are required"
    );
    for venue in longs.iter().chain(&shorts) {
        venue_fee(venue)?;
    }
    for venue in &shorts {
        ensure!(!is_spot_venue(venue), "{venue} cannot be shorted");
    }
    let mut pairs = Vec::new();
    for asset in assets {
        for long in &longs {
            for short in shorts.iter().filter(|short| *short != long) {
                pairs.push(
                    CarryRequest {
                        asset: asset.clone(),
                        long_venue: long.clone(),
                        short_venue: short.clone(),
                        hip3_dex: options.hip3_dex.clone(),
                        long_symbol: None,
                        short_symbol: None,
                        days: options.days,
                    }
                    .prepare(cfg, end_ms)?,
                );
            }
        }
    }
    ensure!(
        !pairs.is_empty(),
        "matrix requires at least one pair with different venues"
    );
    Ok(pairs)
}

fn spot_listings(doc: &Value) -> Result<BTreeSet<String>> {
    ensure!(doc["success"] == true, "Ondo market discovery failed");
    Ok(doc["result"]["spot"]["tradingPairs"]
        .as_array()
        .context("missing Ondo Spot market list")?
        .iter()
        .filter(|r| r["disabled"] != true && r["tradingState"] == "TRADING")
        .filter_map(|r| r["market"].as_str().map(str::to_owned))
        .collect())
}

fn collect_series(
    pairs: Vec<CarryArchive>,
    mut fetch: impl FnMut(&str, &str, i64, i64) -> Result<Vec<FundingPoint>>,
) -> CarryMatrixBundle {
    let mut cache = BTreeMap::<(String, String), Result<Vec<FundingPoint>, String>>::new();
    let mut bundle = CarryMatrixBundle::default();
    for mut a in pairs {
        let mut errors = Vec::new();
        for (venue, symbol, points) in [
            (&a.long_venue, &a.long_symbol, &mut a.long_funding),
            (&a.short_venue, &a.short_symbol, &mut a.short_funding),
        ] {
            let result = cache
                .entry((venue.clone(), a.canonical_asset.clone()))
                .or_insert_with(|| {
                    fetch(venue, symbol, a.start_ms, a.end_ms)
                        .and_then(|events| {
                            ensure!(
                                is_spot_venue(venue)
                                    || events
                                        .iter()
                                        .any(|e| (a.start_ms..a.end_ms).contains(&e.ts_ms)),
                                "no settled funding events in the selected window"
                            );
                            Ok(events)
                        })
                        .map_err(|err| format!("{venue} {symbol}: {err:#}"))
                });
            match result {
                Ok(events) => points.clone_from(events),
                Err(err) => errors.push(err.as_str().to_owned()),
            }
        }
        if errors.is_empty() {
            bundle.archives.push(a);
        } else {
            bundle.skipped.push(skipped(&a, errors.join("; ")));
        }
    }
    bundle
}

pub fn run_carry_matrix(
    cfg: &Config,
    options: &CarryMatrixConfig,
    archive_file: Option<&Path>,
    reports_dir: Option<&Path>,
) -> Result<CarryMatrixReport> {
    options.eval.validate()?;
    ensure!(
        !options.export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|dir| resolve_output_dir(&cfg.repo_root, dir, false))
        .transpose()?;
    let bundle = if let Some(path) = archive_file {
        let bundle = load_archive_bundle(path)?;
        for archive in &bundle.archives {
            archive.validate_blacklist(cfg)?;
        }
        bundle
    } else {
        let pairs = plan(cfg, options, Utc::now().timestamp_millis())?;
        let client = PublicClient::new()?;
        let funding = FundingClient::new(&client);
        let spot = pairs.iter().any(|a| a.long_venue == "ondo_spot").then(|| {
            client
                .get_json(
                    "https://api.ondoperps.xyz/v1/markets",
                    Duration::from_secs(15),
                )
                .and_then(|doc| spot_listings(&doc))
        });
        let mut crypto_spot = BTreeMap::new();
        collect_series(pairs, |venue, symbol, start, end| {
            if venue == "ondo_spot" {
                let listed = spot
                    .as_ref()
                    .context("missing Ondo Spot market list")?
                    .as_ref()
                    .map_err(|err| anyhow::anyhow!("{err:#}"))?;
                ensure!(listed.contains(symbol), "not listed on ondo_spot");
                Ok(Vec::new())
            } else if is_spot_venue(venue) {
                let listed = crypto_spot
                    .entry(venue.to_owned())
                    .or_insert_with(|| {
                        let id = super::venues::VENUES
                            .iter()
                            .copied()
                            .find(|id| id.as_str() == venue)
                            .context("missing spot venue adapter")?;
                        let snapshot =
                            super::venues::build_adapter(id, "").fetch_snapshot(cfg, &client)?;
                        Ok::<BTreeSet<String>, anyhow::Error>(
                            snapshot.quotes.into_iter().map(|q| q.raw_symbol).collect(),
                        )
                    })
                    .as_ref()
                    .map_err(|err| anyhow::anyhow!("{err:#}"))?;
                ensure!(
                    listed.contains(symbol),
                    "not listed or no valid spot quote on {venue}"
                );
                Ok(Vec::new())
            } else {
                funding.fetch(venue, symbol, start, end)
            }
        })
    };
    let mut report = evaluate(&bundle.archives, bundle.skipped.clone(), &options.eval)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        if options.export_csv {
            let path = dir.join("global_carry_matrix.csv");
            fs::write(&path, report.csv()?)?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_carry_matrix.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_carry_matrix.md"), report.markdown()?)?;
        fs::write(
            dir.join("global_carry_matrix_archives.json"),
            serde_json::to_vec_pretty(&bundle)?,
        )?;
    }
    Ok(report)
}

impl CarryMatrixReport {
    fn csv(&self) -> Result<String> {
        let columns = [
            "canonical_asset",
            "long_venue",
            "short_venue",
            "long_symbol",
            "short_symbol",
            "actual_span_days",
            "long_settlements",
            "short_settlements",
            "round_trip_cost_bps",
            "gross_funding_usd",
            "net_carry_usd",
            "gross_apr_pct",
            "net_apr_pct",
            "max_carry_drawdown_bps",
            "first_breakeven_hours",
            "positive_days",
            "total_days",
        ];
        let mut out = csv_row(columns.map(str::to_owned));
        out.push_str("\r\n");
        for row in &self.rows {
            let value = serde_json::to_value(row)?;
            out.push_str(&csv_row(columns.iter().map(|&column| {
                match &value[column] {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                }
            })));
            out.push_str("\r\n");
        }
        Ok(out)
    }

    fn markdown(&self) -> Result<String> {
        let mut out = String::from("# Global historical carry matrix\n\n## Realized Carry Matrix Leaderboard\n\nSettled funding after costs. APR excludes price-basis MTM.\n\n| Asset | Long | Short | Days | Settlements L/S | Cost bps | Gross USD | Net USD | Net APR % | DD bps |\n|---|---|---|---:|---:|---:|---:|---:|---:|---:|\n");
        for row in &self.rows {
            writeln!(
                out,
                "| {} | {} | {} | {:.2} | {}/{} | {:.2} | {:.4} | {:.4} | {:.4} | {:.4} |",
                row.canonical_asset,
                row.long_venue,
                row.short_venue,
                row.actual_span_days,
                row.long_settlements,
                row.short_settlements,
                row.round_trip_cost_bps,
                row.gross_funding_usd,
                row.net_carry_usd,
                row.net_apr_pct,
                row.max_carry_drawdown_bps
            )?;
        }
        if !self.skipped.is_empty() {
            out.push_str(
                "\n## Skipped Pairs\n\n| Asset | Long | Short | Reason |\n|---|---|---|---|\n",
            );
            for row in &self.skipped {
                let cells = [
                    &row.canonical_asset,
                    &row.long_venue,
                    &row.short_venue,
                    &row.reason,
                ]
                .map(|s| s.replace('|', "\\|").replace(['\r', '\n'], " "));
                writeln!(
                    out,
                    "| {} | {} | {} | {} |",
                    cells[0], cells[1], cells[2], cells[3]
                )?;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_every_supported_spot_short_before_fetching() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        for spot in [
            "binance_spot",
            "okx_spot",
            "bybit_spot",
            "gate_spot",
            "bitget_spot",
            "kucoin_spot",
            "coinbase_spot",
            "mexc_spot",
            "bitfinex_spot",
            "kraken_spot",
        ] {
            let request = CarryMatrixConfig {
                assets: vec!["BTC".into()],
                long_venues: vec!["extended_perp".into()],
                short_venues: vec![spot.into()],
                ..CarryMatrixConfig::default()
            };
            assert!(plan(&cfg, &request, 0).is_err());
        }
        Ok(())
    }

    #[test]
    fn matrix_deduplicates_fetches_and_ranks_with_stable_ties() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let options = CarryMatrixConfig {
            assets: vec![" nvda ".into(), "NVDA".into(), "BTC".into()],
            long_venues: vec!["ONDO_SPOT".into(), "aster".into()],
            short_venues: vec!["aster".into(), "bitget_perp".into()],
            ..CarryMatrixConfig::default()
        };
        let pairs = plan(&cfg, &options, 0)?;
        assert_eq!(pairs.len(), 6);
        let listed = spot_listings(&json!({"success":true,"result":{"spot":{"tradingPairs":[
            {"market":"NVDA-USDC","tradingState":"TRADING"},
            {"market":"BTC-USDC","tradingState":"TRADING","disabled":true}
        ]}}}))?;
        let mut seen = BTreeSet::new();
        let bundle = collect_series(pairs, |venue, symbol, start, _| {
            assert!(seen.insert((venue.to_owned(), symbol.to_owned())));
            if venue == "ondo_spot" {
                ensure!(listed.contains(symbol), "not listed on ondo_spot");
                Ok(vec![])
            } else {
                let rate = if venue == "aster" { 0.003 } else { 0.0034 };
                Ok(vec![FundingPoint { ts_ms: start, rate }])
            }
        });
        assert_eq!(seen.len(), 6);
        assert_eq!(bundle.skipped.len(), 2);
        assert!(bundle
            .skipped
            .iter()
            .all(|s| s.canonical_asset == "BTC" && s.reason.contains("not listed on ondo_spot")));
        let restored: CarryMatrixBundle = serde_json::from_slice(&serde_json::to_vec(&bundle)?)?;
        let report = evaluate_carry_matrix(&restored.archives, &options.eval)?;
        assert_eq!(report.rows.len(), 4);
        assert_eq!(report.rows[0].short_venue, "aster");
        assert_eq!(report.rows[1].short_venue, "bitget_perp");
        assert_eq!(report.rows[2].canonical_asset, "BTC");
        assert_eq!(report.rows[3].canonical_asset, "NVDA");
        let csv = report.csv()?;
        assert!(csv.starts_with("canonical_asset,long_venue,short_venue,"));
        assert_eq!(csv.lines().count(), 5);
        assert_eq!(report.csv_path, None);
        Ok(())
    }
}
