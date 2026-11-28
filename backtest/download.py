"""Download public BTC candles and funding for >= 30 days. No keys."""
from __future__ import annotations

import json
import time
from datetime import datetime, timezone, timedelta
from pathlib import Path

from paper.data import hl_public, okx_public
from paper.engine.clock import format_times

DATA = Path(__file__).resolve().parent / "data"


def download_btc(days: int = 30) -> dict:
    DATA.mkdir(parents=True, exist_ok=True)
    end_ms = int(datetime.now(tz=timezone.utc).timestamp() * 1000)
    start_ms = end_ms - days * 24 * 3600 * 1000
    inst = "BTC-USDT-SWAP"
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
        if len(okx_fr) > days * 12:
            break
    okx_fr = [r for r in okx_fr if int(r["fundingTime"]) >= start_ms]
    hl_candles, _ = hl_public.candle_snapshot("BTC", "1h", start_ms, end_ms)
    # fundingHistory caps at 500 rows; page forward from last timestamp.
    hl_fr = []
    cursor = start_ms
    for _ in range(20):
        batch, _ = hl_public.funding_history("BTC", cursor, end_ms)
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
    pack = {
        "fetched": format_times(end_ms),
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
    path = DATA / f"btc_{days}d.json"
    path.write_text(json.dumps(pack, ensure_ascii=False), encoding="utf-8")
    print(
        "saved",
        path,
        "okx_candles",
        len(okx_candles),
        "hl_candles",
        len(hl_candles) if isinstance(hl_candles, list) else type(hl_candles),
        "okx_fr",
        len(okx_fr),
        "hl_fr",
        len(hl_fr) if isinstance(hl_fr, list) else type(hl_fr),
    )
    return pack
