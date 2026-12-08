//! Public HTTP only. Auth headers are refused. User-scoped exchange paths are refused.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{
    io::Read,
    time::{Duration, Instant},
};

const MAX_BODY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ATTEMPTS: u32 = 3;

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
        Self::build(reqwest::blocking::Client::builder())
    }

    #[cfg(test)]
    fn new_no_proxy() -> Result<Self> {
        Self::build(reqwest::blocking::Client::builder().no_proxy())
    }

    fn build(builder: reqwest::blocking::ClientBuilder) -> Result<Self> {
        let inner = builder
            .user_agent(UA)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("build public http client")?;
        Ok(Self { inner })
    }

    pub fn get_json(&self, url: &str, timeout: Duration) -> Result<Value> {
        self.request_json(url, None, timeout)
    }

    pub fn post_json(&self, url: &str, body: &Value, timeout: Duration) -> Result<Value> {
        assert_public_hl(body)?;
        self.request_json(url, Some(body), timeout)
    }

    fn request_json(&self, url: &str, body: Option<&Value>, timeout: Duration) -> Result<Value> {
        assert_public_url(url)?;
        let start = Instant::now();
        let method = if body.is_some() {
            reqwest::Method::POST
        } else {
            reqwest::Method::GET
        };
        for attempt in 0..MAX_ATTEMPTS {
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                bail!("{method} {url}: timeout budget exhausted");
            }
            let request = self
                .inner
                .request(method.clone(), url)
                .header("Accept", "application/json")
                .timeout(remaining);
            let request = if let Some(body) = body {
                request.json(body)
            } else {
                request
            };
            let response = request.send().with_context(|| format!("{method} {url}"))?;
            let status = response.status();
            if !status.is_success() {
                if attempt + 1 < MAX_ATTEMPTS
                    && matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504)
                {
                    let backoff = Duration::from_millis(50 * (1 << attempt));
                    let delay = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(retry_after)
                        .filter(|d| *d <= Duration::from_secs(1))
                        .map_or(backoff, |d| d.max(backoff));
                    if delay < timeout.saturating_sub(start.elapsed()) {
                        drop(response);
                        std::thread::sleep(delay);
                        continue;
                    }
                }
                bail!("HTTP {status} {method} {url} (attempt {})", attempt + 1);
            }
            if response
                .content_length()
                .is_some_and(|n| n > MAX_BODY_BYTES)
            {
                bail!("HTTP {status} {method} {url}: response exceeds 32 MiB");
            }
            let mut bytes = Vec::new();
            response
                .take(MAX_BODY_BYTES + 1)
                .read_to_end(&mut bytes)
                .with_context(|| format!("HTTP {status} {method} {url}: read response body"))?;
            if bytes.len() as u64 > MAX_BODY_BYTES {
                bail!("HTTP {status} {method} {url}: response exceeds 32 MiB");
            }
            return serde_json::from_slice(&bytes)
                .with_context(|| format!("HTTP {status} {method} {url}: invalid JSON"));
        }
        bail!("HTTP {method} {url}: retry budget exhausted")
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
                let mut take = Vec::new();
                if let Err(error) = resp.take(4000).read_to_end(&mut take) {
                    return json_probe(
                        url,
                        Some(status as i64),
                        0,
                        "",
                        "",
                        Some(error.to_string()),
                    );
                }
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

fn retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some(
        (date.with_timezone(&chrono::Utc) - chrono::Utc::now())
            .to_std()
            .unwrap_or_default(),
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    fn mock(
        responses: Vec<(u16, &'static str, &'static str, Duration)>,
    ) -> (String, thread::JoinHandle<Vec<Instant>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/info", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut arrivals = Vec::new();
            let mut responses = responses.into_iter();
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        arrivals.push(Instant::now());
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(1)))
                            .unwrap();
                        for line in BufReader::new(&mut stream).lines() {
                            if line.unwrap().is_empty() {
                                break;
                            }
                        }
                        let (status, extra, body, delay) =
                            responses.next().unwrap_or((500, "", "{}", Duration::ZERO));
                        thread::sleep(delay);
                        let _=write!(stream,"HTTP/1.1 {status} Test\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{body}",body.len());
                        // Leave a short window to detect unexpected retries.
                        if status == 404 && responses.len() == 0 {
                            let check = Instant::now() + Duration::from_millis(150);
                            while Instant::now() < check {
                                if listener.accept().is_ok() {
                                    arrivals.push(Instant::now());
                                    break;
                                }
                                thread::sleep(Duration::from_millis(2));
                            }
                        }
                        if responses.len() == 0 {
                            return arrivals;
                        }
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(_) => return arrivals,
                }
            }
        });
        (url, worker)
    }

    #[test]
    fn retries_transient_statuses_with_bounded_delay() -> Result<()> {
        let client = PublicClient::new_no_proxy()?;
        for (status, header, min) in [
            (429, "Retry-After: 1\r\n", 1000),
            (503, "Retry-After: 999\r\n", 50),
        ] {
            let (url, worker) = mock(vec![
                (status, header, "{}", Duration::ZERO),
                (200, "", "{\"ok\":true}", Duration::ZERO),
            ]);
            assert_eq!(client.get_json(&url, Duration::from_secs(2))?["ok"], true);
            let times = worker.join().unwrap();
            assert_eq!(times.len(), 2);
            assert!(times[1] - times[0] >= Duration::from_millis(min - 5));
        }
        let (url, worker) = mock(vec![(503, "", "{}", Duration::ZERO); 3]);
        let err = client.get_json(&url, Duration::from_secs(2)).unwrap_err();
        assert!(err.to_string().contains("HTTP 503") && err.to_string().contains("attempt 3"));
        assert_eq!(worker.join().unwrap().len(), 3);
        Ok(())
    }

    #[test]
    fn permanent_status_and_bad_json_fail_immediately() -> Result<()> {
        let client = PublicClient::new_no_proxy()?;
        for (status, body, message) in [(404, "{}", "HTTP 404"), (200, "{", "invalid JSON")] {
            let (url, worker) = mock(vec![(status, "", body, Duration::ZERO)]);
            let err = client.get_json(&url, Duration::from_secs(1)).unwrap_err();
            assert!(err.to_string().contains(message));
            assert_eq!(worker.join().unwrap().len(), 1);
        }
        Ok(())
    }

    #[test]
    fn response_size_and_streaming_body_are_bounded() -> Result<()> {
        let client = PublicClient::new_no_proxy()?;
        for oversized in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let url = format!("http://{}/", listener.local_addr()?);
            let server = thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                for line in BufReader::new(&mut socket).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                if oversized {
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                        MAX_BODY_BYTES + 1
                    )
                    .unwrap();
                } else {
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
                        .unwrap();
                    for _ in 0..10 {
                        thread::sleep(Duration::from_millis(30));
                        if socket.write_all(b" ").is_err() {
                            break;
                        }
                    }
                }
            });
            let start = Instant::now();
            let error = client
                .get_json(&url, Duration::from_millis(125))
                .unwrap_err();
            let expected = if oversized {
                "response exceeds 32 MiB"
            } else {
                "timed out"
            };
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert!(start.elapsed() < Duration::from_millis(275));
            server.join().unwrap();
        }
        Ok(())
    }

    #[test]
    fn slow_response_and_retry_budget_are_bounded() -> Result<()> {
        let client = PublicClient::new_no_proxy()?;
        let (url, worker) = mock(vec![(200, "", "{}", Duration::from_millis(300))]);
        let start = Instant::now();
        let err = client
            .get_json(&url, Duration::from_millis(70))
            .unwrap_err();
        assert!(format!("{err:#}").contains("timed out"));
        assert!(start.elapsed() < Duration::from_millis(250));
        assert_eq!(worker.join().unwrap().len(), 1);
        let (url, worker) = mock(vec![(429, "Retry-After: 1\r\n", "{}", Duration::ZERO)]);
        let err = client
            .get_json(&url, Duration::from_millis(200))
            .unwrap_err();
        assert!(err.to_string().contains("attempt 1"));
        assert_eq!(worker.join().unwrap().len(), 1);
        Ok(())
    }
}
