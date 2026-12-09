//! Comparative historical basis and funding accounting on a shared archive window.
use super::{
    basis_carry::{
        evaluate_basis_carry, fetch_leg_history, BasisCarryArchive, BasisCarryReport, CandlePoint,
        SUPPORTED_BASIS_CARRY_VENUES,
    },
    carry::{CarryArchive, CarryEvalConfig, CarryRequest, FundingClient, FundingPoint},
};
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
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
pub struct BasisMatrixRequest {
    pub assets: Vec<String>,
    pub long_venues: Vec<String>,
    pub short_venues: Vec<String>,
    pub days: i64,
    pub hip3_dex: String,
}

#[derive(Default, Serialize, Deserialize)]
pub struct BasisMatrixArchiveBundle {
    pub archives: Vec<BasisCarryArchive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<(i64, i64, u32)>,
    #[serde(default)]
    pub skipped: Vec<BasisMatrixSkipped>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BasisMatrixSkipped {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub reason: String,
}

#[derive(Serialize)]
pub struct BasisMatrixRow {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub aligned_bars: usize,
    pub coverage_pct: f64,
    pub basis_std_bps: f64,
    pub entry_basis_bps: f64,
    pub exit_basis_bps: f64,
    pub funding_gross_usd: f64,
    pub basis_pnl_usd: f64,
    pub round_trip_cost_usd: f64,
    pub funding_net_apr_pct: f64,
    pub combined_net_usd: f64,
    pub combined_net_apr_pct: f64,
    pub funding_max_dd_bps: f64,
    pub combined_max_dd_bps: f64,
    pub combined_calmar_ratio: Option<f64>,
}

impl From<BasisCarryReport> for BasisMatrixRow {
    fn from(r: BasisCarryReport) -> Self {
        let calmar = (r.combined_max_dd_bps.is_finite() && r.combined_max_dd_bps > 1e-9)
            .then(|| r.combined_net_apr_pct / (r.combined_max_dd_bps / 100.))
            .filter(|v| v.is_finite());
        Self {
            canonical_asset: r.canonical_asset,
            long_venue: r.long_venue,
            short_venue: r.short_venue,
            long_symbol: r.long_symbol,
            short_symbol: r.short_symbol,
            aligned_bars: r.aligned_bars,
            coverage_pct: r.coverage_pct,
            basis_std_bps: r.basis_std_bps,
            entry_basis_bps: r.entry_basis_bps.unwrap_or_default(),
            exit_basis_bps: r.exit_basis_bps,
            funding_gross_usd: r.funding_gross_usd,
            basis_pnl_usd: r.basis_pnl_usd,
            round_trip_cost_usd: r.round_trip_cost_usd,
            funding_net_apr_pct: r.funding_net_apr_pct,
            combined_net_usd: r.combined_net_usd,
            combined_net_apr_pct: r.combined_net_apr_pct,
            funding_max_dd_bps: r.funding_max_dd_bps,
            combined_max_dd_bps: r.combined_max_dd_bps,
            combined_calmar_ratio: calmar,
        }
    }
}

#[derive(Serialize)]
pub struct BasisMatrixReport {
    pub report_dir: Option<PathBuf>,
    pub archive_path: Option<PathBuf>,
    pub csv_path: Option<PathBuf>,
    pub orders_submitted: bool,
    pub start_ms: i64,
    pub end_ms: i64,
    pub days: u32,
    pub notional_usd: f64,
    pub extra_slip_bps: f64,
    pub valid_pairs: usize,
    pub positive_combined_pairs: usize,
    pub skipped_pairs: usize,
    pub rows: Vec<BasisMatrixRow>,
    pub skipped: Vec<BasisMatrixSkipped>,
    pub return_scope: &'static str,
}

impl BasisMatrixSkipped {
    fn pair(a: &CarryArchive, reason: String) -> Self {
        Self {
            canonical_asset: a.canonical_asset.clone(),
            long_venue: a.long_venue.clone(),
            short_venue: a.short_venue.clone(),
            reason,
        }
    }
}

fn banned(config: &Config, symbol: &str) -> bool {
    crate::universe::is_banned(symbol, None, None)
        || crate::universe::is_banned_from_cfg(symbol, config)
}

fn plan(config: &Config, r: &BasisMatrixRequest, end: i64) -> Result<Vec<CarryArchive>> {
    ensure!((1..=90).contains(&r.days), "days must be in 1..=90");
    let normalize = |venues: &[String]| {
        venues
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect::<BTreeSet<_>>()
    };
    let longs = normalize(&r.long_venues);
    let shorts = normalize(&r.short_venues);
    let assets: BTreeSet<_> = r
        .assets
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .collect();
    ensure!(
        !assets.is_empty() && !longs.is_empty() && !shorts.is_empty(),
        "asset, long-venue and short-venue are required"
    );
    for venue in longs.iter().chain(&shorts) {
        ensure!(
            SUPPORTED_BASIS_CARRY_VENUES.contains(&venue.as_str()),
            "unsupported public hourly candle venue {venue}"
        );
    }
    for venue in &shorts {
        ensure!(
            !super::model::is_spot_venue(venue),
            "{venue} cannot be shorted"
        );
    }
    let mut pairs = Vec::new();
    for asset in assets {
        ensure!(
            !asset.is_empty()
                && asset
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "invalid asset"
        );
        ensure!(!banned(config, &asset), "blacklisted asset {asset}");
        for long in &longs {
            for short in shorts.iter().filter(|short| *short != long) {
                pairs.push(
                    CarryRequest {
                        asset: asset.clone(),
                        long_venue: long.clone(),
                        short_venue: short.clone(),
                        days: r.days as u32,
                        hip3_dex: r.hip3_dex.clone(),
                        long_symbol: None,
                        short_symbol: None,
                    }
                    .prepare(config, end)?,
                );
            }
        }
    }
    ensure!(
        !pairs.is_empty(),
        "matrix requires at least one pair with distinct venues"
    );
    Ok(pairs)
}

type History = (Vec<CandlePoint>, Vec<FundingPoint>);

fn collect(
    pairs: Vec<CarryArchive>,
    mut fetch: impl FnMut(&str, &str, i64, i64) -> Result<History>,
) -> BasisMatrixArchiveBundle {
    let mut cache = BTreeMap::<(String, String), Result<History, String>>::new();
    let mut bundle = BasisMatrixArchiveBundle {
        window: pairs.first().map(|a| (a.start_ms, a.end_ms, a.days)),
        ..BasisMatrixArchiveBundle::default()
    };
    for mut carry in pairs {
        let mut legs = Vec::new();
        let mut failures = Vec::new();
        for (venue, symbol) in [
            (&carry.long_venue, &carry.long_symbol),
            (&carry.short_venue, &carry.short_symbol),
        ] {
            match cache
                .entry((venue.clone(), symbol.clone()))
                .or_insert_with(|| {
                    fetch(venue, symbol, carry.start_ms, carry.end_ms)
                        .map_err(|err| format!("{venue} {symbol}: {err:#}"))
                }) {
                Ok(history) => legs.push(history.clone()),
                Err(err) => failures.push(err.clone()),
            }
        }
        if !failures.is_empty() {
            bundle
                .skipped
                .push(BasisMatrixSkipped::pair(&carry, failures.join("; ")));
        } else if let [long, short] = legs.as_mut_slice() {
            let (long_candles, long_funding) = std::mem::take(long);
            let (short_candles, short_funding) = std::mem::take(short);
            carry.long_funding = long_funding;
            carry.short_funding = short_funding;
            bundle.archives.push(BasisCarryArchive {
                carry,
                long_candles,
                short_candles,
            });
        }
    }
    bundle
}

pub fn evaluate_basis_matrix(
    config: &Config,
    bundle: &BasisMatrixArchiveBundle,
    eval: &CarryEvalConfig,
) -> Result<BasisMatrixReport> {
    eval.validate()?;
    let mut skipped = bundle.skipped.clone();
    for row in &skipped {
        ensure!(
            !banned(config, &row.canonical_asset),
            "blacklisted asset {}",
            row.canonical_asset
        );
    }
    let w = bundle
        .window
        .or_else(|| {
            bundle
                .archives
                .first()
                .map(|a| (a.carry.start_ms, a.carry.end_ms, a.carry.days))
        })
        .context("basis matrix archive bundle has no window")?;
    ensure!(
        w.0 < w.1 && (1..=90).contains(&w.2),
        "invalid basis matrix window"
    );
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for a in &bundle.archives {
        let c = &a.carry;
        for symbol in [&c.canonical_asset, &c.long_symbol, &c.short_symbol] {
            ensure!(!banned(config, symbol), "blacklisted carry symbol {symbol}");
        }
        ensure!(
            (c.start_ms, c.end_ms, c.days) == w,
            "basis matrix archives must share a window"
        );
        ensure!(
            seen.insert((
                c.canonical_asset.to_ascii_uppercase(),
                &c.long_venue,
                &c.short_venue
            )),
            "duplicate basis matrix pair"
        );
        match evaluate_basis_carry(a, eval) {
            Ok(r) => rows.push(BasisMatrixRow::from(r)),
            Err(err) => skipped.push(BasisMatrixSkipped::pair(c, format!("{err:#}"))),
        }
    }
    rows.sort_by(|a, b| {
        b.combined_net_apr_pct
            .total_cmp(&a.combined_net_apr_pct)
            .then_with(|| a.combined_max_dd_bps.total_cmp(&b.combined_max_dd_bps))
            .then_with(|| {
                (&a.canonical_asset, &a.long_venue, &a.short_venue).cmp(&(
                    &b.canonical_asset,
                    &b.long_venue,
                    &b.short_venue,
                ))
            })
    });
    skipped.sort_by(|a, b| {
        (&a.canonical_asset, &a.long_venue, &a.short_venue, &a.reason).cmp(&(
            &b.canonical_asset,
            &b.long_venue,
            &b.short_venue,
            &b.reason,
        ))
    });
    Ok(BasisMatrixReport{report_dir:None,archive_path:None,csv_path:None,orders_submitted:false,
        start_ms:w.0,end_ms:w.1,days:w.2,notional_usd:eval.notional_usd,extra_slip_bps:eval.extra_slip_bps,
        valid_pairs:rows.len(),positive_combined_pairs:rows.iter().filter(|r|r.combined_net_usd>0.).count(),
        skipped_pairs:skipped.len(),rows,skipped,return_scope:"Historical combined hourly close basis MTM and settled funding. APR uses each pair's aligned held window. Excludes intrabar risk and borrow costs."})
}

pub enum BasisMatrixSource<'a> {
    Live(&'a BasisMatrixRequest),
    Archive(&'a Path),
}

pub fn run_basis_matrix(
    config: &Config,
    source: BasisMatrixSource<'_>,
    eval: &CarryEvalConfig,
    reports_dir: Option<&Path>,
    export_csv: bool,
) -> Result<BasisMatrixReport> {
    eval.validate()?;
    ensure!(
        !export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let bundle = match source {
        BasisMatrixSource::Archive(path) => serde_json::from_slice(
            &fs::read(path).with_context(|| format!("read {}", path.display()))?,
        )?,
        BasisMatrixSource::Live(request) => {
            let pairs = plan(config, request, Utc::now().timestamp_millis())?;
            let client = PublicClient::new()?;
            let funding = FundingClient::new(&client);
            collect(pairs, |venue, symbol, start, end| {
                fetch_leg_history(&client, &funding, venue, symbol, start, end)
            })
        }
    };
    let mut report = evaluate_basis_matrix(config, &bundle, eval)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        let archive = dir.join("global_basis_matrix_archives.json");
        fs::write(&archive, serde_json::to_vec_pretty(&bundle)?)?;
        report.archive_path = Some(archive);
        report.report_dir = Some(dir.clone());
        if export_csv {
            let path = dir.join("global_basis_matrix.csv");
            fs::write(&path, report.csv()?)?;
            report.csv_path = Some(path);
        }
        fs::write(
            dir.join("global_basis_matrix.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_basis_matrix.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl BasisMatrixReport {
    fn csv(&self) -> Result<String> {
        let headers = [
            "canonical_asset",
            "long_venue",
            "short_venue",
            "long_symbol",
            "short_symbol",
            "aligned_bars",
            "coverage_pct",
            "basis_std_bps",
            "entry_basis_bps",
            "exit_basis_bps",
            "funding_gross_usd",
            "basis_pnl_usd",
            "round_trip_cost_usd",
            "funding_net_apr_pct",
            "combined_net_usd",
            "combined_net_apr_pct",
            "funding_max_dd_bps",
            "combined_max_dd_bps",
            "combined_calmar_ratio",
        ];
        let mut out = csv_row(headers.map(str::to_owned));
        out.push_str("\r\n");
        for row in &self.rows {
            let value = serde_json::to_value(row)?;
            out.push_str(&csv_row(headers.iter().map(|k| match &value[k] {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                v => v.to_string(),
            })));
            out.push_str("\r\n");
        }
        Ok(out)
    }

    fn markdown(&self) -> Result<String> {
        let mut out=format!("# Global basis matrix\n\n{}\n\n{} evaluated, {} positive and {} skipped.\n\n| Asset | Long | Short | Hourly bars | Coverage % | Combined net USD | APR % | Drawdown bps | Calmar |\n|---|---|---|---:|---:|---:|---:|---:|---:|\n",self.return_scope,self.valid_pairs,self.positive_combined_pairs,self.skipped_pairs);
        for r in &self.rows {
            let calmar = r
                .combined_calmar_ratio
                .map_or_else(|| "—".into(), |v| format!("{v:.4}"));
            writeln!(
                out,
                "| {} | {} | {} | {} | {:.2} | {:.6} | {:.6} | {:.6} | {calmar} |",
                r.canonical_asset,
                r.long_venue,
                r.short_venue,
                r.aligned_bars,
                r.coverage_pct,
                r.combined_net_usd,
                r.combined_net_apr_pct,
                r.combined_max_dd_bps
            )?;
        }
        if !self.skipped.is_empty() {
            out.push_str(
                "\n## Skipped Pairs\n\n| Asset | Long | Short | Reason |\n|---|---|---|---|\n",
            );
            for r in &self.skipped {
                let [a, l, s, reason] =
                    [&r.canonical_asset, &r.long_venue, &r.short_venue, &r.reason]
                        .map(|v| v.replace('|', "\\|").replace(['\r', '\n'], " "));
                writeln!(out, "| {a} | {l} | {s} | {reason} |")?;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeutil::{DAY_MS, HOUR_MS};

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
        ] {
            let request = BasisMatrixRequest {
                assets: vec!["BTC".into()],
                long_venues: vec!["extended_perp".into()],
                short_venues: vec![spot.into()],
                days: 1,
                hip3_dex: "xyz".into(),
            };
            assert!(plan(&cfg, &request, 0).is_err());
        }
        Ok(())
    }

    #[test]
    fn ranking_calmar_skips_and_cache_replay() -> Result<()> {
        let config = crate::config::load_config(None)?;
        let request = BasisMatrixRequest {
            assets: vec!["BTC".into(), "BTC".into()],
            long_venues: vec!["hl_perp".into(), "binance_perp".into()],
            short_venues: vec!["binance_perp".into(), "aster".into(), "lighter".into()],
            days: 1,
            hip3_dex: "xyz".into(),
        };
        let pairs = plan(&config, &request, DAY_MS)?;
        assert_eq!(pairs.len(), 5);
        let mut calls = BTreeSet::new();
        let bundle = collect(pairs, |venue, symbol, _, _| {
            assert!(calls.insert((venue.to_owned(), symbol.to_owned())));
            ensure!(venue != "lighter", "not listed");
            let closes = if venue == "binance_perp" {
                [101., 105., 99.]
            } else {
                [100., 100., 100.]
            };
            Ok((
                closes
                    .into_iter()
                    .enumerate()
                    .map(|(i, close)| CandlePoint {
                        ts_ms: i as i64 * HOUR_MS,
                        close,
                    })
                    .collect(),
                vec![],
            ))
        });
        assert_eq!(calls.len(), 4);
        let eval = CarryEvalConfig::default();
        let report = evaluate_basis_matrix(&config, &bundle, &eval)?;
        assert_eq!((report.valid_pairs, report.skipped_pairs), (3, 2));
        assert_eq!(
            (&*report.rows[0].long_venue, &*report.rows[0].short_venue),
            ("hl_perp", "binance_perp")
        );
        let top = &report.rows[0];
        assert_eq!(
            top.combined_calmar_ratio,
            Some(top.combined_net_apr_pct / (top.combined_max_dd_bps / 100.))
        );
        let mut restored: BasisMatrixArchiveBundle =
            serde_json::from_slice(&serde_json::to_vec(&bundle)?)?;
        let replay = evaluate_basis_matrix(&config, &restored, &eval)?;
        assert_eq!(serde_json::to_vec(&report)?, serde_json::to_vec(&replay)?);
        restored.archives[0].carry.canonical_asset = "SKHYNIX".into();
        assert!(evaluate_basis_matrix(&config, &restored, &eval).is_err());
        Ok(())
    }
}
