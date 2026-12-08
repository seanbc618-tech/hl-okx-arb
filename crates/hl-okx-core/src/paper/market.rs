use crate::config::{active_coins, Config, SymbolSpec};
use crate::http::PublicClient;
use crate::signals::Snapshot;
use crate::types::{Book, Level};
use anyhow::{anyhow, ensure, Context, Result};
use chrono::Utc;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::mpsc,
    time::{Duration, Instant},
};

pub const HL: &str = "https://api.hyperliquid.xyz/info";
pub const OKX: &str = "https://www.okx.com/api/v5";
pub struct Request {
    pub name: String,
    pub url: String,
    pub body: Option<Value>,
}
impl Request {
    // Keep the owning signature for existing callers.
    #[allow(clippy::needless_pass_by_value)]
    pub fn okx(name: &str, path: String) -> Self {
        Self {
            name: name.into(),
            url: format!("{OKX}/{path}"),
            body: None,
        }
    }
    pub fn hl(name: &str, body: Value) -> Self {
        Self {
            name: name.into(),
            url: HL.into(),
            body: Some(body),
        }
    }
    pub fn send(&self, http: &PublicClient, timeout: Duration) -> Result<Value> {
        if let Some(b) = &self.body {
            return http.post_json(&self.url, b, timeout);
        }
        let v = http.get_json(&self.url, timeout)?;
        ensure!(v["code"] == "0", "OKX {}: {}", v["code"], v["msg"]);
        Ok(v)
    }
}
pub(crate) fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|x| x.is_finite())
}
pub fn integer(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}
#[derive(Default)]
pub struct MarketCache {
    meta: Option<Sample>,
    tiers: BTreeMap<String, Sample>,
}
struct Sample {
    raw: Value,
    sent: i64,
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Market {
    pub snap: Snapshot,
    pub okx_tiers: Vec<Value>,
    pub hl_tiers: Vec<Value>,
    pub settled_okx: BTreeMap<i64, f64>,
    pub settled_hl: BTreeMap<i64, f64>,
    pub previous_okx_time: Option<i64>,
    pub okx_mark_ms: Option<i64>,
    pub hl_oracle_ms: Option<i64>,
}
pub type Markets = BTreeMap<String, Market>;
fn price(value: &Value, field: &str) -> Result<f64> {
    number(value)
        .filter(|p| *p > 0.0)
        .with_context(|| format!("invalid {field}"))
}

fn rate(value: &Value, field: &str) -> Result<Option<f64>> {
    if value.is_null() || value.as_str() == Some("") {
        return Ok(None);
    }
    Ok(Some(
        number(value).with_context(|| format!("invalid {field}"))?,
    ))
}

fn timestamp(value: &Value, now: i64, past: i64, future: i64, field: &str) -> Result<Option<i64>> {
    if value.is_null() || value.as_str() == Some("") {
        return Ok(None);
    }
    let ts = integer(value).with_context(|| format!("invalid {field}"))?;
    ensure!(
        (now.saturating_sub(past)..=now.saturating_add(future)).contains(&ts),
        "{field} out of range"
    );
    Ok(Some(ts))
}

fn validate_meta(
    sample: &Sample,
    symbols: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<()> {
    let universe = sample.raw[0]["universe"]
        .as_array()
        .context("missing HL universe")?;
    let contexts = sample.raw[1].as_array().context("missing HL contexts")?;
    ensure!(
        !universe.is_empty() && universe.len() == contexts.len(),
        "incomplete HL metadata"
    );
    for symbol in symbols {
        let symbol = symbol.as_ref();
        let index = universe
            .iter()
            .position(|item| item["name"] == symbol)
            .with_context(|| format!("missing HL metadata for {symbol}"))?;
        let context = contexts.get(index).context("missing HL asset context")?;
        price(&context["oraclePx"], "HL oracle")?;
        price(&context["markPx"], "HL mark")?;
        rate(&context["funding"], "HL funding rate")?;
    }
    Ok(())
}

fn book(data: &Value, okx: bool, ct: f64, sent: i64) -> Result<Book> {
    let sides = if okx {
        [&data["data"][0]["bids"], &data["data"][0]["asks"]]
    } else {
        [&data["levels"][0], &data["levels"][1]]
    };
    let levels = |rows: &Value| -> Result<Vec<Level>> {
        rows.as_array()
            .context("missing book levels")?
            .iter()
            .map(|r| {
                let (p, q) = if okx {
                    (&r[0], &r[1])
                } else {
                    (&r["px"], &r["sz"])
                };
                let px = number(p).context("bad price")?;
                let sz_base = number(q).context("bad size")? * ct;
                ensure!(
                    px > 0.0 && sz_base > 0.0 && sz_base.is_finite(),
                    "invalid level"
                );
                Ok(Level { px, sz_base })
            })
            .collect()
    };
    let b = Book {
        bids: levels(sides[0])?,
        asks: levels(sides[1])?,
        ts_ms: Some(
            timestamp(
                if okx {
                    &data["data"][0]["ts"]
                } else {
                    &data["time"]
                },
                sent,
                60_000,
                5_000,
                "book timestamp",
            )?
            .context("missing book timestamp")?,
        ),
        request_sent_ms: Some(sent),
    };
    ensure!(
        b.bid().context("empty bids")? <= b.ask().context("empty asks")?,
        "crossed book"
    );
    Ok(b)
}
fn assemble(
    coin: &str,
    spec: &SymbolSpec,
    now: i64,
    parts: &BTreeMap<(String, String), Sample>,
    meta: &Sample,
    tiers: &Value,
    fx: f64,
) -> Result<Market> {
    let get = |key: &str| {
        parts
            .get(&(coin.into(), key.into()))
            .with_context(|| format!("missing {key}"))
    };
    let ob = get("books")?;
    let hb = get("hl_book")?;
    let ob = book(&ob.raw, true, spec.okx_ct_val, ob.sent)?;
    let hb = book(&hb.raw, false, 1., hb.sent)?;
    let meta_raw = &meta.raw;
    let idx = meta_raw[0]["universe"]
        .as_array()
        .context("missing HL universe")?
        .iter()
        .position(|s| s["name"] == spec.hl_coin)
        .context("missing HL contract")?;
    let spec_h = &meta_raw[0]["universe"][idx];
    let ctx = &meta_raw[1][idx];
    let id = integer(&spec_h["marginTableId"]);
    let ht = meta_raw[0]["marginTables"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| id.is_some() && integer(&r[0]) == id))
        .and_then(|r| r[1]["marginTiers"].as_array())
        .cloned()
        .or_else(|| {
            id.filter(|n| *n > 0 && *n < 50)
                .or_else(|| integer(&spec_h["maxLeverage"]))
                .map(|l| vec![json!({"lowerBound":"0.0","maxLeverage":l})])
        })
        .context("missing HL tiers")?;
    let row =
        |k: &str| -> Result<&Value> { get(k)?.raw["data"].get(0).context("empty OKX response") };
    let fr = row("funding")?;
    let schedule = |field: &str| timestamp(&fr[field], now, 7 * 86_400_000, 86_400_000, field);
    let ft = schedule("fundingTime")?;
    let next = schedule("nextFundingTime")?;
    let previous = schedule("prevFundingTime")?;
    let interval = ft
        .and_then(|ft| {
            next.map(|n| n - ft)
                .filter(|d| *d > 0)
                .or_else(|| previous.map(|p| ft - p))
        })
        .filter(|d| *d > 0)
        .map(|d| d as f64 / 3600000.);
    let (okx_bid, okx_ask, hl_bid, hl_ask) = (
        ob.bid().context("missing OKX bid")?,
        ob.ask().context("missing OKX ask")?,
        hb.bid().context("missing HL bid")?,
        hb.ask().context("missing HL ask")?,
    );
    let snap = Snapshot {
        coin: coin.into(),
        ts_ms: now,
        okx_bid,
        okx_ask,
        okx_mid: okx_bid / 2. + okx_ask / 2.,
        hl_bid,
        hl_ask,
        hl_mid: hl_bid / 2. + hl_ask / 2.,
        okx_book: ob,
        hl_book: hb,
        okx_index: Some(price(&row("index")?["idxPx"], "OKX index")?),
        okx_mark: Some(price(&row("mark")?["markPx"], "OKX mark")?),
        hl_oracle: Some(price(&ctx["oraclePx"], "HL oracle")?),
        hl_mark: Some(price(&ctx["markPx"], "HL mark")?),
        okx_funding_rate: rate(&fr["fundingRate"], "OKX funding rate")?,
        okx_funding_time_ms: ft,
        okx_interval_hours: interval,
        hl_funding_hourly: rate(&ctx["funding"], "HL funding rate")?,
        usdc_usdt_mid: Some(fx),
    };
    Ok(Market {
        snap,
        previous_okx_time: previous,
        okx_mark_ms: timestamp(
            &row("mark")?["ts"],
            now,
            60_000,
            5_000,
            "OKX mark timestamp",
        )?,
        hl_oracle_ms: Some(meta.sent),
        settled_okx: {
            let mut rates = BTreeMap::new();
            if fr["settState"] == "settled" {
                if let (Some(t), Some(r)) = (
                    previous,
                    rate(&fr["settFundingRate"], "OKX settled funding rate")?,
                ) {
                    rates.insert(t, r);
                }
            }
            if let Ok(history) = get("settlements") {
                for row in history.raw["data"].as_array().into_iter().flatten() {
                    if let (Some(t), Some(r)) =
                        (integer(&row["fundingTime"]), number(&row["realizedRate"]))
                    {
                        rates.insert(t, r);
                    }
                }
            }
            rates
        },
        settled_hl: {
            const SLOT_JITTER_MS: u64 = 300_000;
            let mut rates = BTreeMap::new();
            if let Ok(history) = get("hl_settlements") {
                for row in history.raw.as_array().into_iter().flatten() {
                    if let (Some(t), Some(r)) = (integer(&row["time"]), number(&row["fundingRate"]))
                    {
                        let slot = (t + crate::timeutil::HOUR_MS / 2)
                            .div_euclid(crate::timeutil::HOUR_MS)
                            * crate::timeutil::HOUR_MS;
                        if t.abs_diff(slot) <= SLOT_JITTER_MS {
                            rates.insert(slot, r);
                        }
                    }
                }
            }
            rates
        },
        okx_tiers: tiers["data"]
            .as_array()
            .context("missing OKX tiers")?
            .clone(),
        hl_tiers: ht,
    })
}
fn hl_mark_mid_diverged(markets: &Markets, limit_bps: f64) -> bool {
    markets.values().any(|m| {
        let s = &m.snap;
        s.hl_mid > 0.0
            && s.hl_mark
                .is_some_and(|mark| ((mark - s.hl_mid) / s.hl_mid * 10_000.0).abs() > limit_bps)
    })
}

impl MarketCache {
    pub fn poll(
        &mut self,
        cfg: &Config,
        http: &PublicClient,
        timeout: Duration,
        settlement_coins: &std::collections::BTreeSet<String>,
    ) -> Result<(Markets, Vec<String>)> {
        let now = Utc::now().timestamp_millis();
        let mut jobs = vec![(
            String::new(),
            Request::okx("fx", "market/ticker?instId=USDC-USDT".into()),
        )];
        let mut meta_refreshed = false;
        if self
            .meta
            .as_ref()
            .is_none_or(|s| now - s.sent >= cfg.risk.hl_meta_refresh_ms)
        {
            jobs.push((
                String::new(),
                Request::hl("meta", json!({"type":"metaAndAssetCtxs"})),
            ));
            meta_refreshed = true;
        }
        let coins: Vec<_> = active_coins(cfg)
            .into_iter()
            .filter(|coin| !crate::universe::is_banned_from_cfg(coin, cfg))
            .filter(|coin| {
                cfg.specs.get(coin).is_none_or(|spec| {
                    !crate::universe::is_banned_from_cfg(&spec.okx_inst_id, cfg)
                        && !crate::universe::is_banned_from_cfg(&spec.hl_coin, cfg)
                })
            })
            .collect();
        let validate_market_meta = |sample: &Sample| {
            validate_meta(
                sample,
                coins
                    .iter()
                    .map(|coin| {
                        cfg.specs
                            .get(coin)
                            .map(|spec| spec.hl_coin.as_str())
                            .context("missing symbol spec")
                    })
                    .collect::<Result<Vec<_>>>()?,
            )
        };
        for coin in &coins {
            let spec = cfg.specs.get(coin).context("missing symbol spec")?;
            let inst = &spec.okx_inst_id;
            let uly = inst.trim_end_matches("-SWAP");
            let mut endpoints = vec![
                Request::okx("books", format!("market/books?instId={inst}&sz=25")),
                Request::okx("index", format!("market/index-tickers?instId={uly}")),
                Request::okx(
                    "mark",
                    format!("public/mark-price?instType=SWAP&instId={inst}"),
                ),
                Request::okx("funding", format!("public/funding-rate?instId={inst}")),
                Request::hl("hl_book", json!({"type":"l2Book","coin":spec.hl_coin})),
            ];
            if self
                .tiers
                .get(coin)
                .is_none_or(|s| now - s.sent >= cfg.risk.okx_tiers_refresh_ms)
            {
                self.tiers.remove(coin);
                endpoints.push(Request::okx(
                    "tiers",
                    format!("public/position-tiers?instType=SWAP&tdMode=isolated&uly={uly}"),
                ));
            }
            if settlement_coins.contains(coin) {
                endpoints.push(Request::okx(
                    "settlements",
                    format!("public/funding-rate-history?instId={inst}&limit=100"),
                ));
                endpoints.push(Request::hl(
                    "hl_settlements",
                    json!({
                        "type": "fundingHistory",
                        "coin": spec.hl_coin,
                        "startTime": now.saturating_sub(48 * crate::timeutil::HOUR_MS),
                        "endTime": now.saturating_add(60_000),
                    }),
                ));
            }
            jobs.extend(endpoints.into_iter().map(|r| (coin.clone(), r)));
        }
        let (tx, rx) = mpsc::channel();
        let deadline = Instant::now() + timeout;
        let mut pending = std::collections::BTreeSet::new();
        for (coin, req) in jobs {
            let key = (coin, req.name.clone());
            pending.insert(key.clone());
            let tx = tx.clone();
            let http = http.clone();
            std::thread::spawn(move || {
                let sent = Utc::now().timestamp_millis();
                let remaining = deadline.saturating_duration_since(Instant::now());
                let res = if remaining.is_zero() {
                    Err(anyhow!("poll deadline"))
                } else {
                    req.send(&http, remaining).map(|raw| Sample { raw, sent })
                };
                let _ = tx.send((key, res));
            });
        }
        drop(tx);
        let mut parts = BTreeMap::new();
        let mut errors = Vec::new();
        while !pending.is_empty() {
            let Ok(((coin, name), res)) =
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            else {
                break;
            };
            pending.remove(&(coin.clone(), name.clone()));
            match res {
                Ok(s) if name == "meta" => match validate_market_meta(&s) {
                    Ok(()) => self.meta = Some(s),
                    Err(error) => errors.push(format!("meta: {error:#}")),
                },
                Ok(s) if name == "tiers" => {
                    self.tiers.insert(coin, s);
                }
                Ok(s) => {
                    parts.insert((coin, name), s);
                }
                Err(e) => errors.push(format!("{coin} {name}: {e:#}")),
            }
        }
        errors.extend(
            pending
                .into_iter()
                .map(|(c, n)| format!("{c} {n}: poll deadline")),
        );
        let fx = parts.get(&(String::new(), "fx".into())).and_then(|s| {
            let r = &s.raw["data"][0];
            let b = number(&r["bidPx"])?;
            let a = number(&r["askPx"])?;
            (a >= b && b > 0.).then_some(a / 2. + b / 2.)
        });
        let assemble_all = |meta: Option<&Sample>,
                            tiers: &BTreeMap<String, Sample>,
                            errors: &mut Vec<String>,
                            label: &str| {
            let mut out = BTreeMap::new();
            for coin in &coins {
                let parsed = (|| {
                    assemble(
                        coin,
                        cfg.specs.get(coin).context("missing symbol spec")?,
                        now,
                        &parts,
                        meta.context("missing meta")?,
                        &tiers.get(coin).context("missing tiers")?.raw,
                        fx.context("missing FX")?,
                    )
                })();
                match parsed {
                    Ok(m) => {
                        out.insert(coin.clone(), m);
                    }
                    Err(e) => errors.push(format!("{coin}{label}: {e}")),
                }
            }
            out
        };
        let mut markets = assemble_all(
            self.meta
                .as_ref()
                .filter(|s| now - s.sent < cfg.risk.hl_meta_refresh_ms),
            &self.tiers,
            &mut errors,
            "",
        );
        // When spot moves > mark_mid_diverge_halt_bps within the 60s meta cache window, refresh
        // metaAndAssetCtxs on demand so fresh l2Book mids are checked against a fresh HL mark.
        if !meta_refreshed && hl_mark_mid_diverged(&markets, cfg.risk.mark_mid_diverge_halt_bps) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining > Duration::from_millis(500) {
                let sent = Utc::now().timestamp_millis();
                match Request::hl("meta", json!({"type":"metaAndAssetCtxs"})).send(http, remaining)
                {
                    Ok(raw) => {
                        let candidate = Sample { raw, sent };
                        match validate_market_meta(&candidate) {
                            Ok(()) => {
                                let updated = assemble_all(
                                    Some(&candidate),
                                    &self.tiers,
                                    &mut errors,
                                    " (meta_refresh)",
                                );
                                if !updated.is_empty()
                                    && markets.keys().all(|coin| updated.contains_key(coin))
                                {
                                    self.meta = Some(candidate);
                                    markets = updated;
                                } else {
                                    errors.push(
                                        "meta_refresh: incomplete replacement snapshots".into(),
                                    );
                                }
                            }
                            Err(error) => errors.push(format!("meta_refresh: {error:#}")),
                        }
                    }
                    Err(e) => errors.push(format!(" meta_refresh: {e:#}")),
                }
            }
        }
        Ok((markets, errors))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn market_with_hl(mid: f64, mark: Option<f64>) -> Market {
        let book = Book {
            bids: vec![Level {
                px: mid,
                sz_base: 10.0,
            }],
            asks: vec![Level {
                px: mid,
                sz_base: 10.0,
            }],
            ts_ms: Some(1_000),
            request_sent_ms: Some(1_000),
        };
        Market {
            snap: Snapshot {
                coin: "BTC".into(),
                ts_ms: 1_000,
                okx_bid: mid,
                okx_ask: mid,
                okx_mid: mid,
                okx_index: Some(mid),
                okx_mark: Some(mid),
                hl_bid: mid,
                hl_ask: mid,
                hl_mid: mid,
                hl_oracle: mark,
                hl_mark: mark,
                okx_book: book.clone(),
                hl_book: book,
                okx_funding_rate: Some(0.0),
                okx_funding_time_ms: None,
                okx_interval_hours: Some(8.0),
                hl_funding_hourly: Some(0.0),
                usdc_usdt_mid: Some(1.0),
            },
            settled_okx: BTreeMap::new(),
            settled_hl: BTreeMap::new(),
            previous_okx_time: None,
            okx_mark_ms: Some(1_000),
            hl_oracle_ms: Some(1_000),
            okx_tiers: vec![],
            hl_tiers: vec![],
        }
    }

    #[test]
    fn invalid_levels_prices_and_exchange_times_fail_closed() {
        let now = 1_800_000_000_000i64;
        for value in [json!("NaN"), json!("abc"), json!(0), json!(-1)] {
            assert!(price(&value, "mark").is_err());
            assert!(book(
                &json!({"data":[{"ts":now,"bids":[[value,1]],"asks":[[101,1]]}]}),
                true,
                1.,
                now
            )
            .is_err());
            assert!(book(
                &json!({"time":now,"levels":[[{"px":99,"sz":value}],[{"px":101,"sz":1}]]}),
                false,
                1.,
                now
            )
            .is_err());
        }
        assert!(book(&json!({"data":[]}), true, 1., now).is_err());
        assert!(book(&json!({"time":now,"levels":[[],[]]}), false, 1., now).is_err());
        for ts in [i64::MIN, i64::MAX, now - 60001, now + 5001] {
            let raw = json!({"time":ts,"levels":[[{"px":99,"sz":1}],[{"px":101,"sz":1}]]});
            assert!(book(&raw, false, 1., now)
                .err()
                .unwrap()
                .to_string()
                .contains("out of range"));
        }
        assert!(rate(&json!("NaN"), "funding").is_err());
        assert_eq!(rate(&Value::Null, "funding").unwrap(), None);
        assert!(validate_meta(
            &Sample {
                raw: json!([{"universe":[{"name":"BTC"}]},[]]),
                sent: now
            },
            ["BTC"]
        )
        .is_err());
    }

    #[test]
    fn hl_mark_mid_diverged_detects_only_above_limit() {
        let mut ok = Markets::new();
        ok.insert("BTC".into(), market_with_hl(100.0, Some(100.14)));
        assert!(!hl_mark_mid_diverged(&ok, 15.0));

        let mut stale = Markets::new();
        stale.insert("BTC".into(), market_with_hl(100.0, Some(100.16)));
        assert!(hl_mark_mid_diverged(&stale, 15.0));

        let mut missing = Markets::new();
        missing.insert("BTC".into(), market_with_hl(100.0, None));
        assert!(!hl_mark_mid_diverged(&missing, 15.0));
    }
}
