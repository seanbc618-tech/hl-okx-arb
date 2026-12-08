//! Public historical data collection into a separate archive.
use crate::{
    config::{symbol_spec, Config},
    http::PublicClient,
    paper::market::{integer, Request},
    timeutil::{clocks, DAY_MS, HOUR_MS},
    universe::is_banned_from_cfg,
};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
const TIMEOUT: Duration = Duration::from_secs(20);
fn records(raw: &Value) -> Result<&[Value]> {
    raw.as_array()
        .map(Vec::as_slice)
        .context("expected public data array")
}
pub(crate) fn trim(
    rows: Vec<Value>,
    key: impl Fn(&Value) -> &Value,
    start: i64,
    end: i64,
) -> Result<Vec<Value>> {
    let mut out = BTreeMap::new();
    for row in rows {
        let at = integer(key(&row)).context("missing row timestamp")?;
        if (start..end).contains(&at) {
            out.insert(at, row);
        }
    }
    Ok(out.into_values().collect())
}
fn okx_history(
    http: &PublicClient,
    path: &str,
    inst: &str,
    start: i64,
    mut cursor: Option<i64>,
    key: impl Fn(&Value) -> &Value,
) -> Result<Vec<Value>> {
    let mut all = vec![];
    for _ in 0..150 {
        let after = cursor.map_or(String::new(), |c| format!("&after={c}"));
        let response = Request::okx(path, format!("{path}instId={inst}&limit=100{after}"))
            .send(http, TIMEOUT)?;
        let batch = records(&response["data"])?;
        if batch.is_empty() {
            break;
        }
        let oldest = batch
            .iter()
            .map(|r| integer(key(r)).context("missing OKX timestamp"))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .min()
            .context("empty OKX timestamp page")?;
        ensure!(cursor.is_none_or(|c| oldest < c), "OKX pagination stalled");
        all.extend_from_slice(batch);
        if oldest <= start {
            break;
        }
        cursor = Some(oldest);
        thread::sleep(Duration::from_millis(50));
    }
    Ok(all)
}
pub(crate) fn okx_funding_window(
    http: &PublicClient,
    inst: &str,
    start: i64,
    end: i64,
) -> Result<Vec<Value>> {
    let rows = okx_history(
        http,
        "public/funding-rate-history?",
        inst,
        start,
        Some(end),
        |r| &r["fundingTime"],
    )?;
    trim(rows, |r| &r["fundingTime"], start, end)
}

pub fn linear(cfg: &Config, coin: &str, days: i64, out: &Path) -> Result<PathBuf> {
    let coin = coin.trim().to_uppercase();
    ensure!(
        !coin.is_empty() && coin.bytes().all(|b| b.is_ascii_alphanumeric()),
        "invalid coin"
    );
    ensure!((1..=180).contains(&days), "days must be between 1 and 180");
    let default_inst = format!("{coin}-USDT-SWAP");
    let (inst, hl) = symbol_spec(cfg, &coin)
        .map(|s| (s.okx_inst_id.as_str(), s.hl_coin.as_str()))
        .unwrap_or((&default_inst, &coin));
    ensure!(
        [coin.as_str(), inst, hl]
            .iter()
            .all(|s| !is_banned_from_cfg(s, cfg)),
        "blacklisted contract"
    );
    let end = Utc::now().timestamp_millis().div_euclid(HOUR_MS) * HOUR_MS;
    let start = end - days * DAY_MS;
    let folder = out.join(format!(
        "linear_{}",
        Utc::now().format("%Y%m%dT%H%M%S%.9fZ")
    ));
    let http = PublicClient::new()?;
    let okx = okx_history(
        &http,
        "market/history-candles?bar=1H&",
        inst,
        start,
        None,
        |r| &r[0],
    )?;
    let okx_fr = okx_funding_window(&http, inst, start, end)?;
    let h= Request::hl("candles",json!({"type":"candleSnapshot","req":{"coin":hl,"interval":"1h","startTime":start,"endTime":end}})).send(&http,TIMEOUT)?;
    let mut hf = vec![];
    let mut cursor = start;
    for _ in 0..40 {
        let raw = Request::hl(
            "funding",
            json!({"type":"fundingHistory","coin":hl,"startTime":cursor,"endTime":end}),
        )
        .send(&http, TIMEOUT)?;
        let rows = records(&raw)?;
        if rows.is_empty() {
            break;
        }
        let last = rows
            .iter()
            .filter_map(|r| integer(&r["time"]))
            .max()
            .context("missing HL funding time")?;
        ensure!(last >= cursor, "HL funding pagination stalled");
        hf.extend_from_slice(rows);
        if last >= end - HOUR_MS {
            break;
        }
        cursor = last + 1;
        thread::sleep(Duration::from_millis(50));
    }
    let okx = trim(okx, |r| &r[0], start, end)?;
    let h = trim(records(&h)?.to_vec(), |r| &r["t"], start, end)?;
    let hf = trim(hf, |r| &r["time"], start, end)?;
    let okx_ts: std::collections::BTreeSet<_> = okx.iter().filter_map(|r| integer(&r[0])).collect();
    let paired = h
        .iter()
        .filter_map(|r| integer(&r["t"]))
        .filter(|t| okx_ts.contains(t))
        .count();
    let expected = (days * 24) as usize;
    let okx_times: Vec<_> = okx_fr
        .iter()
        .filter(|r| crate::paper::market::number(&r["realizedRate"]).is_some())
        .filter_map(|r| integer(&r["fundingTime"]))
        .collect();
    let hl_times: Vec<_> = hf
        .iter()
        .filter(|r| crate::paper::market::number(&r["fundingRate"]).is_some())
        .filter_map(|r| integer(&r["time"]))
        .collect();
    let interval = crate::funding::infer_okx_interval_hours(&okx_times).0;
    let funding_complete = crate::funding::covers_window(&okx_times, interval, start, end)
        && crate::funding::covers_window(&hl_times, Some(1.), start, end);
    let status = if paired < expected || !funding_complete {
        "INVALID_DECLARED_GAP"
    } else {
        "COMPLETE"
    };
    let doc = json!({"coin":coin,"okx_inst_id":inst,"fetched":clocks(Utc::now().timestamp_millis()),"start_ms":start,"end_ms":end,"days":days,"coverage":{"status":status,"expected_hours":expected,"matched_hours":paired,"funding_complete":funding_complete,"short_of_request":paired<expected},"okx_candles":okx,"hl_candles":h,"okx_funding":okx_fr,"hl_funding":hf});
    fs::create_dir_all(out)?;
    fs::create_dir(&folder)?;
    let path = folder.join(format!("{}_{}d.json", coin.to_lowercase(), days));
    let mut file = File::create_new(&path)?;
    serde_json::to_writer(&mut file, &doc)?;
    writeln!(file)?;
    Ok(path)
}

/// Re-query the original intrabar windows and preserve supplier gaps.
pub fn intrabar(cfg: &Config, out: &Path) -> Result<Value> {
    let mut pack = crate::intrabar::load_pack(cfg)?;
    let http = PublicClient::new()?;
    for window in pack["windows"]
        .as_array_mut()
        .context("missing archived windows")?
    {
        let start = integer(&window["start_ms"]).context("missing window start")?;
        let end = integer(&window["end_ms"]).context("missing window end")?;
        let inst = window["okx_inst"]
            .as_str()
            .context("missing OKX contract")?
            .to_owned();
        let coin = window["hl_coin"]
            .as_str()
            .context("missing HL contract")?
            .to_owned();
        ensure!(
            [&inst, &coin].iter().all(|s| !is_banned_from_cfg(s, cfg)),
            "blacklisted contract"
        );
        window["okx"] = json!({});
        window["hl"] = json!({});
        for interval in ["1m", "5m"] {
            let rows = okx_history(
                &http,
                &format!("market/history-candles?bar={interval}&"),
                &inst,
                start,
                Some(end),
                |r| &r[0],
            )?;
            let rows = trim(rows, |r| &r[0], start, end)?;
            let step = if interval == "1m" { 60_000 } else { 300_000 };
            let gaps: Vec<_> = rows
                .windows(2)
                .filter_map(|pair| {
                    let left = integer(&pair[0][0])?;
                    let right = integer(&pair[1][0])?;
                    (right - left != step)
                        .then(|| json!({"from_ms":left,"to_ms":right,"step_ms":right-left}))
                })
                .collect();
            let unconfirmed = rows
                .iter()
                .filter(|r| r.get(8).is_some_and(|v| v != "1" && v != 1))
                .count();
            let status = if rows.len() == ((end - start) / step) as usize && gaps.is_empty() {
                "COMPLETE"
            } else {
                "INVALID_DECLARED_GAP"
            };
            window["okx"][interval] = json!({"n":rows.len(),"gaps":gaps,"unconfirmed":unconfirmed,"bars":rows,"status":status});
        }
        for interval in ["1m", "5m", "1h"] {
            let raw=Request::hl("intrabar",json!({"type":"candleSnapshot","req":{"coin":coin,"interval":interval,"startTime":start,"endTime":end}})).send(&http,TIMEOUT)?;
            let rows = trim(records(&raw)?.to_vec(), |r| &r["t"], start, end)?;
            let status = if rows.is_empty() {
                "INVALID_DECLARED_GAP"
            } else {
                "AVAILABLE"
            };
            window["hl"][interval] = json!({"n_returned":records(&raw)?.len(),"n_open_in_window":rows.len(),"bars":rows,"status":status});
        }
    }
    let time = clocks(Utc::now().timestamp_millis());
    pack["fetched_at_utc"] = time["utc"].clone();
    pack["fetched_at_bjt"] = time["beijing"].clone();
    pack.as_object_mut()
        .context("invalid intrabar pack")?
        .remove("hl_recent_control");
    let path = out.join("alt_basis_intrabar_1m_5m.json");
    pack["data_file"] = json!(path.display().to_string());
    write_new_json(&path, &pack)?;
    Ok(pack)
}

pub fn write_new_json(path: &Path, doc: &Value) -> Result<()> {
    let mut file = File::create_new(path).with_context(|| format!("create {}", path.display()))?;
    serde_json::to_writer_pretty(&mut file, doc)?;
    writeln!(file)?;
    Ok(())
}

pub fn report_directory(parent: &Path) -> Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(parent)?;
    let stamp = Utc::now().format("%Y%m%dT%H%M%S%.9fZ").to_string();
    for attempt in 0..1024u64 {
        let name = if attempt == 0 {
            format!("run_{stamp}")
        } else {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            format!("run_{stamp}_{}_{seq}", std::process::id())
        };
        let directory = parent.join(name);
        match fs::create_dir(&directory) {
            Ok(()) => return Ok(directory),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!(
        "failed to allocate unique report directory under {}",
        parent.display()
    )
}

fn bitget_previous_page_end(oldest: i64, cursor: i64) -> Result<i64> {
    ensure!(oldest < cursor, "Bitget pagination stalled");
    // Bitget rounds the boundary down and can exclude it. Keep the
    // previous page's oldest hour aligned; trim deduplicates any overlap.
    ensure!(oldest % HOUR_MS == 0, "unaligned Bitget candle timestamp");
    Ok(oldest)
}

/// Archive one venue's public hourly closes and settled funding.
pub fn venue_history(
    cfg: &Config,
    venue: &str,
    coin: &str,
    start: i64,
    end: i64,
    out: &Path,
) -> Result<PathBuf> {
    use crate::venues::registry::get_venue;
    let spec = get_venue(venue)?;
    let coin = coin.trim().to_uppercase();
    ensure!(
        !coin.is_empty()
            && coin.bytes().all(|b| b.is_ascii_alphanumeric())
            && !is_banned_from_cfg(&coin, cfg),
        "invalid or blacklisted coin"
    );
    ensure!(
        start >= DAY_MS
            && end > start
            && end - start <= DAY_MS * 30
            && start % HOUR_MS == 0
            && end % HOUR_MS == 0,
        "use an aligned window of at most 30 days"
    );
    let http = PublicClient::new()?;
    let get = |url: &str| http.get_json(url, TIMEOUT);
    let symbol = match venue {
        "okx" => format!("{coin}-USDT-SWAP"),
        "hl" => coin.clone(),
        "bitget" => format!("{coin}USDT"),
        "gate" => format!("{coin}_USDT"),
        "kraken" => format!("PF_{}USD", if coin == "BTC" { "XBT" } else { &coin }),
        "dydx" => format!("{coin}-USD"),
        _ => anyhow::bail!("no verified public history adapter for {venue}"),
    };
    let mut interval = spec.published_interval_hours;
    let mut candles = Vec::new();
    let mut funding = Vec::new();
    let ts = |row: &Value| integer(row).context("missing timestamp");
    let iso = |row: &Value| -> Result<i64> {
        Ok(
            chrono::DateTime::parse_from_rfc3339(row.as_str().context("missing ISO timestamp")?)?
                .timestamp_millis(),
        )
    };
    let seconds_to_ms = |row: &Value| -> Result<i64> {
        ts(row)?
            .checked_mul(1000)
            .context("timestamp is out of range")
    };
    let num = |v: &Value| crate::sim::json_f64(v).filter(|v| v.is_finite());
    let candle = |at, close: &Value, volume: Option<f64>| json!({"ts":at,"close":num(close),"quote_volume":volume});
    let rate = |at, raw: &Value| json!({"ts":at,"rate":num(raw)});
    let funding_start = start - DAY_MS;
    let throttle = || thread::sleep(Duration::from_millis(60));
    match venue {
        "okx" => {
            for r in okx_history(
                &http,
                "market/history-candles?bar=1H&",
                &symbol,
                start,
                Some(end),
                |r| &r[0],
            )? {
                candles.push(candle(ts(&r[0])?, &r[4], num(&r[7])));
            }
            for r in okx_history(
                &http,
                "public/funding-rate-history?",
                &symbol,
                funding_start,
                Some(end + 1),
                |r| &r["fundingTime"],
            )? {
                funding.push(rate(ts(&r["fundingTime"])?, &r["realizedRate"]));
            }
        }
        "hl" => {
            let raw=Request::hl("candles",json!({"type":"candleSnapshot","req":{"coin":symbol,"interval":"1h","startTime":start,"endTime":end}})).send(&http,TIMEOUT)?;
            for r in records(&raw)? {
                candles.push(candle(
                    ts(&r["t"])?,
                    &r["c"],
                    num(&r["c"]).zip(num(&r["v"])).map(|(c, v)| c * v),
                ));
            }
            let mut cursor = funding_start;
            for _ in 0..4 {
                let raw = Request::hl(
                    "funding",
                    json!({"type":"fundingHistory","coin":symbol,"startTime":cursor,"endTime":end}),
                )
                .send(&http, TIMEOUT)?;
                let rows = records(&raw)?;
                if rows.is_empty() {
                    break;
                }
                let mut last = cursor - 1;
                for r in rows {
                    let at = ts(&r["time"])?;
                    last = last.max(at);
                    funding.push(rate(at, &r["fundingRate"]));
                }
                ensure!(last >= cursor, "HL pagination stalled");
                if last >= end - HOUR_MS {
                    break;
                }
                cursor = last + 1;
                throttle();
            }
        }
        "bitget" => {
            let base = "https://api.bitget.com/api/v2/mix/market";
            let filters = format!("symbol={symbol}&productType=USDT-FUTURES");
            let meta = get(&format!("{base}/contracts?{filters}"))?;
            let item = &meta["data"][0];
            ensure!(
                item["symbolStatus"] == "normal"
                    && num(&item["takerFeeRate"])
                        .is_some_and(|fee| (fee * 10000. - spec.taker_bps).abs() <= 0.01),
                "Bitget contract or taker fee failed verification"
            );
            interval = num(&item["fundInterval"]);
            let mut cursor = end;
            for _ in 0..10 {
                let raw=get(&format!("{base}/history-candles?{filters}&granularity=1H&startTime={start}&endTime={cursor}&limit=200"))?;
                let rows = records(&raw["data"])?;
                if rows.is_empty() {
                    break;
                }
                let mut oldest = cursor;
                for r in rows {
                    let at = ts(&r[0])?;
                    oldest = oldest.min(at);
                    candles.push(candle(at, &r[4], num(&r[6])));
                }
                if oldest <= start {
                    break;
                }
                cursor = bitget_previous_page_end(oldest, cursor)?;
                throttle();
            }
            for page in 1..=20 {
                let raw = get(&format!(
                    "{base}/history-fund-rate?{filters}&pageSize=100&pageNo={page}"
                ))?;
                let rows = records(&raw["data"])?;
                let mut oldest = i64::MAX;
                for r in rows {
                    let at = ts(&r["fundingTime"])?;
                    oldest = oldest.min(at);
                    funding.push(rate(at, &r["fundingRate"]));
                }
                if rows.len() < 100 || oldest <= funding_start {
                    break;
                }
                throttle();
            }
        }
        "gate" => {
            let base = "https://api.gateio.ws/api/v4/futures/usdt";
            let meta = get(&format!("{base}/contracts/{symbol}"))?;
            ensure!(
                meta["in_delisting"] == false
                    && num(&meta["taker_fee_rate"])
                        .is_some_and(|fee| (fee * 10000. - spec.taker_bps).abs() <= 0.01),
                "Gate contract or taker fee failed verification"
            );
            interval = num(&meta["funding_interval"]).map(|s| s / 3600.);
            let raw = get(&format!(
                "{base}/candlesticks?contract={symbol}&interval=1h&from={}&to={}",
                start / 1000,
                end / 1000
            ))?;
            for r in records(&raw)? {
                candles.push(candle(seconds_to_ms(&r["t"])?, &r["c"], num(&r["sum"])));
            }
            let raw = get(&format!("{base}/funding_rate?contract={symbol}&limit=1000"))?;
            for r in records(&raw)? {
                funding.push(rate(seconds_to_ms(&r["t"])?, &r["r"]));
            }
        }
        "kraken" => {
            let base = "https://futures.kraken.com";
            let meta = get(&format!("{base}/derivatives/api/v3/instruments"))?;
            ensure!(
                records(&meta["instruments"])?
                    .iter()
                    .any(|r| r["symbol"] == symbol && r["tradeable"] == true),
                "Kraken contract is unavailable"
            );
            let raw = get(&format!(
                "{base}/api/charts/v1/trade/{symbol}/1h?from={}&to={}",
                start / 1000,
                end / 1000
            ))?;
            for r in records(&raw["candles"])? {
                candles.push(candle(
                    ts(&r["time"])?,
                    &r["close"],
                    num(&r["close"]).zip(num(&r["volume"])).map(|(c, v)| c * v),
                ));
            }
            let raw = get(&format!(
                "{base}/derivatives/api/v3/historical-funding-rates?symbol={symbol}"
            ))?;
            for r in records(&raw["rates"])? {
                funding.push(rate(iso(&r["timestamp"])?, &r["relativeFundingRate"]));
            }
        }
        "dydx" => {
            let base = "https://indexer.dydx.trade/v4";
            let meta = get(&format!("{base}/perpetualMarkets"))?;
            ensure!(
                meta["markets"][&symbol]["status"] == "ACTIVE",
                "dYdX contract is unavailable"
            );
            for (path, key, stamp_field, cursor_key, is_funding, start) in [
                (
                    format!("candles/perpetualMarkets/{symbol}?resolution=1HOUR&limit=100"),
                    "candles",
                    "startedAt",
                    "toISO",
                    false,
                    start,
                ),
                (
                    format!("historicalFunding/{symbol}?limit=100"),
                    "historicalFunding",
                    "effectiveAt",
                    "effectiveBeforeOrAt",
                    true,
                    funding_start,
                ),
            ] {
                let mut cursor = end;
                for _ in 0..12 {
                    let until = chrono::DateTime::from_timestamp_millis(cursor)
                        .context("invalid cursor")?
                        .format("%Y-%m-%dT%H%%3A%M%%3A%S%.3fZ");
                    let raw = get(&format!("{base}/{path}&{cursor_key}={until}"))?;
                    let rows = records(&raw[key])?;
                    let mut oldest = cursor;
                    for r in rows {
                        let at = iso(&r[stamp_field])?;
                        oldest = oldest.min(at);
                        if is_funding {
                            funding.push(rate(at, &r["rate"]));
                        } else {
                            candles.push(candle(at, &r["close"], num(&r["usdVolume"])));
                        }
                    }
                    if rows.len() < 100 || oldest <= start {
                        break;
                    }
                    ensure!(oldest < cursor, "dYdX pagination stalled");
                    cursor = oldest - 1;
                    throttle();
                }
            }
        }
        _ => anyhow::bail!("no verified public history adapter for {venue}"),
    }
    let candles = trim(candles, |r| &r["ts"], start, end)?;
    let funding = trim(funding, |r| &r["ts"], funding_start, end + 1)?;
    let expected = ((end - start) / HOUR_MS) as usize;
    let times: Vec<_> = funding
        .iter()
        .filter(|r| r["rate"].as_f64().is_some())
        .filter_map(|r| r["ts"].as_i64())
        .collect();
    let interval_h = crate::venues::clock::resolve_interval(interval, &times).0;
    let funding_complete = crate::funding::covers_window(&times, interval_h, start, end);
    let status = if funding_complete
        && candles.len() == expected
        && candles
            .iter()
            .all(|r| r["close"].as_f64().is_some_and(|v| v > 0.))
    {
        "COMPLETE"
    } else {
        "INVALID_DECLARED_GAP"
    };
    fs::create_dir_all(out)?;
    let path = out.join(format!("{}_{venue}.json", coin.to_lowercase()));
    write_new_json(
        &path,
        &json!({"venue":venue,"coin":coin,"symbol":symbol,"quote":spec.quote,"history":spec.history_note,"published_interval_hours":interval,"candles":candles,"funding":funding,"coverage_status":status,"executable_book":false,"window_start_ms":start,"window_end_ms":end}),
    )?;
    Ok(path)
}

/// Archive Kraken spot conversion rates with their original sparse coverage.
pub fn fx_history(start: i64, end: i64, out: &Path) -> Result<PathBuf> {
    ensure!(
        start >= DAY_MS
            && end > start
            && end - start <= 30 * DAY_MS
            && start % HOUR_MS == 0
            && end % HOUR_MS == 0,
        "use an aligned window of at most 30 days"
    );
    let http = PublicClient::new()?;
    fs::create_dir_all(out)?;
    for (name, pair) in [("USDTUSD", "USDTZUSD"), ("USDCUSD", "USDCUSD")] {
        let source = format!(
            "https://api.kraken.com/0/public/OHLC?pair={pair}&interval=60&since={}",
            start / 1000
        );
        let raw = http.get_json(&source, TIMEOUT)?;
        ensure!(
            records(&raw["error"])?.is_empty(),
            "Kraken OHLC error: {}",
            raw["error"]
        );
        let result = raw["result"]
            .as_object()
            .context("missing Kraken OHLC result")?;
        let (_, series) = result
            .iter()
            .find(|(key, _)| *key != "last")
            .context("missing Kraken FX series")?;
        let mut candles = Vec::new();
        for row in records(series)? {
            let stamp = integer(&row[0])
                .and_then(|stamp| stamp.checked_mul(1000))
                .context("invalid FX timestamp")?;
            let close = crate::sim::json_f64(&row[4])
                .filter(|p| p.is_finite() && *p > 0.0)
                .context("invalid FX close")?;
            if (start..end).contains(&stamp) {
                candles.push(json!({"ts":stamp,"close":close}));
            }
        }
        let status = if candles.len() == ((end - start) / HOUR_MS) as usize {
            "COMPLETE"
        } else {
            "INVALID_DECLARED_GAP"
        };
        write_new_json(
            &out.join(format!("fx_{}.json", name.to_lowercase())),
            &json!({"pair":name,"source":source,"coverage_status":status,"candles":candles,"window_start_ms":start,"window_end_ms":end}),
        )?;
    }
    Ok(out.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitget_page_boundary_keeps_the_preceding_hour_reachable() {
        let oldest = 41 * HOUR_MS;
        assert_eq!(
            bitget_previous_page_end(oldest, 240 * HOUR_MS).unwrap(),
            oldest
        );
        assert!(bitget_previous_page_end(oldest, oldest).is_err());
    }

    #[test]
    fn trim_preserves_missing_hours_and_excludes_end() {
        let rows = vec![
            json!({"ts":3}),
            json!({"ts":1}),
            json!({"ts":1}),
            json!({"ts":4}),
        ];
        let filtered = trim(rows, |r| &r["ts"], 1, 4).unwrap();
        assert_eq!(filtered, vec![json!({"ts":1}), json!({"ts":3})]);
    }

    #[test]
    fn settlement_coverage_requires_every_scheduled_hour() {
        use crate::funding::covers_window;
        let hours: Vec<_> = (0..24).map(|n| n * HOUR_MS + 12).collect();
        let mut missing = hours.clone();
        missing.remove(12);
        assert!(covers_window(&hours, Some(1.), 0, DAY_MS));
        assert!(!covers_window(&missing, Some(1.), 0, DAY_MS));
        assert!(!covers_window(&[], Some(1.), 0, DAY_MS));
        assert!(covers_window(
            &[0, 8 * HOUR_MS, 16 * HOUR_MS],
            Some(8.),
            0,
            DAY_MS
        ));
        let early: Vec<_> = (1..=24).map(|n| n * HOUR_MS - 5).collect();
        assert!(covers_window(&early, Some(1.), HOUR_MS, 25 * HOUR_MS));
        assert!(!covers_window(&[5 * HOUR_MS], Some(8.), 0, 4 * HOUR_MS));
    }

    #[test]
    fn new_archive_cannot_replace_an_existing_file() {
        let folder = report_directory(&std::env::temp_dir()).unwrap();
        let path = folder.join("archive.json");
        write_new_json(&path, &json!({"original":true})).unwrap();
        assert!(write_new_json(&path, &json!({"original":false})).is_err());
        assert_eq!(
            serde_json::from_reader::<_, Value>(File::open(&path).unwrap()).unwrap()["original"],
            true
        );
        fs::remove_dir_all(folder).unwrap();
    }
}
