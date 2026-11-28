"""Download hourly closes for liquid coins that the BTC/ETH pass skipped.

Writes only new files under backtest/data/xvenue. Refuses btc_*, eth_*, fx_*,
manifest.json, and any path that already exists. Does not rewrite the locked
HL+OKX caches. No API keys and no orders.

Bybit's v5 API is not used. The public trade tape is not aggregated here, so
no Bybit funding and no Bybit close is invented. Binance is not added.
"""
from __future__ import annotations

import json
from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import datetime, timezone
from pathlib import Path

from paper.venues.fetch import END, END_MS, FETCHERS, OUT, ROOT, START, START_MS, _write
from paper.venues.paths import assert_safe_cache_path
from paper.venues.registry import skipped_venues

# Same-underlying perps whose venue taker schedule is already the registered
# one (the fetchers reject a contract whose taker rate does not match).
EXTENSION_COINS = (
    "SOL",
    "XRP",
    "DOGE",
    "LINK",
    "LTC",
    "ADA",
    "DOT",
    "AVAX",
    "SUI",
    "NEAR",
    "BNB",
    "ARB",
    "OP",
    "AAVE",
    "HYPE",
)

VENUES = ("okx", "bitget", "gate", "hl", "kraken", "dydx")

BLOCKED_PREFIXES = ("btc_", "eth_", "fx_")
MANIFEST_NAME = "manifest_liquid_extension.json"


def symbol_for(coin: str, venue: str) -> str:
    coin = coin.upper()
    if venue == "okx":
        return f"{coin}-USDT-SWAP"
    if venue == "bitget":
        return f"{coin}USDT"
    if venue == "gate":
        return f"{coin}_USDT"
    if venue == "hl":
        return coin
    if venue == "kraken":
        if coin == "BTC":
            raise RuntimeError("BTC Kraken cache is not an extension target")
        return f"PF_{coin}USD"
    if venue == "dydx":
        return f"{coin}-USD"
    raise RuntimeError(f"no extension symbol for {venue}")


def assert_extension_cache_path(path: Path) -> None:
    """New xvenue names only. Existing BTC/ETH/FX caches and locked names stay put."""
    assert_safe_cache_path(path)
    name = Path(path).name
    if name == "manifest.json" or name.startswith(BLOCKED_PREFIXES):
        raise RuntimeError(f"refusing to rewrite existing xvenue cache {name}")
    if name.startswith(("MULTI_PAIR", "BTC_BACKTEST", "CROSS_VENUE")):
        raise RuntimeError(f"refusing to write a report-shaped name into the cache dir {name}")


def _one(coin: str, venue: str) -> dict:
    path = OUT / f"{coin.lower()}_{venue}.json"
    assert_extension_cache_path(path)
    if path.exists():
        return {"status": "exists", "path": str(path.relative_to(ROOT))}
    doc = FETCHERS[venue](coin, symbol_for(coin, venue))
    doc["fetched_at"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    doc["window_start_ms"] = START_MS
    doc["window_end_ms"] = END_MS
    doc["extension"] = True
    doc["price_kind"] = "hourly_close"
    doc["executable_book"] = False
    _write(path, doc)
    return {
        "status": "wrote",
        "path": str(path.relative_to(ROOT)),
        "candles": len(doc["candles"]),
        "funding": len(doc["funding"]),
        "first_ts": doc["candles"][0]["ts"] if doc["candles"] else None,
        "last_ts": doc["candles"][-1]["ts"] if doc["candles"] else None,
    }


def download_extension() -> dict:
    OUT.mkdir(parents=True, exist_ok=True)
    errors = []
    wrote = []
    skipped_existing = []
    jobs = [(coin, venue) for coin in EXTENSION_COINS for venue in VENUES]
    with ThreadPoolExecutor(max_workers=4) as pool:
        futures = {pool.submit(_one, coin, venue): (coin, venue) for coin, venue in jobs}
        for fut in as_completed(futures):
            coin, venue = futures[fut]
            try:
                row = fut.result()
            except Exception as exc:  # noqa: BLE001 — one venue miss must not invent a zero
                errors.append({"coin": coin, "venue": venue, "error": str(exc)})
                print("FAIL", coin, venue, exc, flush=True)
                continue
            if row["status"] == "exists":
                skipped_existing.append(row["path"])
                print("SKIP exists", row["path"], flush=True)
                continue
            wrote.append({k: v for k, v in row.items() if k != "status"})
            print(coin, venue, "candles", row["candles"], "funding", row["funding"], flush=True)
    manifest = {
        "kind": "liquid_extension_hourly_close",
        "executable_book": False,
        "price_kind": "hourly_close",
        "window_start_ms": START_MS,
        "window_end_ms": END_MS,
        "window_utc": [START.strftime("%Y-%m-%d"), END.strftime("%Y-%m-%d")],
        "fx": "reused backtest/data/xvenue/fx_usdtusd.json and fx_usdcusd.json; not rewritten",
        "btc_eth_caches": "not rewritten",
        "bybit": (
            "Not downloaded. v5 market API is not called here. The public trade tape "
            "was not aggregated for these coins. No Bybit close and no Bybit funding "
            "was written. Missing funding is not zero."
        ),
        "binance": skipped_venues(),
        "coins": list(EXTENSION_COINS),
        "wrote": wrote,
        "skipped_existing": skipped_existing,
        "errors": errors,
        "fetched_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }
    manifest_path = OUT / MANIFEST_NAME
    assert_extension_cache_path(manifest_path)
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print("wrote", manifest_path.relative_to(ROOT), flush=True)
    return manifest


def main() -> None:
    download_extension()


if __name__ == "__main__":
    main()
