#!/usr/bin/env python3
"""Public-API snapshot for OKX vs Hyperliquid perps. No keys, no private endpoints."""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone, timedelta
from decimal import Decimal, ROUND_HALF_UP
from pathlib import Path
from typing import Any
from zoneinfo import ZoneInfo

OUT = Path("/workspace/hl-okx-arb/research")
OUT.mkdir(parents=True, exist_ok=True)

BJT = ZoneInfo("Asia/Shanghai")
PT = ZoneInfo("America/Los_Angeles")
UTC = timezone.utc

OKX_BASE = "https://www.okx.com"
HL_INFO = "https://api.hyperliquid.xyz/info"

# Priority universe; also auto-intersect later.
SEED = [
    "BTC", "ETH", "SOL", "XRP", "DOGE", "SUI", "LINK", "AVAX",
    "BNB", "ADA", "DOT", "LTC", "BCH", "UNI", "AAVE", "TON",
    "TRX", "NEAR", "APT", "ARB", "OP", "PEPE", "WIF", "ENA",
    "HYPE", "TAO", "FIL", "ATOM", "INJ", "SEI", "TIA", "JUP",
    "WLD", "ONDO", "PENDLE", "CRV", "MKR", "LDO",
]

BANNED_PREFIXES = (
    "SKHYNIX", "SKHX", "SKHY", "SKHYNIXUSDT",
)

UA = "Mozilla/5.0 research-snapshot (public market data only)"


def now_pack() -> dict:
    n = datetime.now(tz=UTC)
    return {
        "unix_ms": int(n.timestamp() * 1000),
        "utc": n.strftime("%Y-%m-%d %H:%M:%S UTC"),
        "bjt": n.astimezone(BJT).strftime("%Y-%m-%d %H:%M:%S 北京时间 UTC+8"),
        "pt": n.astimezone(PT).strftime("%Y-%m-%d %H:%M:%S 太平洋时间 %Z"),
    }


def http_json(method: str, url: str, body: dict | None = None, timeout: int = 30) -> Any:
    data = None
    headers = {"User-Agent": UA, "Accept": "application/json"}
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read()
            return json.loads(raw.decode())
    except urllib.error.HTTPError as e:
        err_body = e.read().decode(errors="replace")[:500]
        raise RuntimeError(f"HTTP {e.code} {url} {err_body}") from e


def okx_get(path: str, params: dict | None = None) -> Any:
    q = ""
    if params:
        q = "?" + "&".join(f"{k}={v}" for k, v in params.items())
    url = f"{OKX_BASE}{path}{q}"
    return http_json("GET", url)


def hl_post(payload: dict) -> Any:
    return http_json("POST", HL_INFO, payload)


def D(x) -> Decimal:
    if x is None or x == "":
        return Decimal("NaN")
    return Decimal(str(x))


def book_metrics(bids: list, asks: list, mid: Decimal, levels_notional: int = 10) -> dict:
    """bids/asks as list of (px, sz_base). sz is in base coin."""
    if not bids or not asks or mid.is_nan() or mid <= 0:
        return {"error": "empty or invalid book"}
    best_bid = D(bids[0][0])
    best_ask = D(asks[0][0])
    spread_abs = best_ask - best_bid
    spread_bps = (spread_abs / mid) * Decimal("10000") if mid else Decimal("NaN")

    def cum_side(levels, is_bid: bool):
        cum_base = Decimal(0)
        cum_ntl = Decimal(0)
        impact_1bp = None
        impact_2bp = None
        impact_5bp = None
        top_n_ntl = Decimal(0)
        rows = []
        for i, (px_s, sz_s) in enumerate(levels):
            px, sz = D(px_s), D(sz_s)
            ntl = px * sz
            cum_base += sz
            cum_ntl += ntl
            if i < levels_notional:
                top_n_ntl += ntl
            move = (mid - px) / mid if is_bid else (px - mid) / mid
            move_bps = move * Decimal("10000")
            if impact_1bp is None and move_bps >= 1:
                impact_1bp = cum_ntl
            if impact_2bp is None and move_bps >= 2:
                impact_2bp = cum_ntl
            if impact_5bp is None and move_bps >= 5:
                impact_5bp = cum_ntl
            if i < 5:
                rows.append({"px": str(px), "sz_base": str(sz), "notional_usd": float(ntl)})
        return {
            "best": str(levels[0][0]),
            "top1_notional": float(D(levels[0][0]) * D(levels[0][1])),
            f"top{levels_notional}_notional": float(top_n_ntl),
            "cum_notional_all_returned_levels": float(cum_ntl),
            "notional_within_1bp_of_mid": float(impact_1bp) if impact_1bp is not None else None,
            "notional_within_2bp_of_mid": float(impact_2bp) if impact_2bp is not None else None,
            "notional_within_5bp_of_mid": float(impact_5bp) if impact_5bp is not None else None,
            "top5_levels": rows,
            "n_levels": len(levels),
        }

    return {
        "best_bid": str(best_bid),
        "best_ask": str(best_ask),
        "mid_from_book": str((best_bid + best_ask) / 2),
        "spread_abs": str(spread_abs),
        "spread_bps": float(spread_bps),
        "bid": cum_side(bids, True),
        "ask": cum_side(asks, False),
    }


def save(name: str, obj: Any) -> None:
    path = OUT / name
    path.write_text(json.dumps(obj, indent=2, ensure_ascii=False, default=str))
    print("wrote", path, "bytes", path.stat().st_size)


def is_banned(sym: str) -> bool:
    u = sym.upper().replace("-", "").replace(":", "").replace("/", "")
    return any(b in u for b in BANNED_PREFIXES)


def main():
    stamp = now_pack()
    errors = []
    print("START", stamp)

    # ---------- OKX instruments, tickers, USDT-USDC ----------
    inst = okx_get("/api/v5/public/instruments", {"instType": "SWAP"})
    save("okx_instruments_swap_raw.json", {"fetched": stamp, "source": f"{OKX_BASE}/api/v5/public/instruments?instType=SWAP", "payload": inst})
    okx_inst_map = {}
    for row in inst.get("data", []):
        inst_id = row.get("instId", "")
        if is_banned(inst_id):
            continue
        if row.get("state") != "live":
            continue
        if inst_id.endswith("-USDT-SWAP"):
            base = inst_id[: -len("-USDT-SWAP")]
            okx_inst_map[base] = row

    tickers = okx_get("/api/v5/market/tickers", {"instType": "SWAP"})
    save("okx_tickers_swap_raw.json", {"fetched": stamp, "source": f"{OKX_BASE}/api/v5/market/tickers?instType=SWAP", "payload": tickers})
    okx_ticker_map = {r["instId"]: r for r in tickers.get("data", [])}

    try:
        usdt_usdc = okx_get("/api/v5/market/ticker", {"instId": "USDC-USDT"})
    except Exception as e:
        usdt_usdc = {"error": str(e)}
        errors.append(f"USDC-USDT ticker: {e}")
    save("okx_usdc_usdt_ticker.json", {"fetched": now_pack(), "source": f"{OKX_BASE}/api/v5/market/ticker?instId=USDC-USDT", "payload": usdt_usdc})

    # ---------- Hyperliquid meta + ctx ----------
    hl = hl_post({"type": "metaAndAssetCtxs"})
    save("hl_metaAndAssetCtxs_raw.json", {"fetched": now_pack(), "source": "POST https://api.hyperliquid.xyz/info {type: metaAndAssetCtxs}", "payload": hl})
    if not (isinstance(hl, list) and len(hl) == 2):
        raise RuntimeError("unexpected metaAndAssetCtxs shape")
    universe = hl[0].get("universe", [])
    ctxs = hl[1]
    hl_map = {}
    for meta, ctx in zip(universe, ctxs):
        name = meta.get("name", "")
        if is_banned(name):
            continue
        if meta.get("isDelisted") or meta.get("isIsolatedOnly") and False:
            pass
        hl_map[name] = {"meta": meta, "ctx": ctx}

    # Overlap
    overlap = sorted(set(okx_inst_map) & set(hl_map))
    # Prefer seed order then the rest by 24h volume
    def okx_vol(base):
        t = okx_ticker_map.get(f"{base}-USDT-SWAP") or {}
        return float(t.get("volCcy24h") or 0) * float(t.get("last") or 0)

    seed_present = [c for c in SEED if c in overlap]
    rest = sorted([c for c in overlap if c not in seed_present], key=okx_vol, reverse=True)
    # Keep seed + top extra by volume, cap at ~16 for books / history
    focus = seed_present + rest[: max(0, 16 - len(seed_present))]
    # Always include a few deep ones
    print("overlap count", len(overlap), "focus", focus)
    save("universe_overlap.json", {
        "fetched": now_pack(),
        "okx_usdt_swap_live": sorted(okx_inst_map),
        "hl_perps": sorted(hl_map),
        "overlap": overlap,
        "focus": focus,
        "banned_skipped_note": "SKHYNIX/SKHX/SKHY and equivalents excluded from maps",
    })

    # ---------- predicted fundings (HL, includes other venues) ----------
    try:
        pred = hl_post({"type": "predictedFundings"})
        save("hl_predictedFundings_raw.json", {
            "fetched": now_pack(),
            "source": "POST https://api.hyperliquid.xyz/info {type: predictedFundings}",
            "payload": pred,
        })
    except Exception as e:
        pred = None
        errors.append(f"predictedFundings: {e}")
        print("predictedFundings failed", e)

    # ---------- per-coin live: funding, mark, books, oi ----------
    per_coin = []
    for i, coin in enumerate(focus):
        inst_id = f"{coin}-USDT-SWAP"
        row = {"coin": coin, "okx_instId": inst_id, "hl_coin": coin, "fetched": now_pack()}
        # OKX funding
        try:
            fr = okx_get("/api/v5/public/funding-rate", {"instId": inst_id})
            row["okx_funding_raw"] = fr
            time.sleep(0.05)
        except Exception as e:
            row["okx_funding_error"] = str(e)
            errors.append(f"{coin} okx funding: {e}")
            fr = {}
        # OKX mark
        try:
            mk = okx_get("/api/v5/public/mark-price", {"instType": "SWAP", "instId": inst_id})
            row["okx_mark_raw"] = mk
            time.sleep(0.05)
        except Exception as e:
            row["okx_mark_error"] = str(e)
            mk = {}
        # OKX index
        try:
            ix = okx_get("/api/v5/market/index-tickers", {"instId": inst_id.replace("-SWAP", "")})
            # index instId is BTC-USDT
            row["okx_index_raw"] = ix
            time.sleep(0.05)
        except Exception as e:
            row["okx_index_error"] = str(e)
            ix = {}
        # OKX open interest
        try:
            oi = okx_get("/api/v5/public/open-interest", {"instType": "SWAP", "instId": inst_id})
            row["okx_oi_raw"] = oi
            time.sleep(0.05)
        except Exception as e:
            row["okx_oi_error"] = str(e)
            oi = {}
        # OKX book
        try:
            bk = okx_get("/api/v5/market/books", {"instId": inst_id, "sz": "25"})
            row["okx_book_raw_meta"] = {"code": bk.get("code"), "ts": (bk.get("data") or [{}])[0].get("ts") if bk.get("data") else None, "levels_req": 25}
            time.sleep(0.05)
        except Exception as e:
            row["okx_book_error"] = str(e)
            bk = {}
        # HL book
        try:
            hlb = hl_post({"type": "l2Book", "coin": coin})
            row["hl_book_time"] = hlb.get("time") if isinstance(hlb, dict) else None
            time.sleep(0.05)
        except Exception as e:
            row["hl_book_error"] = str(e)
            hlb = {}

        inst_row = okx_inst_map[coin]
        ticker = okx_ticker_map.get(inst_id, {})
        hl_meta = hl_map[coin]["meta"]
        hl_ctx = hl_map[coin]["ctx"]

        # parse OKX book
        okx_bids = okx_asks = []
        okx_book_ts = None
        if bk.get("data"):
            d0 = bk["data"][0]
            okx_book_ts = d0.get("ts")
            okx_bids = d0.get("bids") or []
            okx_asks = d0.get("asks") or []
            # OKX book: [px, sz, liq_orders, n_orders]; sz is number of contracts? 
            # Docs: sz is quantity in contracts for SWAP. Need ctVal to convert to base.
            ct_val = D(inst_row.get("ctVal") or "1")
            def okx_levels(levels):
                out = []
                for lv in levels:
                    px = D(lv[0])
                    sz_contracts = D(lv[1])
                    sz_base = sz_contracts * ct_val
                    out.append((px, sz_base))
                return out
            okx_bids_b = okx_levels(okx_bids)
            okx_asks_b = okx_levels(okx_asks)
        else:
            okx_bids_b = okx_asks_b = []
            ct_val = D(inst_row.get("ctVal") or "1")

        # HL book: levels[0] bids, levels[1] asks; sz already in base coin
        hl_bids_b = hl_asks_b = []
        if isinstance(hlb, dict) and hlb.get("levels"):
            lv = hlb["levels"]
            hl_bids_b = [(D(x["px"]), D(x["sz"])) for x in (lv[0] if len(lv) > 0 else [])]
            hl_asks_b = [(D(x["px"]), D(x["sz"])) for x in (lv[1] if len(lv) > 1 else [])]

        okx_bid = D(ticker.get("bidPx")) if ticker.get("bidPx") else (okx_bids_b[0][0] if okx_bids_b else D("NaN"))
        okx_ask = D(ticker.get("askPx")) if ticker.get("askPx") else (okx_asks_b[0][0] if okx_asks_b else D("NaN"))
        okx_last = D(ticker.get("last")) if ticker.get("last") else D("NaN")
        okx_mid = (okx_bid + okx_ask) / 2 if (okx_bid == okx_bid and okx_ask == okx_ask) else D("NaN")
        fr0 = (fr.get("data") or [{}])[0]
        mk0 = (mk.get("data") or [{}])[0]
        okx_mark = D(mk0.get("markPx")) if mk0.get("markPx") else D(ticker.get("markPx") or "NaN")
        ix0 = (ix.get("data") or [{}])[0]
        okx_index = D(ix0.get("idxPx")) if ix0.get("idxPx") else D("NaN")
        oi0 = (oi.get("data") or [{}])[0]

        hl_mark = D(hl_ctx.get("markPx"))
        hl_mid = D(hl_ctx.get("midPx"))
        hl_oracle = D(hl_ctx.get("oraclePx"))
        hl_funding = D(hl_ctx.get("funding"))  # unit verified separately from history

        # Cross-venue executable spreads (taker both sides), in bps of average mid
        avg_mid = None
        if okx_mid == okx_mid and hl_mid == hl_mid:
            avg_mid = (okx_mid + hl_mid) / 2
        elif okx_mark == okx_mark and hl_mark == hl_mark:
            avg_mid = (okx_mark + hl_mark) / 2

        def bps(num, den):
            if den is None or den.is_nan() or den == 0 or num.is_nan():
                return None
            return float((num / den) * Decimal("10000"))

        # Long OKX / short HL: buy OKX ask, sell HL bid
        long_okx_short_hl_exec = None
        long_hl_short_okx_exec = None
        mid_spread_okx_minus_hl = None
        mark_spread_okx_minus_hl = None
        if avg_mid:
            if okx_ask == okx_ask and hl_bids_b:
                # cost to long OKX and short HL: okx_ask - hl_bid  (positive = you pay a premium to be long OKX)
                long_okx_short_hl_exec = bps(okx_ask - hl_bids_b[0][0], avg_mid)
            elif okx_ask == okx_ask and hl_mid == hl_mid:
                pass
            if hl_asks_b and okx_bid == okx_bid:
                long_hl_short_okx_exec = bps(hl_asks_b[0][0] - okx_bid, avg_mid)
            if okx_mid == okx_mid and hl_mid == hl_mid:
                mid_spread_okx_minus_hl = bps(okx_mid - hl_mid, avg_mid)
            if okx_mark == okx_mark and hl_mark == hl_mark:
                mark_spread_okx_minus_hl = bps(okx_mark - hl_mark, avg_mid)

        row_summary = {
            **row,
            "okx_instrument": {
                "instId": inst_id,
                "ctVal": inst_row.get("ctVal"),
                "ctValCcy": inst_row.get("ctValCcy"),
                "ctMult": inst_row.get("ctMult"),
                "lotSz": inst_row.get("lotSz"),
                "minSz": inst_row.get("minSz"),
                "tickSz": inst_row.get("tickSz"),
                "lever": inst_row.get("lever"),
                "uly": inst_row.get("uly"),
                "settleCcy": inst_row.get("settleCcy"),
                "ctType": inst_row.get("ctType"),
                "state": inst_row.get("state"),
                "listTime": inst_row.get("listTime"),
            },
            "okx_ticker": {
                "last": ticker.get("last"),
                "bidPx": ticker.get("bidPx"),
                "askPx": ticker.get("askPx"),
                "bidSz": ticker.get("bidSz"),
                "askSz": ticker.get("askSz"),
                "markPx": ticker.get("markPx"),
                "vol24h_contracts": ticker.get("vol24h"),
                "volCcy24h_base": ticker.get("volCcy24h"),
                "volCcy24h_quote?_ts": ticker.get("ts"),
                "ts": ticker.get("ts"),
            },
            "okx_mark_px": str(okx_mark),
            "okx_index_px": str(okx_index),
            "okx_mid": str(okx_mid),
            "okx_funding": {
                "fundingRate": fr0.get("fundingRate"),
                "nextFundingRate": fr0.get("nextFundingRate"),
                "fundingTime": fr0.get("fundingTime"),
                "nextFundingTime": fr0.get("nextFundingTime"),
                "settState": fr0.get("settState"),
                "settFundingRate": fr0.get("settFundingRate"),
                "premium": fr0.get("premium"),
                "maxFundingRate": fr0.get("maxFundingRate"),
                "minFundingRate": fr0.get("minFundingRate"),
                "interestRate": fr0.get("interestRate"),
                "formulaType": fr0.get("formulaType"),
                "method": fr0.get("method"),
                # official field names as returned; interval derived if present
                "raw_keys": sorted(fr0.keys()),
            },
            "okx_open_interest": oi0,
            "okx_book": book_metrics(okx_bids_b, okx_asks_b, okx_mid if okx_mid == okx_mid else okx_mark),
            "hl_meta": hl_meta,
            "hl_ctx": {
                "funding": hl_ctx.get("funding"),
                "openInterest_base": hl_ctx.get("openInterest"),
                "prevDayPx": hl_ctx.get("prevDayPx"),
                "dayNtlVlm": hl_ctx.get("dayNtlVlm"),
                "premium": hl_ctx.get("premium"),
                "oraclePx": hl_ctx.get("oraclePx"),
                "markPx": hl_ctx.get("markPx"),
                "midPx": hl_ctx.get("midPx"),
                "impactPxs": hl_ctx.get("impactPxs"),
                "dayBaseVlm": hl_ctx.get("dayBaseVlm"),
            },
            "hl_book": book_metrics(hl_bids_b, hl_asks_b, hl_mid if hl_mid == hl_mid else hl_mark),
            "cross": {
                "avg_mid": str(avg_mid) if avg_mid else None,
                "mid_spread_okx_minus_hl_bps": mid_spread_okx_minus_hl,
                "mark_spread_okx_minus_hl_bps": mark_spread_okx_minus_hl,
                "exec_long_okx_short_hl_bps": long_okx_short_hl_exec,  # okx_ask - hl_bid
                "exec_long_hl_short_okx_bps": long_hl_short_okx_exec,  # hl_ask - okx_bid
                "note": "exec spreads are top-of-book taker-taker, in bps of average mid; positive means the long-leg ask is above the short-leg bid (you pay that premium to put the spread on).",
            },
        }
        # drop bulky raws from summary (kept key fields)
        for k in list(row_summary):
            if k.endswith("_raw") or k.endswith("_raw_meta"):
                # keep funding raw compact already
                if k in ("okx_funding_raw", "okx_mark_raw", "okx_index_raw", "okx_oi_raw", "okx_book_raw_meta", "hl_book_time"):
                    continue
                row_summary.pop(k, None)
        # actually remove bulky
        for k in ("okx_funding_raw", "okx_mark_raw", "okx_index_raw", "okx_oi_raw"):
            row_summary.pop(k, None)

        per_coin.append(row_summary)
        mid_s = mid_spread_okx_minus_hl
        print(f"[{i+1}/{len(focus)}] {coin} mid_spread_bps={mid_s} okx_fr={fr0.get('fundingRate')} hl_fr={hl_ctx.get('funding')}")

    save("per_coin_live.json", {"fetched": now_pack(), "coins": per_coin, "errors": errors})

    # ---------- funding history: last 7 days ----------
    hist = {}
    start_ms = int((datetime.now(tz=UTC) - timedelta(days=7)).timestamp() * 1000)
    end_ms = int(datetime.now(tz=UTC).timestamp() * 1000)
    hist_coins = focus[:12]  # cap
    for coin in hist_coins:
        inst_id = f"{coin}-USDT-SWAP"
        entry = {"coin": coin, "start_ms": start_ms, "end_ms": end_ms}
        # OKX history paginate if needed; limit 100
        try:
            oh = okx_get("/api/v5/public/funding-rate-history", {"instId": inst_id, "limit": "100"})
            entry["okx_source"] = f"{OKX_BASE}/api/v5/public/funding-rate-history?instId={inst_id}&limit=100"
            entry["okx_rows"] = oh.get("data") or []
            time.sleep(0.08)
        except Exception as e:
            entry["okx_error"] = str(e)
            errors.append(f"{coin} okx hist: {e}")
        try:
            hh = hl_post({"type": "fundingHistory", "coin": coin, "startTime": start_ms, "endTime": end_ms})
            entry["hl_source"] = "POST https://api.hyperliquid.xyz/info {type: fundingHistory}"
            entry["hl_rows"] = hh if isinstance(hh, list) else hh
            time.sleep(0.08)
        except Exception as e:
            entry["hl_error"] = str(e)
            errors.append(f"{coin} hl hist: {e}")
        hist[coin] = entry
        print("hist", coin, "okx", len(entry.get("okx_rows") or []), "hl", len(entry.get("hl_rows") or []) if isinstance(entry.get("hl_rows"), list) else "err")

    save("funding_history_7d.json", {"fetched": now_pack(), "window_days": 7, "start_ms": start_ms, "end_ms": end_ms, "coins": hist, "errors": errors})

    # ---------- summarize funding unit from HL history vs live ----------
    unit_check = {}
    for coin, entry in hist.items():
        rows = entry.get("hl_rows") or []
        if not isinstance(rows, list) or not rows:
            continue
        rates = [D(r.get("fundingRate")) for r in rows if r.get("fundingRate") is not None]
        times = [int(r.get("time")) for r in rows if r.get("time")]
        dts = []
        st = sorted(times)
        for a, b in zip(st, st[1:]):
            dts.append((b - a) / 1000 / 60)  # minutes
        unit_check[coin] = {
            "n": len(rows),
            "median_interval_min": float(sorted(dts)[len(dts)//2]) if dts else None,
            "p50_abs_rate": float(sorted(abs(x) for x in rates)[len(rates)//2]) if rates else None,
            "latest_rate": str(rates[-1]) if rates else None,
            "latest_time": rows[-1].get("time") if rows else None,
            "sample_keys": sorted(set().union(*[set(r.keys()) for r in rows[:3]])) if rows else [],
        }
    save("hl_funding_unit_check.json", {"fetched": now_pack(), "note": "Compare history spacing and magnitude vs live ctx.funding to infer whether API funding is hourly or 8h-equivalent.", "per_coin": unit_check})

    save("collect_errors.json", {"fetched": now_pack(), "errors": errors})
    print("DONE errors", len(errors))


if __name__ == "__main__":
    main()
