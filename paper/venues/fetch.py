"""Download public candles and funding into backtest/data/xvenue.

Does not write btc_30d.json or any legacy *_30d/_90d/_180d cache.
No API keys.
"""
from __future__ import annotations

import json
import time
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

from paper.data import hl_public, okx_public
from paper.data.httputil import request_json
from paper.venues.paths import assert_safe_cache_path
from paper.venues.registry import skipped_venues

UA = {"User-Agent": "hl-okx-arb-paper/0.1 (public market data only)", "Accept": "application/json"}
ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "backtest" / "data" / "xvenue"
START = datetime(2026, 10, 29, tzinfo=timezone.utc)
END = datetime(2026, 11, 28, tzinfo=timezone.utc)
START_MS = int(START.timestamp() * 1000)
END_MS = int(END.timestamp() * 1000)
_HOUR = 3_600_000

SYMBOLS = {
    "BTC": {
        "okx": "BTC-USDT-SWAP",
        "bitget": "BTCUSDT",
        "gate": "BTC_USDT",
        "hl": "BTC",
        "kraken": "PF_XBTUSD",
        "dydx": "BTC-USD",
    },
    "ETH": {
        "okx": "ETH-USDT-SWAP",
        "bitget": "ETHUSDT",
        "gate": "ETH_USDT",
        "hl": "ETH",
        "kraken": "PF_ETHUSD",
        "dydx": "ETH-USD",
    },
}


def _get(url: str, timeout: float = 30.0):
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def _hour(ms: int) -> int:
    return int(ms) // _HOUR * _HOUR


def _write(path: Path, doc: dict) -> None:
    assert_safe_cache_path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(doc) + "\n", encoding="utf-8")


def _trim_candles(rows: list[dict]) -> list[dict]:
    kept = [r for r in rows if START_MS <= int(r["ts"]) < END_MS]
    dedup = {}
    for row in kept:
        dedup[int(row["ts"])] = row
    return [dedup[k] for k in sorted(dedup)]


def _trim_funding(rows: list[dict]) -> list[dict]:
    # Keep one interval before the window so the first bar has a last print.
    kept = [r for r in rows if START_MS - 24 * _HOUR <= int(r["ts"]) <= END_MS]
    dedup = {}
    for row in kept:
        dedup[int(row["ts"])] = row
    return [dedup[k] for k in sorted(dedup)]


def fetch_okx(coin: str, symbol: str) -> dict:
    candles = []
    after = None
    while True:
        raw, _ = okx_public.history_candles(symbol, "1H", 100, after)
        batch = raw.get("data") or []
        if not batch:
            break
        for row in batch:
            ts = int(row[0])
            quote = float(row[7]) if len(row) > 7 and row[7] not in ("", None) else None
            candles.append({"ts": _hour(ts), "close": float(row[4]), "quote_volume": quote})
        oldest = int(batch[-1][0])
        if oldest <= START_MS or len(batch) < 100:
            break
        after = str(oldest)
        time.sleep(0.05)
    funding = []
    after = None
    while True:
        raw, _ = okx_public.funding_rate_history(symbol, 100, after=after)
        batch = raw.get("data") or []
        if not batch:
            break
        for row in batch:
            funding.append({"ts": int(row["fundingTime"]), "rate": float(row["fundingRate"])})
        oldest = int(batch[-1]["fundingTime"])
        if oldest <= START_MS - 24 * _HOUR or len(batch) < 100:
            break
        after = str(oldest)
        time.sleep(0.05)
    return {
        "venue": "okx",
        "coin": coin,
        "symbol": symbol,
        "quote": "USDT",
        "history": "OKX public history-candles and funding-rate-history",
        "published_interval_hours": None,
        "candles": _trim_candles(candles),
        "funding": _trim_funding(funding),
    }


def fetch_bitget(coin: str, symbol: str) -> dict:
    meta = _get(
        "https://api.bitget.com/api/v2/mix/market/contracts?productType=USDT-FUTURES&symbol=" + symbol
    )
    row = (meta.get("data") or [None])[0]
    if not row or row.get("symbolStatus") != "normal":
        raise RuntimeError(f"bitget {symbol} not listed or not normal")
    taker = float(row["takerFeeRate"]) * 10000.0
    if abs(taker - 6.0) > 0.01:
        raise RuntimeError(f"bitget taker {taker} bps does not match the cited 6.0")
    candles = []
    # The history endpoint returns the latest page inside [start, end], so walk endTime backward.
    end_cursor = END_MS
    seen_oldest = None
    while end_cursor > START_MS:
        url = (
            "https://api.bitget.com/api/v2/mix/market/history-candles"
            f"?symbol={symbol}&productType=usdt-futures&granularity=1H"
            f"&startTime={START_MS}&endTime={end_cursor}&limit=200"
        )
        doc = _get(url)
        batch = doc.get("data") or []
        if not batch:
            break
        for item in batch:
            candles.append(
                {
                    "ts": _hour(int(item[0])),
                    "close": float(item[4]),
                    "quote_volume": float(item[6]) if len(item) > 6 else None,
                }
            )
        oldest = min(int(item[0]) for item in batch)
        if oldest <= START_MS or oldest == seen_oldest:
            break
        seen_oldest = oldest
        end_cursor = oldest
        time.sleep(0.05)
    funding = []
    for page in range(1, 21):
        fund_doc = _get(
            "https://api.bitget.com/api/v2/mix/market/history-fund-rate"
            f"?symbol={symbol}&productType=usdt-futures&pageSize=100&pageNo={page}"
        )
        batch = fund_doc.get("data") or []
        if not batch:
            break
        for item in batch:
            funding.append({"ts": int(item["fundingTime"]), "rate": float(item["fundingRate"])})
        oldest = min(int(item["fundingTime"]) for item in batch)
        if oldest <= START_MS - 24 * _HOUR or len(batch) < 100:
            break
        time.sleep(0.05)
    return {
        "venue": "bitget",
        "coin": coin,
        "symbol": symbol,
        "quote": "USDT",
        "history": "Bitget public history-candles and history-fund-rate",
        "published_interval_hours": float(row.get("fundInterval") or 8),
        "fee_observed": {"taker_bps": taker, "maker_bps": float(row["makerFeeRate"]) * 10000.0},
        "candles": _trim_candles(candles),
        "funding": _trim_funding(funding),
    }


def fetch_gate(coin: str, symbol: str) -> dict:
    meta = _get(f"https://api.gateio.ws/api/v4/futures/usdt/contracts/{symbol}")
    if meta.get("in_delisting"):
        raise RuntimeError(f"gate {symbol} is delisting")
    taker = float(meta["taker_fee_rate"]) * 10000.0
    if abs(taker - 7.5) > 0.01:
        raise RuntimeError(f"gate taker {taker} bps does not match the cited 7.5")
    start_s = START_MS // 1000
    end_s = END_MS // 1000
    rows = _get(
        "https://api.gateio.ws/api/v4/futures/usdt/candlesticks"
        f"?contract={symbol}&interval=1h&from={start_s}&to={end_s}"
    )
    candles = [
        {"ts": _hour(int(item["t"]) * 1000), "close": float(item["c"]), "quote_volume": float(item.get("sum") or 0)}
        for item in rows
    ]
    fund = _get(f"https://api.gateio.ws/api/v4/futures/usdt/funding_rate?contract={symbol}&limit=1000")
    funding = [{"ts": int(item["t"]) * 1000, "rate": float(item["r"])} for item in fund]
    return {
        "venue": "gate",
        "coin": coin,
        "symbol": symbol,
        "quote": "USDT",
        "history": "Gate public futures candlesticks and funding_rate",
        "published_interval_hours": float(meta.get("funding_interval") or 28800) / 3600.0,
        "fee_observed": {"taker_bps": taker, "maker_bps": float(meta["maker_fee_rate"]) * 10000.0},
        "candles": _trim_candles(candles),
        "funding": _trim_funding(funding),
    }


def fetch_hl(coin: str, symbol: str) -> dict:
    raw, _ = hl_public.candle_snapshot(symbol, "1h", START_MS, END_MS)
    if not isinstance(raw, list):
        raw = []
    candles = []
    for row in raw:
        if not isinstance(row, dict):
            continue
        close = float(row["c"])
        base = float(row.get("v") or 0)
        candles.append({"ts": _hour(int(row["t"])), "close": close, "quote_volume": base * close})
    funding = []
    cursor = START_MS - 24 * _HOUR
    for _ in range(20):
        batch, _ = hl_public.funding_history(symbol, cursor, END_MS)
        if not isinstance(batch, list) or not batch:
            break
        for row in batch:
            funding.append({"ts": int(row["time"]), "rate": float(row["fundingRate"])})
        last = max(int(row["time"]) for row in batch)
        if last <= cursor or last >= END_MS or len(batch) < 500:
            if last >= END_MS or len(batch) < 500:
                break
        cursor = last + 1
        time.sleep(0.05)
    return {
        "venue": "hl",
        "coin": coin,
        "symbol": symbol,
        "quote": "USDC",
        "history": "Hyperliquid public candleSnapshot and fundingHistory. quote_volume is base*close, not a book.",
        "published_interval_hours": 1.0,
        "candles": _trim_candles(candles),
        "funding": _trim_funding(funding),
    }


def _iso_ms(text: str) -> int:
    stamp = datetime.fromisoformat(text.replace("Z", "+00:00"))
    return int(stamp.timestamp() * 1000)


def fetch_kraken(coin: str, symbol: str) -> dict:
    inst = _get("https://futures.kraken.com/derivatives/api/v3/instruments")
    tradeable = False
    for row in inst.get("instruments") or []:
        if row.get("symbol") == symbol:
            tradeable = bool(row.get("tradeable"))
            break
    if not tradeable:
        raise RuntimeError(f"kraken {symbol} is not tradeable on the public instruments payload")
    charts = _get(f"https://futures.kraken.com/api/charts/v1/trade/{symbol}/1h?from={START_MS // 1000}", timeout=60)
    candles = []
    for row in charts.get("candles") or []:
        close = float(row["close"])
        base = float(row.get("volume") or 0)
        candles.append({"ts": _hour(int(row["time"])), "close": close, "quote_volume": base * close})
    rates = _get(
        "https://futures.kraken.com/derivatives/api/v3/historical-funding-rates?symbol=" + symbol,
        timeout=60,
    )
    funding = []
    for row in rates.get("rates") or []:
        funding.append({"ts": _iso_ms(row["timestamp"]), "rate": float(row["relativeFundingRate"])})
    return {
        "venue": "kraken",
        "coin": coin,
        "symbol": symbol,
        "quote": "USD",
        "history": "Kraken futures charts and historical-funding-rates. Rate is relativeFundingRate.",
        "published_interval_hours": 1.0,
        "candles": _trim_candles(candles),
        "funding": _trim_funding(funding),
    }


def fetch_dydx(coin: str, ticker: str) -> dict:
    markets = _get("https://indexer.dydx.trade/v4/perpetualMarkets")
    market = (markets.get("markets") or {}).get(ticker)
    if not market or market.get("status") != "ACTIVE":
        raise RuntimeError(f"dydx {ticker} is not ACTIVE")
    candles = []
    to_iso = None
    for _ in range(20):
        url = f"https://indexer.dydx.trade/v4/candles/perpetualMarkets/{ticker}?resolution=1HOUR&limit=100"
        if to_iso:
            url += "&toISO=" + urllib.parse.quote(to_iso)
        batch = (_get(url).get("candles") or [])
        if not batch:
            break
        for row in batch:
            ts = _iso_ms(row["startedAt"])
            candles.append(
                {
                    "ts": _hour(ts),
                    "close": float(row["close"]),
                    "quote_volume": float(row.get("usdVolume") or 0),
                }
            )
        oldest = min(batch, key=lambda r: r["startedAt"])
        if _iso_ms(oldest["startedAt"]) <= START_MS or len(batch) < 100:
            break
        to_iso = oldest["startedAt"]
        time.sleep(0.05)
    funding = []
    before = None
    for _ in range(20):
        url = f"https://indexer.dydx.trade/v4/historicalFunding/{ticker}?limit=100"
        if before:
            url += "&effectiveBeforeOrAt=" + urllib.parse.quote(before)
        batch = (_get(url).get("historicalFunding") or [])
        if not batch:
            break
        for row in batch:
            funding.append({"ts": _iso_ms(row["effectiveAt"]), "rate": float(row["rate"])})
        oldest = min(batch, key=lambda r: r["effectiveAt"])
        if _iso_ms(oldest["effectiveAt"]) <= START_MS - 24 * _HOUR or len(batch) < 100:
            break
        before = oldest["effectiveAt"]
        time.sleep(0.05)
    return {
        "venue": "dydx",
        "coin": coin,
        "symbol": ticker,
        "quote": "USD",
        "history": "dYdX indexer v4 candles and historicalFunding. usdVolume is traded notional, not a book.",
        "published_interval_hours": 1.0,
        "orderable_note": "indexer status ACTIVE",
        "candles": _trim_candles(candles),
        "funding": _trim_funding(funding),
    }


def fetch_fx() -> None:
    for name, pair in (("USDTUSD", "USDTZUSD"), ("USDCUSD", "USDCUSD")):
        doc = _get(f"https://api.kraken.com/0/public/OHLC?pair={pair}&interval=60&since={START_MS // 1000}")
        result = doc.get("result") or {}
        rows = None
        for key, value in result.items():
            if key != "last":
                rows = value
                break
        candles = []
        for row in rows or []:
            candles.append({"ts": _hour(int(row[0]) * 1000), "close": float(row[4])})
        _write(
            OUT / f"fx_{name.lower()}.json",
            {
                "pair": name,
                "source": f"https://api.kraken.com/0/public/OHLC?pair={pair}&interval=60",
                "fetched_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                "candles": _trim_candles(candles),
            },
        )
        print("fx", name, len(candles), flush=True)


FETCHERS = {
    "okx": fetch_okx,
    "bitget": fetch_bitget,
    "gate": fetch_gate,
    "hl": fetch_hl,
    "kraken": fetch_kraken,
    "dydx": fetch_dydx,
}


def download_all() -> dict:
    OUT.mkdir(parents=True, exist_ok=True)
    errors = []
    wrote = []
    fetch_fx()
    for coin, symbols in SYMBOLS.items():
        for venue, symbol in symbols.items():
            path = OUT / f"{coin.lower()}_{venue}.json"
            if venue == "bybit":
                continue
            try:
                doc = FETCHERS[venue](coin, symbol)
                doc["fetched_at"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
                doc["window_start_ms"] = START_MS
                doc["window_end_ms"] = END_MS
                _write(path, doc)
                wrote.append(
                    {
                        "path": str(path.relative_to(ROOT)),
                        "candles": len(doc["candles"]),
                        "funding": len(doc["funding"]),
                    }
                )
                print(coin, venue, "candles", len(doc["candles"]), "funding", len(doc["funding"]), flush=True)
            except Exception as e:  # noqa: BLE001
                errors.append({"coin": coin, "venue": venue, "error": str(e)})
                print("FAIL", coin, venue, e, flush=True)
    manifest = {
        "window_start_ms": START_MS,
        "window_end_ms": END_MS,
        "window_utc": [START.strftime("%Y-%m-%d"), END.strftime("%Y-%m-%d")],
        "skipped_venues": skipped_venues(),
        "bybit": (
            "Basis candles, when present, come from the public trade archive aggregated separately. "
            "Funding is intentionally empty."
        ),
        "underlyings": "BTC and ETH only. Other coins were not pulled in this pass.",
        "wrote": wrote,
        "errors": errors,
    }
    _write(OUT / "manifest.json", manifest)
    return manifest


def main() -> None:
    download_all()


if __name__ == "__main__":
    main()
