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
                ensure!(px > 0.0 && sz_base > 0.0, "invalid level");
                Ok(Level { px, sz_base })
            })
            .collect()
    };
    let b = Book {
        bids: levels(sides[0])?,
        asks: levels(sides[1])?,
        ts_ms: integer(if okx {
            &data["data"][0]["ts"]
        } else {
            &data["time"]
        }),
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
    let ft = integer(&fr["fundingTime"]);
    let interval = ft
        .and_then(|ft| {
            integer(&fr["nextFundingTime"])
                .map(|n| n - ft)
                .filter(|d| *d > 0)
                .or_else(|| integer(&fr["prevFundingTime"]).map(|p| ft - p))
        })
        .filter(|d| *d > 0)
        .map(|d| d as f64 / 3600000.);
    let (okx_bid, okx_ask, hl_bid, hl_ask) = (
        ob.bid().unwrap(),
        ob.ask().unwrap(),
        hb.bid().unwrap(),
        hb.ask().unwrap(),
    );
    let snap = Snapshot {
        coin: coin.into(),
        ts_ms: now,
        okx_bid,
        okx_ask,
        okx_mid: (okx_bid + okx_ask) / 2.,
        hl_bid,
        hl_ask,
        hl_mid: (hl_bid + hl_ask) / 2.,
        okx_book: ob,
        hl_book: hb,
        okx_index: number(&row("index")?["idxPx"]),
        okx_mark: number(&row("mark")?["markPx"]).filter(|p| *p > 0.),
        hl_oracle: number(&ctx["oraclePx"]),
        hl_mark: number(&ctx["markPx"]),
        okx_funding_rate: number(&fr["fundingRate"]),
        okx_funding_time_ms: ft,
        okx_interval_hours: interval,
        hl_funding_hourly: number(&ctx["funding"]),
        usdc_usdt_mid: Some(fx),
    };
    Ok(Market {
        snap,
        previous_okx_time: integer(&fr["prevFundingTime"]),
        okx_mark_ms: integer(&row("mark")?["ts"]),
        hl_oracle_ms: Some(meta.sent),
        settled_okx: {
            let mut rates = BTreeMap::new();
            if fr["settState"] == "settled" {
                if let (Some(t), Some(r)) = (
                    integer(&fr["prevFundingTime"]),
                    number(&fr["settFundingRate"]),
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
        if self
            .meta
            .as_ref()
            .is_none_or(|s| now - s.sent >= cfg.risk.hl_meta_refresh_ms)
        {
            jobs.push((
                String::new(),
                Request::hl("meta", json!({"type":"metaAndAssetCtxs"})),
            ));
            self.meta = None;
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
                Ok(s) if name == "meta" => self.meta = Some(s),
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
            (a >= b && b > 0.).then_some((a + b) / 2.)
        });
        let mut markets = BTreeMap::new();
        for coin in coins {
            let parsed = (|| {
                assemble(
                    &coin,
                    &cfg.specs[&coin],
                    now,
                    &parts,
                    self.meta.as_ref().context("missing meta")?,
                    &self.tiers.get(&coin).context("missing tiers")?.raw,
                    fx.context("missing FX")?,
                )
            })();
            match parsed {
                Ok(m) => {
                    markets.insert(coin, m);
                }
                Err(e) => errors.push(format!("{coin}: {e}")),
            }
        }
        Ok((markets, errors))
    }
}
