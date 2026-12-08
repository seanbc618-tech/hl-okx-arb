//! Public research evidence, archived independently from historical reports.
use crate::{
    config::Config,
    download::write_new_json,
    http::PublicClient,
    paper::market::{integer, number, Request},
    timeutil::{clocks, median, DAY_MS},
    universe::is_banned_from_cfg,
};
use anyhow::{Context, Result};
use chrono::Utc;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

fn archive(http: &PublicClient, request: &Request, dir: &Path) -> Result<Value> {
    let value = request.send(http, Duration::from_secs(12))?;
    write_new_json(
        &dir.join(format!("{}.json", request.name)),
        &json!({
            "fetched":clocks(Utc::now().timestamp_millis()),"source":request.url,
            "request":request.body,"payload":value
        }),
    )?;
    Ok(value)
}

fn hl_universe(meta: &Value) -> Result<&[Value]> {
    meta.get(0)
        .and_then(|head| head.get("universe"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .context("missing HL universe")
}

pub fn collect(cfg: &Config, dir: &Path) -> Result<()> {
    let http = PublicClient::new()?;
    let instruments = archive(
        &http,
        &Request::okx(
            "okx_instruments_swap_raw",
            "public/instruments?instType=SWAP".into(),
        ),
        dir,
    )?;
    let tickers = archive(
        &http,
        &Request::okx(
            "okx_tickers_swap_raw",
            "market/tickers?instType=SWAP".into(),
        ),
        dir,
    )?;
    let meta = archive(
        &http,
        &Request::hl(
            "hl_metaAndAssetCtxs_raw",
            json!({"type":"metaAndAssetCtxs"}),
        ),
        dir,
    )?;
    let mut errors = Vec::new();
    for request in [
        Request::okx(
            "okx_usdc_usdt_ticker",
            "market/ticker?instId=USDC-USDT".into(),
        ),
        Request::hl(
            "hl_predictedFundings_raw",
            json!({"type":"predictedFundings"}),
        ),
    ] {
        let name = request.name.clone();
        if let Err(err) = archive(&http, &request, dir) {
            errors.push(format!("{name}: {err:#}"));
        }
    }
    let okx: BTreeSet<_> = instruments["data"]
        .as_array()
        .context("missing OKX instruments")?
        .iter()
        .filter(|row| row["state"] == "live" && row["ctType"] == "linear")
        .filter_map(|row| row["instId"].as_str()?.strip_suffix("-USDT-SWAP"))
        .filter(|coin| !is_banned_from_cfg(coin, cfg))
        .collect();
    let hl: BTreeSet<_> = hl_universe(&meta)?
        .iter()
        .filter(|row| row["isDelisted"] != true)
        .filter_map(|row| row["name"].as_str())
        .filter(|coin| !is_banned_from_cfg(coin, cfg))
        .collect();
    let overlap: Vec<_> = okx.intersection(&hl).copied().collect();
    let volume: BTreeMap<_, _> = tickers["data"]
        .as_array()
        .context("missing OKX tickers")?
        .iter()
        .filter_map(|row| {
            Some((
                row["instId"].as_str()?.strip_suffix("-USDT-SWAP")?,
                number(&row["volCcy24h"])? * number(&row["last"])?,
            ))
        })
        .collect();
    const SEED: &[&str] = &[
        "BTC", "ETH", "SOL", "XRP", "DOGE", "SUI", "LINK", "AVAX", "BNB", "ADA", "DOT", "LTC",
        "BCH", "UNI", "AAVE", "TON", "TRX", "NEAR", "APT", "ARB", "OP", "PEPE", "WIF", "ENA",
        "HYPE", "TAO", "FIL", "ATOM", "INJ", "SEI", "TIA", "JUP", "WLD", "ONDO", "PENDLE", "CRV",
        "MKR", "LDO",
    ];
    let mut focus: Vec<_> = SEED
        .iter()
        .copied()
        .filter(|coin| overlap.contains(coin))
        .collect();
    let mut rest: Vec<_> = overlap
        .iter()
        .copied()
        .filter(|coin| !focus.contains(coin))
        .collect();
    rest.sort_by(|a, b| {
        volume
            .get(b)
            .copied()
            .unwrap_or_default()
            .total_cmp(&volume.get(a).copied().unwrap_or_default())
    });
    focus.extend(rest.into_iter().take(16usize.saturating_sub(focus.len())));
    let end = Utc::now().timestamp_millis();
    let start = end - 7 * DAY_MS;
    let fetched = clocks(end);
    write_new_json(
        &dir.join("universe_overlap.json"),
        &json!({"fetched":fetched,"okx_usdt_swap_live":okx,"hl_perps":hl,"overlap":overlap,"focus":focus}),
    )?;
    let mut per_coin = Vec::new();
    let mut history = Map::new();
    let mut unit = Map::new();
    for coin in focus {
        let inst = format!("{coin}-USDT-SWAP");
        let underlying = format!("{coin}-USDT");
        let endpoints = [
            Request::okx("okx_funding", format!("public/funding-rate?instId={inst}")),
            Request::okx(
                "okx_mark",
                format!("public/mark-price?instType=SWAP&instId={inst}"),
            ),
            Request::okx(
                "okx_index",
                format!("market/index-tickers?instId={underlying}"),
            ),
            Request::okx(
                "okx_open_interest",
                format!("public/open-interest?instType=SWAP&instId={inst}"),
            ),
            Request::okx("okx_book", format!("market/books?instId={inst}&sz=25")),
            Request::hl("hl_book", json!({"type":"l2Book","coin":coin})),
        ];
        let mut row = json!({"coin":coin,"okx_instId":inst,"hl_coin":coin});
        for request in endpoints {
            match request.send(&http, Duration::from_secs(12)) {
                Ok(value) => {
                    row[&request.name] =
                        json!({"fetched":clocks(Utc::now().timestamp_millis()),"payload":value});
                }
                Err(error) => errors.push(format!("{coin} {}: {error:#}", request.name)),
            }
        }
        per_coin.push(row);
        if history.len() >= 12 {
            continue;
        }
        let mut row = json!({"coin":coin,"start_ms":start,"end_ms":end});
        let okx = crate::download::okx_funding_window(&http, &inst, start, end);
        let hl = Request::hl(
            "hl_rows",
            json!({"type":"fundingHistory","coin":coin,"startTime":start,"endTime":end}),
        )
        .send(&http, Duration::from_secs(12))
        .and_then(|v| {
            crate::download::trim(
                v.as_array().context("missing HL funding rows")?.clone(),
                |r| &r["time"],
                start,
                end,
            )
        });
        for (key, result) in [("okx_rows", okx), ("hl_rows", hl)] {
            match result {
                Ok(records) => row[key] = Value::Array(records),
                Err(e) => errors.push(format!("{coin} {key}: {e:#}")),
            }
        }
        if let Some(samples) = row["hl_rows"].as_array() {
            let times: BTreeSet<_> = samples.iter().filter_map(|x| integer(&x["time"])).collect();
            let times: Vec<_> = times.into_iter().collect();
            let gaps: Vec<_> = times
                .windows(2)
                .map(|pair| pair[1].abs_diff(pair[0]) as f64 / 60_000.)
                .collect();
            let rates: Vec<_> = samples
                .iter()
                .filter_map(|x| number(&x["fundingRate"]))
                .map(f64::abs)
                .collect();
            unit.insert(coin.into(),json!({"n":samples.len(),"median_interval_min":median(&gaps),"p50_abs_rate":median(&rates),"latest_time":times.last()}));
        }
        history.insert(coin.into(), row);
    }
    for (name, doc) in [
        (
            "per_coin_live.json",
            json!({"fetched":fetched,"coins":per_coin,"errors":errors}),
        ),
        (
            "funding_history_7d.json",
            json!({"fetched":fetched,"start_ms":start,"end_ms":end,"coins":history,"errors":errors}),
        ),
        (
            "hl_funding_unit_check.json",
            json!({"fetched":fetched,"per_coin":unit}),
        ),
        (
            "collect_errors.json",
            json!({"fetched":fetched,"errors":errors}),
        ),
    ] {
        write_new_json(&dir.join(name), &doc)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_hl_metadata_returns_an_error() {
        for meta in [json!([]), json!([null]), json!([{"universe": {}}])] {
            assert!(hl_universe(&meta).is_err());
        }
        assert!(hl_universe(&json!([{"universe": []}])).unwrap().is_empty());
    }
}
