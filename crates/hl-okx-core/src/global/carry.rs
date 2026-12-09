//! Historical settled funding accounting on constant USD notional.

use crate::{
    download::report_directory,
    http::PublicClient,
    timeutil::DAY_MS,
    universe::{is_banned, is_banned_from_cfg},
    venues::paths::resolve_output_dir,
    Config,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FundingPoint {
    pub ts_ms: i64,
    pub rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarryArchive {
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub days: u32,
    pub long_taker_bps: f64,
    pub short_taker_bps: f64,
    pub long_funding: Vec<FundingPoint>,
    pub short_funding: Vec<FundingPoint>,
}

#[derive(Debug, Clone, Copy)]
pub struct CarryEvalConfig {
    pub notional_usd: f64,
    pub extra_slip_bps: f64,
}

impl Default for CarryEvalConfig {
    fn default() -> Self {
        Self {
            notional_usd: 10_000.0,
            extra_slip_bps: 0.0,
        }
    }
}

impl CarryEvalConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.notional_usd.is_finite() && self.notional_usd > 0.0,
            "notional-usd must be finite and positive"
        );
        ensure!(
            self.extra_slip_bps.is_finite() && self.extra_slip_bps >= 0.0,
            "extra-slip-bps must be finite and nonnegative"
        );
        Ok(())
    }
}

#[derive(Debug, Default, Serialize)]
pub struct DailyCarryRow {
    pub utc_date: String,
    pub long_settlements: usize,
    pub short_settlements: usize,
    pub gross_funding_bps: f64,
    pub cumulative_net_carry_bps: f64,
}

#[derive(Debug, Serialize)]
pub struct CarryReport {
    pub report_dir: Option<PathBuf>,
    pub orders_submitted: bool,
    pub canonical_asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub long_symbol: String,
    pub short_symbol: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub actual_span_days: f64,
    pub notional_usd: f64,
    pub extra_slip_bps: f64,
    pub round_trip_cost_bps: f64,
    pub round_trip_cost_usd: f64,
    pub long_funding_usd: f64,
    pub short_funding_usd: f64,
    pub gross_funding_usd: f64,
    pub net_carry_usd: f64,
    pub gross_return_pct: f64,
    pub net_return_pct: f64,
    pub gross_apr_pct: f64,
    pub net_apr_pct: f64,
    pub max_carry_drawdown_bps: f64,
    pub first_breakeven_hours: Option<f64>,
    pub positive_days: usize,
    pub total_days: usize,
    pub daily_breakdown: Vec<DailyCarryRow>,
    pub return_scope: &'static str,
}

pub(crate) fn venue_fee(venue: &str) -> Result<f64> {
    Ok(match venue {
        "ondo_spot" | "bitget_perp" => 6.0,
        "ondo_perp" => 5.0,
        "hl_hip3" | "hl_perp" => 4.5,
        "aster" => 4.0,
        "gate_perp" => 7.5,
        _ => anyhow::bail!("unsupported carry venue {venue:?}"),
    })
}

fn safe_token(value: &str, extra: &[u8]) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
}

fn date(ts: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ts).context("timestamp outside supported UTC range")
}

impl CarryArchive {
    fn validate(&self) -> Result<()> {
        venue_fee(&self.long_venue)?;
        venue_fee(&self.short_venue)?;
        ensure!(
            self.long_venue != self.short_venue,
            "long and short venues must differ"
        );
        ensure!(
            self.short_venue != "ondo_spot",
            "ondo_spot cannot be shorted"
        );
        ensure!(
            self.long_venue != "ondo_spot" || self.long_funding.is_empty(),
            "spot leg cannot have funding settlements"
        );
        ensure!((1..=90).contains(&self.days), "days must be in 1..=90");
        ensure!(safe_token(&self.canonical_asset, b"_"), "invalid asset");
        for symbol in [&self.long_symbol, &self.short_symbol] {
            ensure!(safe_token(symbol, b"_:-."), "invalid carry symbol");
        }
        for symbol in [&self.canonical_asset, &self.long_symbol, &self.short_symbol] {
            ensure!(
                !is_banned(symbol, None, None),
                "blacklisted carry symbol {symbol}"
            );
        }
        let span = i128::from(self.end_ms) - i128::from(self.start_ms);
        ensure!(
            span > 0 && span <= i128::from(90 * DAY_MS),
            "archive window must be positive and at most 90 days"
        );
        date(self.start_ms)?;
        date(self.end_ms)?;
        for fee in [self.long_taker_bps, self.short_taker_bps] {
            ensure!(fee.is_finite() && fee >= 0.0, "invalid taker fee");
        }
        Ok(())
    }

    pub(crate) fn validate_blacklist(&self, cfg: &Config) -> Result<()> {
        for symbol in [&self.canonical_asset, &self.long_symbol, &self.short_symbol] {
            ensure!(
                !is_banned_from_cfg(symbol, cfg),
                "blacklisted carry symbol {symbol}"
            );
        }
        Ok(())
    }
}

fn points(input: &[FundingPoint], start: i64, end: i64) -> Result<BTreeMap<i64, f64>> {
    let mut result = BTreeMap::new();
    for p in input {
        ensure!(p.rate.is_finite(), "non-finite funding rate at {}", p.ts_ms);
        if (start..end).contains(&p.ts_ms) {
            if let Some(previous) = result.insert(p.ts_ms, p.rate) {
                ensure!(
                    previous == p.rate,
                    "conflicting funding rates at {}",
                    p.ts_ms
                );
            }
        }
    }
    Ok(result)
}

/// Evaluate settled funding only, with fees and slippage charged upfront.
pub fn evaluate_carry(input: &CarryArchive, cfg: &CarryEvalConfig) -> Result<CarryReport> {
    input.validate()?;
    cfg.validate()?;
    let start = input.start_ms;
    let end = input.end_ms;
    let long = points(&input.long_funding, start, end)?;
    let short = points(&input.short_funding, start, end)?;
    let times: BTreeSet<_> = long.keys().chain(short.keys()).copied().collect();
    let notional = cfg.notional_usd;
    let cost_bps = 2.0 * (input.long_taker_bps + input.short_taker_bps) + cfg.extra_slip_bps;
    let cost = notional * cost_bps / 10_000.0;
    let to_bps = |usd: f64| usd / notional * 10_000.0;
    let mut long_usd = 0.0;
    let mut short_usd = 0.0;
    let mut peak = -cost;
    let mut drawdown = 0.0_f64;
    let mut breakeven = (cost == 0.0).then_some(0.0);
    let mut events = times.into_iter().peekable();
    let mut daily = Vec::new();
    let mut positive_days = 0;
    for day in start.div_euclid(DAY_MS)..=(end - 1).div_euclid(DAY_MS) {
        let mut row = DailyCarryRow {
            utc_date: date(day * DAY_MS)?.format("%Y-%m-%d").to_string(),
            ..DailyCarryRow::default()
        };
        let mut daily_usd = 0.0;
        while let Some(ts) = events.next_if(|ts| ts.div_euclid(DAY_MS) == day) {
            let lp = long.get(&ts);
            let sp = short.get(&ts);
            row.long_settlements += usize::from(lp.is_some());
            row.short_settlements += usize::from(sp.is_some());
            let l = -lp.copied().unwrap_or_default() * notional;
            let s = sp.copied().unwrap_or_default() * notional;
            long_usd += l;
            short_usd += s;
            daily_usd += l + s;
            let net = long_usd + short_usd - cost;
            ensure!(
                net.is_finite() && daily_usd.is_finite(),
                "carry accounting overflow"
            );
            peak = peak.max(net);
            drawdown = drawdown.max(to_bps(peak - net));
            if net >= 0.0 && breakeven.is_none() {
                breakeven = Some((ts - start) as f64 / 3_600_000.0);
            }
        }
        positive_days += usize::from(daily_usd > 0.0);
        row.gross_funding_bps = to_bps(daily_usd);
        row.cumulative_net_carry_bps = to_bps(long_usd + short_usd - cost);
        ensure!(
            row.gross_funding_bps.is_finite() && row.cumulative_net_carry_bps.is_finite(),
            "daily carry overflow"
        );
        daily.push(row);
    }
    let span_days = (end - start) as f64 / DAY_MS as f64;
    let gross = long_usd + short_usd;
    let net = gross - cost;
    let gross_return = gross / notional * 100.0;
    let net_return = net / notional * 100.0;
    let gross_apr = gross_return * (365.0 / span_days);
    let net_apr = net_return * (365.0 / span_days);
    ensure!(
        [gross_apr, net_apr, drawdown]
            .into_iter()
            .all(f64::is_finite),
        "carry report overflow"
    );
    Ok(CarryReport {
        report_dir: None,
        orders_submitted: false,
        canonical_asset: input.canonical_asset.clone(),
        long_venue: input.long_venue.clone(),
        short_venue: input.short_venue.clone(),
        long_symbol: input.long_symbol.clone(),
        short_symbol: input.short_symbol.clone(),
        start_ms: start,
        end_ms: end,
        actual_span_days: span_days,
        notional_usd: notional,
        extra_slip_bps: cfg.extra_slip_bps,
        round_trip_cost_bps: cost_bps,
        round_trip_cost_usd: cost,
        long_funding_usd: long_usd,
        short_funding_usd: short_usd,
        gross_funding_usd: gross,
        net_carry_usd: net,
        gross_return_pct: gross_return,
        net_return_pct: net_return,
        gross_apr_pct: gross_apr,
        net_apr_pct: net_apr,
        max_carry_drawdown_bps: drawdown,
        first_breakeven_hours: breakeven,
        positive_days,
        total_days: daily.len(),
        daily_breakdown: daily,
        return_scope:
            "Settled funding carry only, excluding price-basis MTM. APR is simple annualization.",
    })
}

pub struct CarryRequest {
    pub asset: String,
    pub long_venue: String,
    pub short_venue: String,
    pub hip3_dex: String,
    pub long_symbol: Option<String>,
    pub short_symbol: Option<String>,
    pub days: u32,
}

impl CarryRequest {
    pub(crate) fn prepare(&self, cfg: &Config, end_ms: i64) -> Result<CarryArchive> {
        ensure!((1..=90).contains(&self.days), "days must be in 1..=90");
        ensure!(safe_token(&self.hip3_dex, b"_"), "invalid HIP-3 dex");
        let asset = self.asset.trim().to_ascii_uppercase();
        let symbol = |venue: &str, override_symbol: &Option<String>| {
            override_symbol.clone().unwrap_or_else(|| match venue {
                "ondo_spot" => format!("{asset}-USDC"),
                "ondo_perp" => format!("{asset}-USD.P"),
                "hl_hip3" => format!("{}:{asset}", self.hip3_dex),
                "aster" | "bitget_perp" => format!("{asset}USDT"),
                "gate_perp" => format!("{asset}_USDT"),
                _ => asset.clone(),
            })
        };
        let archive = CarryArchive {
            long_symbol: symbol(&self.long_venue, &self.long_symbol),
            short_symbol: symbol(&self.short_venue, &self.short_symbol),
            canonical_asset: asset,
            long_venue: self.long_venue.clone(),
            short_venue: self.short_venue.clone(),
            start_ms: end_ms - i64::from(self.days) * DAY_MS,
            end_ms,
            days: self.days,
            long_taker_bps: venue_fee(&self.long_venue)?,
            short_taker_bps: venue_fee(&self.short_venue)?,
            long_funding: Vec::new(),
            short_funding: Vec::new(),
        };
        archive.validate()?;
        archive.validate_blacklist(cfg)?;
        Ok(archive)
    }
}

fn parse_page(venue: &str, doc: &Value) -> Result<Vec<FundingPoint>> {
    let rows = match venue {
        "ondo_perp" => {
            ensure!(doc["success"] == true, "Ondo funding request failed");
            doc["result"].get("fundingRates").unwrap_or(&doc["result"])
        }
        "bitget_perp" => {
            ensure!(doc["code"] == "00000", "Bitget funding request failed");
            &doc["data"]
        }
        _ => doc,
    };
    rows.as_array()
        .context("expected funding records array")?
        .iter()
        .map(|row| {
            let ts_ms = match venue {
                "ondo_perp" => DateTime::parse_from_rfc3339(
                    row["time"].as_str().context("missing Ondo funding time")?,
                )?
                .timestamp_millis(),
                "gate_perp" => integer(&row["t"])?
                    .checked_mul(1000)
                    .context("Gate timestamp overflow")?,
                "aster" | "bitget_perp" => integer(&row["fundingTime"])?,
                _ => integer(&row["time"])?,
            };
            let rate = number(
                &row[if venue == "gate_perp" {
                    "r"
                } else {
                    "fundingRate"
                }],
            )
            .context("missing or non-finite funding rate")?;
            Ok(FundingPoint { ts_ms, rate })
        })
        .collect()
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

fn integer(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .context("invalid funding timestamp")
}

pub(crate) fn fetch_leg(
    client: &PublicClient,
    venue: &str,
    symbol: &str,
    start: i64,
    end: i64,
) -> Result<Vec<FundingPoint>> {
    const TIMEOUT: Duration = Duration::from_secs(15);
    if venue == "ondo_spot" {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    let mut cursor = start;
    let mut next_cursor = String::new();
    let mut seen_cursors = BTreeSet::new();
    let mut previous_oldest = None;
    for page in 1..=500 {
        let gate_end = (cursor + 7 * DAY_MS).min(end);
        let doc = match venue {
            "hl_perp" | "hl_hip3" => client.post_json("https://api.hyperliquid.xyz/info", &json!({
                "type": "fundingHistory", "coin": symbol, "startTime": cursor, "endTime": end - 1,
            }), TIMEOUT)?,
            "aster" => client.get_json(&format!("https://fapi.asterdex.com/fapi/v1/fundingRate?symbol={symbol}&startTime={cursor}&endTime={}&limit=1000", end - 1), TIMEOUT)?,
            "bitget_perp" => client.get_json(&format!("https://api.bitget.com/api/v2/mix/market/history-fund-rate?symbol={symbol}&productType=USDT-FUTURES&pageSize=100&pageNo={page}"), TIMEOUT)?,
            "gate_perp" => client.get_json(&format!("https://api.gateio.ws/api/v4/futures/usdt/funding_rate?contract={symbol}&from={}&to={}&limit=1000", cursor.div_euclid(1000), (gate_end - 1).div_euclid(1000)), TIMEOUT)?,
            "ondo_perp" => {
                let mut url = reqwest::Url::parse("https://api.ondoperps.xyz/v1/perps/funding_rate_history")?;
                let mut query = url.query_pairs_mut();
                query.append_pair("market", symbol).append_pair("limit", "1000");
                if !next_cursor.is_empty() {
                    query.append_pair("cursor", &next_cursor);
                }
                drop(query);
                client.get_json(url.as_str(), TIMEOUT)?
            }
            _ => anyhow::bail!("unsupported funding venue {venue}"),
        };
        let items =
            parse_page(venue, &doc).with_context(|| format!("{venue} funding page {page}"))?;
        let oldest = items.iter().map(|p| p.ts_ms).min();
        let latest = items.iter().map(|p| p.ts_ms).max();
        let count = items.len();
        result.extend(
            items
                .into_iter()
                .filter(|p| (start..end).contains(&p.ts_ms)),
        );
        match venue {
            "gate_perp" => {
                ensure!(count < 1000, "Gate funding page reached its limit");
                cursor = gate_end;
                if cursor >= end {
                    return Ok(result);
                }
            }
            "ondo_perp" | "bitget_perp" => {
                let Some(oldest) = oldest.filter(|ts| *ts >= start) else {
                    return Ok(result);
                };
                if venue == "ondo_perp" {
                    let page_info = doc
                        .get("pageInfo")
                        .or_else(|| doc["result"].get("pageInfo"));
                    let next = page_info.and_then(|info| info.get("nextCursor"));
                    match next {
                        None | Some(Value::Null) => return Ok(result),
                        Some(Value::String(s)) if s.is_empty() => return Ok(result),
                        Some(Value::String(s)) => {
                            ensure!(
                                seen_cursors.insert(s.clone()),
                                "Ondo funding cursor repeated"
                            );
                            next_cursor.clone_from(s);
                        }
                        _ => anyhow::bail!("invalid Ondo funding cursor"),
                    }
                } else {
                    ensure!(
                        previous_oldest.is_none_or(|prev| oldest < prev),
                        "Bitget funding pagination did not advance"
                    );
                    previous_oldest = Some(oldest);
                }
            }
            _ => {
                let Some(latest) = latest else {
                    return Ok(result);
                };
                ensure!(
                    (cursor..end).contains(&latest),
                    "{venue} funding pagination returned an out-of-window cursor"
                );
                cursor = latest + 1;
                if cursor >= end {
                    return Ok(result);
                }
            }
        }
    }
    anyhow::bail!("{venue} funding pagination exceeded 500 pages")
}

/// Choose live public retrieval or offline archive replay.
pub enum CarrySource<'a> {
    Live(&'a CarryRequest),
    Archive(&'a Path),
}

pub fn run_carry(
    cfg: &Config,
    source: CarrySource<'_>,
    options: &CarryEvalConfig,
    reports_dir: Option<&Path>,
) -> Result<CarryReport> {
    options.validate()?;
    let destination = reports_dir
        .map(|p| resolve_output_dir(&cfg.repo_root, p, false))
        .transpose()?;
    let archive = match source {
        CarrySource::Archive(path) => {
            let archive: CarryArchive = serde_json::from_slice(
                &fs::read(path).with_context(|| format!("read {}", path.display()))?,
            )?;
            archive.validate_blacklist(cfg)?;
            archive
        }
        CarrySource::Live(request) => {
            let mut archive = request.prepare(cfg, Utc::now().timestamp_millis())?;
            let client = PublicClient::new()?;
            archive.long_funding = fetch_leg(
                &client,
                &archive.long_venue,
                &archive.long_symbol,
                archive.start_ms,
                archive.end_ms,
            )?;
            archive.short_funding = fetch_leg(
                &client,
                &archive.short_venue,
                &archive.short_symbol,
                archive.start_ms,
                archive.end_ms,
            )?;
            archive
        }
    };
    let mut report = evaluate_carry(&archive, options)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        fs::write(
            dir.join("global_carry.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(
            dir.join("global_carry_archive.json"),
            serde_json::to_vec_pretty(&archive)?,
        )?;
        fs::write(dir.join("global_carry.md"), report.markdown()?)?;
    }
    Ok(report)
}

impl CarryReport {
    fn markdown(&self) -> Result<String> {
        let mut md = format!(
            "# Global historical carry\n\n{} · Long {} ({}) / Short {} ({})\n\n{}\n\nUTC window `{}` to `{}` (exclusive).\n\n| Metric | Value |\n|---|---:|\n",
            self.canonical_asset, self.long_venue, self.long_symbol, self.short_venue, self.short_symbol,
            self.return_scope, date(self.start_ms)?, date(self.end_ms)?,
        );
        for (label, value) in [
            ("Gross funding USD", self.gross_funding_usd),
            ("Round-trip cost USD", self.round_trip_cost_usd),
            ("Net carry USD", self.net_carry_usd),
            ("Net return %", self.net_return_pct),
            ("Net carry-only APR %", self.net_apr_pct),
            ("Max carry drawdown bps", self.max_carry_drawdown_bps),
        ] {
            writeln!(md, "| {label} | {value:.6} |")?;
        }
        let breakeven = self
            .first_breakeven_hours
            .map_or_else(|| "—".into(), |h| format!("{h:.6}"));
        writeln!(md, "| First breakeven hours | {breakeven} |")?;
        md.push_str("\n## Daily Breakdown\n\n| UTC date | Long settlements | Short settlements | Gross funding bps | Cumulative net carry bps |\n|---|---:|---:|---:|---:|\n");
        for row in &self.daily_breakdown {
            writeln!(
                md,
                "| {} | {} | {} | {:.6} | {:.6} |",
                row.utc_date,
                row.long_settlements,
                row.short_settlements,
                row.gross_funding_bps,
                row.cumulative_net_carry_bps
            )?;
        }
        Ok(md)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> CarryRequest {
        CarryRequest {
            asset: "NVDA".into(),
            long_venue: "ondo_perp".into(),
            short_venue: "aster".into(),
            hip3_dex: "xyz".into(),
            long_symbol: None,
            short_symbol: None,
            days: 2,
        }
    }

    #[test]
    fn carry_accounts_for_signed_settlements_once_in_utc_order() -> Result<()> {
        use crate::timeutil::HOUR_MS;
        let cfg = crate::config::load_config(None)?;
        let mut archive = request().prepare(&cfg, 2 * DAY_MS)?;
        let first = FundingPoint {
            ts_ms: HOUR_MS,
            rate: 0.004,
        };
        archive.long_funding = vec![FundingPoint {
            ts_ms: HOUR_MS,
            rate: 0.001,
        }];
        archive.short_funding = vec![
            FundingPoint {
                ts_ms: DAY_MS,
                rate: -0.001,
            },
            first,
            first,
            FundingPoint {
                ts_ms: 2 * DAY_MS,
                rate: 1.0,
            },
        ];
        let report = evaluate_carry(&archive, &CarryEvalConfig::default())?;
        assert_eq!(report.long_funding_usd, -10.0);
        assert_eq!(report.short_funding_usd, 30.0);
        assert_eq!(report.net_carry_usd, 2.0);
        assert_eq!(report.first_breakeven_hours, Some(1.0));
        assert_eq!(report.max_carry_drawdown_bps, 10.0);
        assert_eq!((report.positive_days, report.total_days), (1, 2));
        assert_eq!(report.daily_breakdown[0].short_settlements, 1);
        assert_eq!(report.daily_breakdown[1].utc_date, "1970-01-02");
        assert!((report.net_apr_pct - 3.65).abs() < 1e-12);
        assert!((report.gross_apr_pct - 36.5).abs() < 1e-12);

        archive.long_venue = "ondo_spot".into();
        assert!(evaluate_carry(&archive, &CarryEvalConfig::default()).is_err());
        archive.long_funding.clear();
        let report = evaluate_carry(&archive, &CarryEvalConfig::default())?;
        assert_eq!(report.long_funding_usd, 0.0);
        assert_eq!(report.net_carry_usd, 12.0);
        archive.short_funding.push(FundingPoint {
            rate: f64::NAN,
            ..first
        });
        assert!(evaluate_carry(&archive, &CarryEvalConfig::default()).is_err());
        Ok(())
    }

    #[test]
    fn historical_payloads_preserve_timestamp_and_rate() -> Result<()> {
        let hl = json!([{"time":1000,"fundingRate":"-0.001"}]);
        for (venue, doc) in [
            (
                "ondo_perp",
                json!({"success":true,"result":[{"time":"1970-01-01T00:00:01Z","fundingRate":"-0.001"}],"pageInfo":{"nextCursor":"next"}}),
            ),
            ("hl_hip3", hl.clone()),
            ("hl_perp", hl),
            (
                "aster",
                json!([{"fundingTime":1000,"fundingRate":"-0.001"}]),
            ),
            (
                "bitget_perp",
                json!({"code":"00000","data":[{"fundingTime":"1000","fundingRate":"-0.001"}]}),
            ),
            ("gate_perp", json!([{"t":1,"r":"-0.001"}])),
        ] {
            let points = parse_page(venue, &doc)?;
            assert_eq!(points.len(), 1, "{venue}");
            assert_eq!(points[0].ts_ms, 1000, "{venue}");
            assert_eq!(points[0].rate, -0.001, "{venue}");
        }
        assert!(parse_page("aster", &json!([{"fundingTime":1000,"fundingRate":"NaN"}])).is_err());
        Ok(())
    }

    #[test]
    fn invalid_requests_fail_validation() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        for request in [
            CarryRequest {
                short_venue: "ondo_perp".into(),
                ..request()
            },
            CarryRequest {
                short_venue: "ondo_spot".into(),
                ..request()
            },
            CarryRequest {
                asset: "SKHYNIX".into(),
                ..request()
            },
            CarryRequest {
                days: 0,
                ..request()
            },
            CarryRequest {
                days: 91,
                ..request()
            },
        ] {
            assert!(request.prepare(&cfg, 2 * DAY_MS).is_err());
        }
        for notional_usd in [0.0, -1.0, f64::INFINITY] {
            assert!(CarryEvalConfig {
                notional_usd,
                ..CarryEvalConfig::default()
            }
            .validate()
            .is_err());
        }
        Ok(())
    }
}
