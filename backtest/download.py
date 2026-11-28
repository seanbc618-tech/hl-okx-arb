"""Download public candles and funding. No keys.

``download_btc`` is the legacy writer for ``btc_30d.json``. Every other pair
goes through ``download_pair``, which refuses that locked filename.
"""
from __future__ import annotations

import json
import time
from datetime import datetime, timezone
from pathlib import Path

from paper.data import hl_public, okx_public
from paper.engine.clock import format_times
from paper.engine.universe import is_banned

DATA = Path(__file__).resolve().parent / "data"
LOCKED_CACHE_NAME = "btc_30d.json"


def _fetch_linear(inst: str, hl_coin: str, days: int, start_ms: int, end_ms: int) -> dict:
    # OKX candles paginate
    okx_candles = []
    after = None
    while True:
        raw, _ = okx_public.history_candles(inst, "1H", 100, after)
        batch = raw.get("data") or []
        if not batch:
            break
        okx_candles.extend(batch)
        oldest = int(batch[-1][0])
        if oldest <= start_ms:
            break
        after = str(oldest)
        time.sleep(0.05)
        if len(okx_candles) > 24 * days * 2:
            break
    okx_candles = [r for r in okx_candles if int(r[0]) >= start_ms]
    # OKX funding history paginate
    okx_fr = []
    after = None
    while True:
        raw, _ = okx_public.funding_rate_history(inst, 100, after=after)
        batch = raw.get("data") or []
        if not batch:
            break
        okx_fr.extend(batch)
        oldest = int(batch[-1]["fundingTime"])
        if oldest <= start_ms:
            break
        after = str(oldest)
        time.sleep(0.05)
        # Hourly OKX funding is 24 events/day. Stop only after the requested start.
        if len(okx_fr) > days * 30 + 100:
            break
    okx_fr = [r for r in okx_fr if int(r["fundingTime"]) >= start_ms]
    hl_candles, _ = hl_public.candle_snapshot(hl_coin, "1h", start_ms, end_ms)
    if not isinstance(hl_candles, list):
        hl_candles = []
    # fundingHistory caps at 500 rows; page forward from last timestamp.
    hl_fr = []
    cursor = start_ms
    for _ in range(40):
        batch, _ = hl_public.funding_history(hl_coin, cursor, end_ms)
        if not isinstance(batch, list) or not batch:
            break
        hl_fr.extend(batch)
        last = max(int(r["time"]) for r in batch)
        if last <= cursor:
            break
        cursor = last + 1
        time.sleep(0.05)
        if last >= end_ms or len(batch) < 500:
            # still continue once more if we might have a cap in the middle
            if last >= end_ms:
                break
            if len(batch) < 500 and last >= end_ms - 3_600_000:
                break
    # de-dupe
    seen = set()
    uniq = []
    for r in hl_fr:
        k = int(r["time"])
        if k in seen:
            continue
        seen.add(k)
        uniq.append(r)
    hl_fr = uniq
    def _first_last_ms(rows, idx_or_key):
        times = []
        for row in rows or []:
            if isinstance(row, (list, tuple)) and row:
                times.append(int(row[0]))
            elif isinstance(row, dict):
                raw = row.get(idx_or_key) or row.get("t") or row.get("T")
                if raw is not None:
                    times.append(int(raw))
        if not times:
            return None, None
        return min(times), max(times)

    okx_first, okx_last = _first_last_ms(okx_candles, 0)
    hl_first, hl_last = _first_last_ms(hl_candles, "t")
    covered_ms = None
    if okx_first is not None and hl_first is not None and okx_last and hl_last:
        covered_ms = min(okx_last, hl_last) - max(okx_first, hl_first)
    pack = {
        "coin": hl_coin,
        "okx_inst_id": inst,
        "fetched": format_times(end_ms),
        "requested_days": days,
        "window_bjt": {
            "requested_start": format_times(start_ms)["bjt"],
            "requested_end": format_times(end_ms)["bjt"],
            "okx_first": None if okx_first is None else format_times(okx_first)["bjt"],
            "okx_last": None if okx_last is None else format_times(okx_last)["bjt"],
            "hl_first": None if hl_first is None else format_times(hl_first)["bjt"],
            "hl_last": None if hl_last is None else format_times(hl_last)["bjt"],
        },
        "coverage": {
            "okx_candles": len(okx_candles),
            "hl_candles": len(hl_candles) if isinstance(hl_candles, list) else 0,
            "okx_funding": len(okx_fr),
            "hl_funding": len(hl_fr),
            "overlap_hours": None if covered_ms is None else covered_ms / 3_600_000.0,
            "short_of_request": bool(covered_ms is not None and covered_ms < (days - 2) * 24 * 3_600_000),
        },
        "start_ms": start_ms,
        "end_ms": end_ms,
        "days": days,
        "sources": {
            "okx_candles": "https://www.okx.com/api/v5/market/history-candles",
            "okx_funding": "https://www.okx.com/api/v5/public/funding-rate-history",
            "hl_candles": "POST https://api.hyperliquid.xyz/info {type:candleSnapshot}",
            "hl_funding": "POST https://api.hyperliquid.xyz/info {type:fundingHistory}",
        },
        "okx_candles": okx_candles,
        "okx_funding": okx_fr,
        "hl_candles": hl_candles,
        "hl_funding": hl_fr,
    }
    return pack


def _write_pack(pack: dict, path: Path) -> dict:
    if path.name == LOCKED_CACHE_NAME:
        raise RuntimeError(f"refusing to write locked cache {path}")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(pack, ensure_ascii=False), encoding="utf-8")
    print(
        "saved",
        path,
        "okx_candles",
        len(pack["okx_candles"]),
        "hl_candles",
        len(pack["hl_candles"]) if isinstance(pack["hl_candles"], list) else type(pack["hl_candles"]),
        "okx_fr",
        len(pack["okx_funding"]),
        "hl_fr",
        len(pack["hl_funding"]) if isinstance(pack["hl_funding"], list) else type(pack["hl_funding"]),
    )
    return pack


def download_btc(days: int = 30) -> dict:
    """Legacy entry. Still writes btc_{days}d.json. Do not use this to refresh a locked file in place from new code."""
    DATA.mkdir(parents=True, exist_ok=True)
    end_ms = int(datetime.now(tz=timezone.utc).timestamp() * 1000)
    start_ms = end_ms - days * 24 * 3600 * 1000
    pack = _fetch_linear("BTC-USDT-SWAP", "BTC", days, start_ms, end_ms)
    path = DATA / f"btc_{days}d.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(pack, ensure_ascii=False), encoding="utf-8")
    print(
        "saved",
        path,
        "okx_candles",
        len(pack["okx_candles"]),
        "hl_candles",
        len(pack["hl_candles"]) if isinstance(pack["hl_candles"], list) else type(pack["hl_candles"]),
        "okx_fr",
        len(pack["okx_funding"]),
        "hl_fr",
        len(pack["hl_funding"]) if isinstance(pack["hl_funding"], list) else type(pack["hl_funding"]),
    )
    return pack


def download_pair(coin: str, days: int = 30) -> dict:
    """Public OKX USDT linear perp vs HL USDC linear perp. Never writes btc_30d.json."""
    coin = str(coin or "").upper().strip()
    if not coin or is_banned(coin):
        raise ValueError(f"refusing blacklisted or empty coin {coin!r}")
    path = DATA / f"{coin.lower()}_{days}d.json"
    if path.name == LOCKED_CACHE_NAME or path.name == "btc_30d_refresh.json" or path.name.endswith("_30d.json"):
        raise RuntimeError(f"refusing to write locked 30-day cache {path.name}")
    end_ms = int(datetime.now(tz=timezone.utc).timestamp() * 1000)
    start_ms = end_ms - days * 24 * 3600 * 1000
    inst = f"{coin}-USDT-SWAP"
    pack = _fetch_linear(inst, coin, days, start_ms, end_ms)
    if not pack["okx_candles"] or not isinstance(pack["hl_candles"], list) or not pack["hl_candles"]:
        raise RuntimeError(f"public candles missing for {coin}: okx={len(pack['okx_candles'])} hl={type(pack['hl_candles']).__name__}")
    return _write_pack(pack, path)
