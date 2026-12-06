//! Public HTTP only. Auth headers are refused. User-scoped exchange paths are refused.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::time::Duration;

pub const UA: &str = "hl-okx-arb-paper/0.1 (public market data only)";

const FORBIDDEN_HEADER_PREFIXES: &[&str] = &["OK-ACCESS-", "HL-API", "AUTHORIZATION", "X-API"];
const BLOCKED_URL_PARTS: &[&str] = &[
    "/api/v5/account",
    "/api/v5/trade",
    "/api/v5/users",
    "/api/v5/asset",
];
const BLOCKED_HL_TYPES: &[&str] = &[
    "clearinghouseState",
    "userFunding",
    "userNonFundingLedgerUpdates",
    "userFills",
    "openOrders",
    "frontendOpenOrders",
    "orderStatus",
    "userRateLimit",
];

pub fn assert_public_header(name: &str) -> Result<()> {
    let upper = name.to_uppercase();
    if FORBIDDEN_HEADER_PREFIXES
        .iter()
        .any(|p| upper.starts_with(p) || upper == *p)
    {
        bail!("refusing to send auth header {name}");
    }
    Ok(())
}

pub fn assert_public_url(url: &str) -> Result<()> {
    let lower = url.to_lowercase();
    if BLOCKED_URL_PARTS
        .iter()
        .any(|p| lower.contains(&p.to_lowercase()))
    {
        bail!("blocked non-public path {url}");
    }
    Ok(())
}

pub fn assert_public_hl(body: &Value) -> Result<()> {
    if let Some(kind) = body.get("type").and_then(|v| v.as_str()) {
        if BLOCKED_HL_TYPES.contains(&kind) {
            bail!("blocked non-public or user-scoped info type {kind}");
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct PublicClient {
    inner: reqwest::blocking::Client,
}

impl PublicClient {
    pub fn new() -> Result<Self> {
        assert_public_header("User-Agent")?;
        assert_public_header("Accept")?;
        let inner = reqwest::blocking::Client::builder()
            .user_agent(UA)
            .build()
            .context("build public http client")?;
        Ok(Self { inner })
    }

    pub fn get_json(&self, url: &str, timeout: Duration) -> Result<Value> {
        assert_public_url(url)?;
        let resp = self
            .inner
            .get(url)
            .header("Accept", "application/json")
            .timeout(timeout)
            .send()
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            bail!(
                "HTTP {status} {url} {}",
                text.chars().take(400).collect::<String>()
            );
        }
        serde_json::from_str(&text).with_context(|| format!("json {url}"))
    }

    pub fn post_json(&self, url: &str, body: &Value, timeout: Duration) -> Result<Value> {
        assert_public_url(url)?;
        assert_public_hl(body)?;
        let resp = self
            .inner
            .post(url)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .timeout(timeout)
            .json(body)
            .send()
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            bail!(
                "HTTP {status} {url} {}",
                text.chars().take(400).collect::<String>()
            );
        }
        serde_json::from_str(&text).with_context(|| format!("json {url}"))
    }

    pub fn probe(&self, url: &str, timeout: Duration) -> Value {
        if let Err(error) = assert_public_url(url) {
            return json_probe(url, None, 0, "", "", Some(error.to_string()));
        }
        let sent = self
            .inner
            .get(url)
            .header("Accept", "application/json,text/html")
            .timeout(timeout)
            .send();
        match sent {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let bytes = resp.bytes().unwrap_or_default();
                let take = bytes.iter().take(4000).copied().collect::<Vec<_>>();
                let text = String::from_utf8_lossy(&take);
                let lowered = text.to_lowercase();
                json_probe(url, Some(status as i64), take.len(), &lowered, &text, None)
            }
            Err(err) => {
                let status = err.status().map(|s| s.as_u16() as i64);
                json_probe(url, status, 0, "", "", Some(err.to_string()))
            }
        }
    }
}

fn json_probe(
    url: &str,
    status: Option<i64>,
    n: usize,
    lowered: &str,
    text: &str,
    error: Option<String>,
) -> Value {
    let waf = lowered.contains("awswaf") || lowered.contains("challenge.js");
    let looks =
        lowered.contains("taker") && text.contains("0.0") && n > 200 && !lowered.contains("awswaf");
    serde_json::json!({
        "url": url,
        "status": status,
        "body_bytes_read": n,
        "waf_challenge": waf,
        "looks_like_taker_schedule": looks,
        "error": error.map(|e| e.chars().take(180).collect::<String>()),
    })
}
