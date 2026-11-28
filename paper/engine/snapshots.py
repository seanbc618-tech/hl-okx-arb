"""Build Snapshot objects from live public APIs or fixtures."""
from __future__ import annotations

import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from typing import Any

from paper.config import symbol_spec
from paper.data import hl_public, okx_public
from paper.engine.books import Book, Level
from paper.engine.signals import Snapshot


def okx_book_from_raw(raw: dict, ct_val: float) -> Book:
    data = (raw.get("data") or [{}])[0]
    ts = int(data["ts"]) if data.get("ts") else None
    bids = [Level(float(r[0]), float(r[1]) * ct_val) for r in (data.get("bids") or [])]
    asks = [Level(float(r[0]), float(r[1]) * ct_val) for r in (data.get("asks") or [])]
    return Book(bids=bids, asks=asks, ts_ms=ts)


def hl_book_from_raw(raw: dict) -> Book:
    ts = int(raw["time"]) if raw.get("time") else None
    levels = raw.get("levels") or [[], []]
    bids = [Level(float(x["px"]), float(x["sz"])) for x in (levels[0] if levels else [])]
    asks = [Level(float(x["px"]), float(x["sz"])) for x in (levels[1] if len(levels) > 1 else [])]
    return Book(bids=bids, asks=asks, ts_ms=ts)


def interval_hours_from_okx(fr: dict) -> float | None:
    ft = fr.get("fundingTime")
    nft = fr.get("nextFundingTime")
    pft = fr.get("prevFundingTime")
    def dh(a, b):
        if a and b:
            return (int(b) - int(a)) / 3_600_000.0
        return None
    return dh(ft, nft) or dh(pft, ft)


def snapshot_from_parts(coin: str, cfg: dict, ts_ms: int, parts: dict) -> Snapshot:
    spec = symbol_spec(cfg, coin)
    ct = float(spec["okx_ct_val"])
    okx_book = parts["okx_book"] if isinstance(parts["okx_book"], Book) else okx_book_from_raw(parts["okx_book"], ct)
    hl_book = parts["hl_book"] if isinstance(parts["hl_book"], Book) else hl_book_from_raw(parts["hl_book"])
    return Snapshot(
        coin=coin,
        ts_ms=ts_ms,
        okx_bid=float(okx_book.bid),
        okx_ask=float(okx_book.ask),
        okx_mid=float(okx_book.mid),
        okx_index=parts.get("okx_index"),
        okx_mark=parts.get("okx_mark"),
        hl_bid=float(hl_book.bid),
        hl_ask=float(hl_book.ask),
        hl_mid=float(hl_book.mid),
        hl_oracle=parts.get("hl_oracle"),
        hl_mark=parts.get("hl_mark"),
        okx_book=okx_book,
        hl_book=hl_book,
        okx_funding_rate=parts.get("okx_funding_rate"),
        okx_funding_time_ms=parts.get("okx_funding_time_ms"),
        okx_interval_hours=parts.get("okx_interval_hours"),
        hl_funding_hourly=parts.get("hl_funding_hourly"),
        usdc_usdt_mid=parts.get("usdc_usdt_mid"),
        source=parts.get("source", "fixture"),
    )



def _timed(fn, *args):
    sent_ms = int(time.time() * 1000)
    try:
        payload, rtt = fn(*args)
        return {"ok": True, "payload": payload, "rtt_ms": rtt, "sent_ms": sent_ms}
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": str(e), "sent_ms": sent_ms, "rtt_ms": None, "payload": None}


def _ctx_for_coin(ctxs, hl_coin: str) -> tuple[dict | None, dict]:
    meta = {}
    if not ctxs or not isinstance(ctxs, (list, tuple)) or len(ctxs) < 2:
        return None, meta
    universe = ctxs[0].get("universe") or []
    asset = ctxs[1]
    ctx = None
    row = None
    for m, c in zip(universe, asset):
        if m.get("name") == hl_coin:
            ctx = c
            row = m
            meta["hl_margin_table_id"] = m.get("marginTableId")
            meta["hl_meta_row"] = m
            break
    meta["hl_margin_tables"] = ctxs[0].get("marginTables")
    return ctx, meta


class PublicMarketCache:
    """Cache HL metaAndAssetCtxs and OKX position tiers; refresh on a timer.

    The hot path should only hit l2Book / OKX books (and other cheap public
    endpoints) in parallel. metaAndAssetCtxs is ~2s and must not run per coin
    every cycle.
    """

    def __init__(self, cfg: dict) -> None:
        self.cfg = cfg
        self.hl_ctxs: Any = None
        self.hl_ctxs_ms = 0
        self.hl_ctxs_rtt: float | None = None
        self.okx_tiers: dict[str, list] = {}
        self.okx_tiers_ms: dict[str, int] = {}
        self.hl_tiers: dict[str, list] = {}

    def _meta_interval(self) -> int:
        return int(self.cfg["risk"].get("hl_meta_refresh_ms", 60_000))

    def _tiers_interval(self) -> int:
        return int(self.cfg["risk"].get("okx_tiers_refresh_ms", 300_000))

    def refresh_meta_if_needed(self, now_ms: int) -> dict:
        info: dict = {"refreshed": False}
        if self.hl_ctxs is None or now_ms - self.hl_ctxs_ms >= self._meta_interval():
            raw, rtt = hl_public.meta_and_ctxs()
            self.hl_ctxs = raw
            self.hl_ctxs_ms = now_ms
            self.hl_ctxs_rtt = rtt
            info["refreshed"] = True
            info["rtt_ms"] = rtt
        else:
            info["age_ms"] = now_ms - self.hl_ctxs_ms
        return info

    def refresh_tiers_if_needed(self, coins: list[str], now_ms: int) -> dict:
        info: dict = {"okx_refreshed": [], "hl_updated": []}
        for coin in coins:
            spec = symbol_spec(self.cfg, coin)
            last = self.okx_tiers_ms.get(coin, 0)
            if coin not in self.okx_tiers or now_ms - last >= self._tiers_interval():
                uly = spec["okx_inst_id"].replace("-SWAP", "")
                raw, _ = okx_public.position_tiers_isolated(uly)
                self.okx_tiers[coin] = raw.get("data") or []
                self.okx_tiers_ms[coin] = now_ms
                info["okx_refreshed"].append(coin)
            # HL tiers from cached meta
            ctx, meta = _ctx_for_coin(self.hl_ctxs, spec["hl_coin"])
            tid = meta.get("hl_margin_table_id")
            tables = meta.get("hl_margin_tables")
            max_lev = (meta.get("hl_meta_row") or {}).get("maxLeverage")
            self.hl_tiers[coin] = hl_tiers_for_coin(tables, tid, max_lev)
            info["hl_updated"].append(coin)
        return info


def _stamp_book(book: Book, sent_ms: int | None, rtt_ms: float | None) -> Book:
    book.request_sent_ms = sent_ms
    book.rtt_ms = rtt_ms
    return book


def fetch_live_snapshots(
    coins: list[str],
    cfg: dict,
    ts_ms: int,
    cache: PublicMarketCache | None = None,
) -> tuple[dict[str, Snapshot], dict]:
    """Fetch books/marks for many coins in parallel. Meta/tiers come from cache."""
    cache = cache or PublicMarketCache(cfg)
    debug: dict = {"rtts": {}, "cache": {}, "errors": []}
    debug["cache"]["meta"] = cache.refresh_meta_if_needed(ts_ms)
    debug["cache"]["tiers"] = cache.refresh_tiers_if_needed(list(coins), ts_ms)

    jobs = {}
    with ThreadPoolExecutor(max_workers=16) as pool:
        jobs[pool.submit(_timed, okx_public.ticker, "USDC-USDT")] = ("okx_usdc_usdt", None)
        for coin in coins:
            spec = symbol_spec(cfg, coin)
            inst = spec["okx_inst_id"]
            uly = inst.replace("-SWAP", "")
            jobs[pool.submit(_timed, okx_public.books, inst, 25)] = ("okx_books", coin)
            jobs[pool.submit(_timed, okx_public.ticker, inst)] = ("okx_ticker", coin)
            jobs[pool.submit(_timed, okx_public.mark_price, inst)] = ("okx_mark", coin)
            jobs[pool.submit(_timed, okx_public.index_tickers, uly)] = ("okx_index", coin)
            jobs[pool.submit(_timed, okx_public.funding_rate, inst)] = ("okx_funding", coin)
            jobs[pool.submit(_timed, hl_public.l2_book, spec["hl_coin"])] = ("hl_book", coin)

        results: dict[tuple[str, str | None], dict] = {}
        for fut in as_completed(jobs):
            key = jobs[fut]
            try:
                results[key] = fut.result()
            except Exception as e:  # noqa: BLE001
                results[key] = {"ok": False, "error": str(e), "payload": None, "rtt_ms": None, "sent_ms": None}

    def got(kind, coin=None):
        return results.get((kind, coin), {"ok": False, "payload": None, "error": "missing", "rtt_ms": None, "sent_ms": None})

    us = got("okx_usdc_usdt")
    debug["rtts"]["okx_usdc_usdt"] = us.get("rtt_ms")
    usdc_mid = None
    if us.get("ok"):
        us0 = okx_public.first(us["payload"], {})
        ub, ua = float(us0.get("bidPx") or 0), float(us0.get("askPx") or 0)
        if ub and ua:
            usdc_mid = (ub + ua) / 2.0

    snaps: dict[str, Snapshot] = {}
    metas: dict[str, dict] = {}
    for coin in coins:
        spec = symbol_spec(cfg, coin)
        meta = {"rtts": {}}
        pieces = {}
        failed = False
        for kind in ("okx_books", "okx_ticker", "okx_mark", "okx_index", "okx_funding", "hl_book"):
            r = got(kind, coin)
            meta["rtts"][kind] = r.get("rtt_ms")
            if not r.get("ok"):
                failed = True
                debug["errors"].append({"coin": coin, "kind": kind, "error": r.get("error")})
            pieces[kind] = r
        if failed or not pieces["okx_books"].get("payload") or not pieces["hl_book"].get("payload"):
            continue
        ct = float(spec["okx_ct_val"])
        okx_book = _stamp_book(
            okx_book_from_raw(pieces["okx_books"]["payload"], ct),
            pieces["okx_books"].get("sent_ms"),
            pieces["okx_books"].get("rtt_ms"),
        )
        hl_book = _stamp_book(
            hl_book_from_raw(pieces["hl_book"]["payload"]),
            pieces["hl_book"].get("sent_ms"),
            pieces["hl_book"].get("rtt_ms"),
        )
        ctx, hl_meta = _ctx_for_coin(cache.hl_ctxs, spec["hl_coin"])
        meta.update(hl_meta)
        fr0 = okx_public.first(pieces["okx_funding"].get("payload") or {}, {})
        mk0 = okx_public.first(pieces["okx_mark"].get("payload") or {}, {})
        ix0 = okx_public.first(pieces["okx_index"].get("payload") or {}, {})
        tk0 = okx_public.first(pieces["okx_ticker"].get("payload") or {}, {})
        parts = {
            "okx_book": okx_book,
            "hl_book": hl_book,
            "okx_index": float(ix0["idxPx"]) if ix0.get("idxPx") else None,
            "okx_mark": float(mk0["markPx"]) if mk0.get("markPx") else (float(tk0["last"]) if tk0.get("last") else None),
            "hl_oracle": float(ctx["oraclePx"]) if ctx and ctx.get("oraclePx") else None,
            "hl_mark": float(ctx["markPx"]) if ctx and ctx.get("markPx") else None,
            "okx_funding_rate": float(fr0["fundingRate"]) if fr0.get("fundingRate") not in (None, "") else None,
            "okx_funding_time_ms": int(fr0["fundingTime"]) if fr0.get("fundingTime") else None,
            "okx_interval_hours": interval_hours_from_okx(fr0),
            "hl_funding_hourly": float(ctx["funding"]) if ctx and ctx.get("funding") is not None else None,
            "usdc_usdt_mid": usdc_mid,
            "source": "live",
        }
        snaps[coin] = snapshot_from_parts(coin, cfg, ts_ms, parts)
        metas[coin] = meta
    return snaps, {"per_coin": metas, **debug}


def fetch_live_snapshot(coin: str, cfg: dict, ts_ms: int, cache: PublicMarketCache | None = None) -> tuple[Snapshot, dict]:
    """Single-coin wrapper around the parallel cycle fetch."""
    snaps, debug = fetch_live_snapshots([coin], cfg, ts_ms, cache)
    if coin not in snaps:
        errs = debug.get("errors") or [{"error": "snapshot failed"}]
        raise RuntimeError(f"fetch_live_snapshot failed: {errs}")
    return snaps[coin], debug.get("per_coin", {}).get(coin, debug)


def hl_tiers_for_coin(margin_tables: list, margin_table_id: int | None, max_leverage: int | None) -> list[dict]:
    if margin_tables and margin_table_id is not None:
        for item in margin_tables:
            if isinstance(item, list) and item and int(item[0]) == int(margin_table_id):
                return list((item[1] or {}).get("marginTiers") or [])
    # IDs less than 50: single tier with max leverage equal to the ID (official docs)
    if margin_table_id is not None and int(margin_table_id) < 50:
        return [{"lowerBound": "0.0", "maxLeverage": int(margin_table_id)}]
    if max_leverage:
        return [{"lowerBound": "0.0", "maxLeverage": int(max_leverage)}]
    return []
