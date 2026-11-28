"""Public HTTP helpers. Never attach API keys or auth headers."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.request
from typing import Any

UA = "hl-okx-arb-paper/0.1 (public market data only)"
FORBIDDEN_HEADER_PREFIXES = ("OK-ACCESS-", "HL-API", "AUTHORIZATION", "X-API")


def _assert_no_secrets(headers: dict[str, str]) -> None:
    for k in headers:
        ku = k.upper()
        if any(ku.startswith(p) or ku == p for p in FORBIDDEN_HEADER_PREFIXES):
            raise RuntimeError(f"refusing to send auth header {k}")


def request_json(
    method: str,
    url: str,
    body: dict | None = None,
    timeout: float = 15.0,
) -> tuple[Any, float]:
    """Return (parsed_json, rtt_ms)."""
    data = None
    headers = {"User-Agent": UA, "Accept": "application/json"}
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    _assert_no_secrets(headers)
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    t0 = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read()
    except urllib.error.HTTPError as e:
        rtt = (time.perf_counter() - t0) * 1000.0
        err = e.read().decode("utf-8", errors="replace")[:400]
        raise RuntimeError(f"HTTP {e.code} {url} {err}") from e
    rtt = (time.perf_counter() - t0) * 1000.0
    return json.loads(raw.decode("utf-8")), rtt


def measure_rtt(calls: list[tuple[str, str, dict | None]], rounds: int = 3) -> dict[str, dict]:
    out: dict[str, dict] = {}
    for name, method, url, body in [(c[0], c[1], c[2], c[3] if len(c) > 3 else None) for c in calls]:  # type: ignore
        pass
    # simpler signature below
    return out


def ping(name: str, method: str, url: str, body: dict | None = None, rounds: int = 5) -> dict:
    samples = []
    errors = []
    payload = None
    for _ in range(rounds):
        try:
            payload, rtt = request_json(method, url, body)
            samples.append(rtt)
        except Exception as e:  # noqa: BLE001
            errors.append(str(e))
    samples.sort()
    def pct(xs, p):
        if not xs:
            return None
        i = min(len(xs) - 1, max(0, int(round((p / 100.0) * (len(xs) - 1)))))
        return xs[i]
    return {
        "name": name,
        "url": url,
        "n": len(samples),
        "errors": errors,
        "min_ms": samples[0] if samples else None,
        "median_ms": pct(samples, 50),
        "max_ms": samples[-1] if samples else None,
        "samples_ms": samples,
        "ok": bool(samples),
    }
