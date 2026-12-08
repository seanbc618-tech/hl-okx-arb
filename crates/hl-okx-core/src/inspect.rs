//! Read-only validation of linear, cross-venue and FX archives.
use crate::{
    download::report_directory,
    funding::infer_okx_interval_hours,
    sim::{json_f64, json_i64},
    timeutil::{clocks, HOUR_MS},
    universe::is_banned,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

const GAP_LIST_LIMIT: usize = 100;
const FUNDING_JITTER_MS: u64 = 300_000;

struct Series {
    times: Vec<i64>,
    min: Option<f64>,
    max: Option<f64>,
}

impl Series {
    fn read(
        doc: &Value,
        key: &str,
        decode: impl Fn(&Value) -> (&Value, &Value),
        candle: bool,
        issues: &mut Vec<String>,
    ) -> Result<Self> {
        let rows = doc[key]
            .as_array()
            .with_context(|| format!("missing or invalid {key} array"))?;
        let mut series = Self {
            times: Vec::with_capacity(rows.len()),
            min: None,
            max: None,
        };
        for (index, row) in rows.iter().enumerate() {
            let (time, value) = decode(row);
            let time = json_i64(time)
                .filter(|ts| valid_time(*ts))
                .with_context(|| format!("{key}[{index}] invalid timestamp"))?;
            let value = json_f64(value)
                .filter(|v| v.is_finite() && (!candle || *v > 0.0))
                .with_context(|| {
                    format!(
                        "{key}[{index}] invalid {}",
                        if candle {
                            "close price"
                        } else {
                            "funding rate"
                        }
                    )
                })?;
            if candle && time % HOUR_MS != 0 {
                issues.push(format!(
                    "{key}[{index}] candle timestamp is not hour-aligned"
                ));
            }
            for field in ["coin", "s", "symbol", "instId"] {
                check_symbol(&row[field], issues);
            }
            series.times.push(time);
            series.min = Some(series.min.map_or(value, |old| old.min(value)));
            series.max = Some(series.max.map_or(value, |old| old.max(value)));
        }
        let duplicates = series.duplicates();
        if duplicates > 0 {
            issues.push(format!("{key}: {duplicates} duplicate timestamps"));
        }
        if series.out_of_order() {
            issues.push(format!("{key}: out-of-order timestamps"));
        }
        Ok(series)
    }

    fn duplicates(&self) -> usize {
        self.times.len() - self.times.iter().collect::<BTreeSet<_>>().len()
    }

    fn out_of_order(&self) -> bool {
        self.times.windows(2).any(|w| w[0] < w[1]) && self.times.windows(2).any(|w| w[0] > w[1])
    }

    fn coverage(
        &self,
        start: i64,
        end: i64,
        cadence: Option<f64>,
        key: &str,
        issues: &mut Vec<String>,
    ) -> Value {
        let step = cadence.map(|h| h as i64);
        let settlement = key.ends_with("funding");
        // Compare in integer UTC hour slots. Settlement prints can be a few
        // seconds off the scheduled boundary in the historical archives.
        let slots: BTreeSet<_> = self
            .times
            .iter()
            .filter_map(|&ts| {
                let hour = if settlement {
                    (ts + HOUR_MS / 2) / HOUR_MS
                } else {
                    ts / HOUR_MS
                };
                let tolerance = if settlement { FUNDING_JITTER_MS } else { 0 };
                (ts.abs_diff(hour * HOUR_MS) <= tolerance).then_some(hour)
            })
            .collect();
        let gaps=step.map(|step|{
            let first=ceil_hour(start);
            let end=ceil_hour(end);
            let anchor=if settlement {slots.first().copied().unwrap_or(0)}else{0};
            let first=first+(anchor-first).rem_euclid(step);
            let expected=((end-first).max(0)+step-1) as usize / step as usize;
            let matched=slots.range(first..end.max(first)).filter(|&&slot|(slot-first)%step==0).count();
            let missing=expected-matched;
            let sample:Vec<_>=(first..end).step_by(step as usize).filter(|slot|!slots.contains(slot)).take(GAP_LIST_LIMIT).map(|slot|slot*HOUR_MS).collect();
            if missing>0 {issues.push(format!("{key}: {missing} missing scheduled hours"));}
            if expected==0 && cadence==Some(1.0) && self.times.is_empty(){issues.push(format!("{key}: no observations"));}
            json!({"expected_count":expected,"matched_count":matched,"missing_count":missing,"missing_hours_ms":sample})
        }).unwrap_or(Value::Null);
        let mut gaps = if gaps.is_null() {
            json!({"expected_count":null,"matched_count":null,"missing_count":null,"missing_hours_ms":[]})
        } else {
            gaps
        };
        gaps["actual_count"] = json!(self.times.len());
        gaps["duplicate_count"] = json!(self.duplicates());
        gaps["out_of_order"] = json!(self.out_of_order());
        gaps
    }
}

fn valid_time(ts: i64) -> bool {
    ts >= 0 && chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ts).is_some()
}

fn ceil_hour(ts: i64) -> i64 {
    ts / HOUR_MS + i64::from(ts % HOUR_MS != 0)
}

fn check_symbol(value: &Value, issues: &mut Vec<String>) {
    if let Some(symbol) = value.as_str().filter(|s| is_banned(s, None, None)) {
        let issue = format!("blacklisted symbol {symbol}");
        if !issues.contains(&issue) {
            issues.push(issue);
        }
    }
}

fn window(doc: &Value, series: &Series) -> Result<(i64, i64, &'static str)> {
    for (start, end) in [("start_ms", "end_ms"), ("window_start_ms", "window_end_ms")] {
        if doc.get(start).is_some() || doc.get(end).is_some() {
            let s = json_i64(&doc[start])
                .filter(|ts| valid_time(*ts))
                .context("invalid archive window start")?;
            let e = json_i64(&doc[end])
                .filter(|ts| valid_time(*ts))
                .context("invalid archive window end")?;
            ensure!(s < e, "archive window end must follow start");
            return Ok((s, e, "declared"));
        }
    }
    let min = series
        .times
        .iter()
        .min()
        .copied()
        .context("cannot infer window from empty candles")?;
    let max = series.times.iter().max().copied().unwrap_or(min);
    let end = max + HOUR_MS;
    ensure!(valid_time(end), "inferred archive window end out of range");
    Ok((min, end, "observed_candle_bounds"))
}

fn funding(
    series: &Series,
    start: i64,
    end: i64,
    published: Option<f64>,
    name: &str,
    issues: &mut Vec<String>,
) -> Value {
    let unaligned = series
        .times
        .iter()
        .filter(|&&ts| {
            let hour = (ts + HOUR_MS / 2) / HOUR_MS;
            ts.abs_diff(hour * HOUR_MS) > FUNDING_JITTER_MS
        })
        .count();
    if unaligned > 0 {
        issues.push(format!(
            "{name}: {unaligned} timestamps outside the settlement-hour tolerance"
        ));
    }
    let detected = infer_okx_interval_hours(&series.times).0;
    let cadence = published.or(detected);
    if cadence.is_none() {
        issues.push(format!("{name}: funding cadence unavailable"));
    }
    let mut report = series.coverage(start, end, cadence, name, issues);
    report["detected_cadence_hours"] = json!(detected);
    report["expected_cadence_hours"] = json!(cadence);
    report
}

fn inspect_document(doc: &Value) -> Result<Value> {
    let mut issues = Vec::new();
    let identify = |key: &str| {
        doc[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .with_context(|| format!("missing {key}"))
    };
    for field in ["coin", "symbol", "okx_inst_id", "pair"] {
        check_symbol(&doc[field], &mut issues);
    }
    let (mut report, start, end, source) = if [
        "okx_candles",
        "hl_candles",
        "okx_funding",
        "hl_funding",
    ]
    .iter()
    .any(|key| doc.get(key).is_some())
    {
        let okx = Series::read(doc, "okx_candles", |r| (&r[0], &r[4]), true, &mut issues)?;
        let hl = Series::read(
            doc,
            "hl_candles",
            |r| {
                if r.is_array() {
                    (&r[0], &r[4])
                } else {
                    (&r["t"], &r["c"])
                }
            },
            true,
            &mut issues,
        )?;
        let (start, end, source) = window(doc, &okx)?;
        let okx_rates = Series::read(
            doc,
            "okx_funding",
            |r| {
                (
                    &r["fundingTime"],
                    r.get("realizedRate").unwrap_or(&r["fundingRate"]),
                )
            },
            false,
            &mut issues,
        )?;
        let hl_rates = Series::read(
            doc,
            "hl_funding",
            |r| (&r["time"], &r["fundingRate"]),
            false,
            &mut issues,
        )?;
        let coin = doc["coin"]
            .as_str()
            .or_else(|| doc["hl_candles"].get(0)?.get("s")?.as_str())
            .or_else(|| {
                doc["okx_funding"]
                    .get(0)?
                    .get("instId")?
                    .as_str()?
                    .split('-')
                    .next()
            })
            .context("missing linear coin")?;
        (
            json!({"kind":"linear","coin":coin,
            "okx_candles":okx.coverage(start,end,Some(1.),"okx_candles",&mut issues),
            "hl_candles":hl.coverage(start,end,Some(1.),"hl_candles",&mut issues),
            "okx_funding":funding(&okx_rates,start,end,None,"okx_funding",&mut issues),
            "hl_funding":funding(&hl_rates,start,end,Some(1.),"hl_funding",&mut issues)}),
            start,
            end,
            source,
        )
    } else if doc.get("venue").is_some() || doc.get("pair").is_some() {
        let candles = Series::read(
            doc,
            "candles",
            |r| (&r["ts"], &r["close"]),
            true,
            &mut issues,
        )?;
        let (start, end, source) = window(doc, &candles)?;
        let coverage = candles.coverage(start, end, Some(1.), "candles", &mut issues);
        let report = if doc.get("venue").is_some() {
            let venue = identify("venue")?;
            let coin = identify("coin")?;
            let rates = Series::read(
                doc,
                "funding",
                |r| (&r["ts"], &r["rate"]),
                false,
                &mut issues,
            )?;
            let cadence = json_f64(&doc["published_interval_hours"])
                .filter(|h| h.is_finite() && h.fract() == 0. && (1.0..=24.0).contains(h));
            if !doc["published_interval_hours"].is_null() && cadence.is_none() {
                issues.push("invalid published funding cadence".into());
            }
            json!({"kind":"cross_venue","venue":venue,"coin":coin,"candles":coverage,"funding":funding(&rates,start,end,cadence,"funding",&mut issues)})
        } else {
            json!({"kind":"fx","pair":identify("pair")?,"candles":coverage,"min_close":candles.min,"max_close":candles.max})
        };
        (report, start, end, source)
    } else {
        anyhow::bail!("unrecognized archive schema")
    };
    if doc["coverage_status"] == "INVALID_DECLARED_GAP"
        || doc["coverage"]["status"] == "INVALID_DECLARED_GAP"
    {
        issues.push("archive declares INVALID_DECLARED_GAP".into());
    }
    report["window"] = json!({"source":source,"start_ms":start,"end_ms":end,"start":clocks(start),"end":clocks(end)});
    report["complete"] = json!(issues.is_empty());
    report["issues"] = json!(issues);
    Ok(report)
}

pub fn inspect_archives(path: &Path) -> Result<Value> {
    let metadata = fs::metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    let mut files = if metadata.is_dir() {
        fs::read_dir(path)?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "json") && p.is_file())
            .collect::<Vec<_>>()
    } else {
        ensure!(
            metadata.is_file() && path.extension().is_some_and(|e| e == "json"),
            "expected a JSON archive file"
        );
        vec![path.to_owned()]
    };
    files.sort();
    ensure!(
        !files.is_empty(),
        "no .json archive files in {}",
        path.display()
    );
    let archives: Vec<_> = files
        .iter()
        .map(|file| {
            let inspected = (|| -> Result<Value> {
                let f = fs::File::open(file)?;
                let doc = serde_json::from_reader(std::io::BufReader::new(f))?;
                inspect_document(&doc)
            })();
            let mut report = inspected.unwrap_or_else(
                |e| json!({"kind":"invalid","complete":false,"issues":[format!("{e:#}")]}),
            );
            report["path"] = json!(file);
            report
        })
        .collect();
    let complete = archives.iter().all(|a| a["complete"] == true);
    Ok(json!({"input_path":path,"complete":complete,"archives":archives}))
}

pub fn write_inspection(doc: &mut Value, destination: &Path) -> Result<PathBuf> {
    let dir = report_directory(destination)?;
    doc["report_dir"] = json!(dir);
    let mut md = String::from(
        "# Archive inspection\n\n| Archive | Kind | Complete | Issues |\n|---|---|---|---|\n",
    );
    for archive in doc["archives"]
        .as_array()
        .context("missing inspection results")?
    {
        let cell = |s: &str| s.replace('|', "\\|").replace(['\n', '\r'], " ");
        let issues = archive["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            md,
            "| {} | {} | {} | {} |",
            cell(archive["path"].as_str().unwrap_or_default()),
            archive["kind"].as_str().unwrap_or_default(),
            archive["complete"],
            cell(&issues)
        )?;
    }
    fs::write(
        dir.join("archive_inspect.json"),
        serde_json::to_vec_pretty(doc)?,
    )?;
    fs::write(dir.join("archive_inspect.md"), md)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_audits_exact_gaps_and_accepts_descending_okx() -> Result<()> {
        let h = HOUR_MS;
        let mut input = json!({"coin":"BTC","start_ms":h,"end_ms":3*h,
            "okx_candles":[[2*h,0,0,0,100],[h,0,0,0,101]],
            "hl_candles":[{"t":h,"c":"100"},{"t":2*h,"c":"101"}],
            "okx_funding":[{"fundingTime":2*h,"fundingRate":"0.001"},{"fundingTime":h,"fundingRate":"0.001"}],
            "hl_funding":[{"time":h+43,"fundingRate":"0.001"},{"time":2*h+57,"fundingRate":"0.001"}]});
        let output = inspect_document(&input)?;
        assert_eq!(output["complete"], true);
        assert_eq!(output["okx_funding"]["detected_cadence_hours"], 1.);
        assert_eq!(output["hl_candles"]["expected_count"], 2);
        input["hl_candles"].as_array_mut().unwrap().pop();
        let output = inspect_document(&input)?;
        assert_eq!(output["complete"], false);
        assert_eq!(output["hl_candles"]["missing_hours_ms"], json!([2 * h]));
        assert_eq!(output["hl_candles"]["missing_count"], 1);
        Ok(())
    }

    #[test]
    fn cross_venue_and_fx_integrity() -> Result<()> {
        let h = HOUR_MS;
        let candles = json!([{"ts":h,"close":1.0},{"ts":2*h,"close":"1.01"}]);
        let mut cross = json!({"coin":"BTC","venue":"bitget","window_start_ms":h,"window_end_ms":3*h,
             "published_interval_hours":1,"candles":candles,"funding":[{"ts":h,"rate":0},{"ts":2*h,"rate":0}]});
        assert_eq!(inspect_document(&cross)?["complete"], true);
        cross["coin"] = json!("skhx");
        let result = inspect_document(&cross)?;
        assert_eq!(result["complete"], false);
        assert!(result["issues"].to_string().contains("blacklisted"));
        let mut fx = json!({"pair":"USDCUSD","candles":candles});
        let output = inspect_document(&fx)?;
        assert_eq!(output["complete"], true);
        assert_eq!(output["window"]["source"], "observed_candle_bounds");
        assert_eq!(output["min_close"], 1.0);
        assert_eq!(output["max_close"], 1.01);
        fx["candles"] = json!([{"ts":h,"close":1},{"ts":2*h,"close":1},{"ts":h,"close":1}]);
        let output = inspect_document(&fx)?;
        assert_eq!(output["candles"]["out_of_order"], true);
        assert_eq!(output["candles"]["duplicate_count"], 1);
        assert_eq!(output["complete"], false);
        Ok(())
    }

    #[test]
    fn malformed_json_is_reported_without_writes() -> Result<()> {
        let dir = report_directory(&std::env::temp_dir())?;
        let path = dir.join("bad.json");
        fs::write(&path, "{")?;
        let result = inspect_archives(&dir);
        assert_eq!(fs::read_to_string(&path)?, "{");
        fs::remove_file(path)?;
        assert!(inspect_archives(&dir).is_err());
        fs::remove_dir(dir)?;
        assert_eq!(result?["archives"][0]["kind"], "invalid");
        Ok(())
    }
}
