"""Analysis-only scan of already-connected same-underlying buckets.

Public marks, lasts, and oracles only. No order book is read, and none is
invented. No order is submitted, no private endpoint is called, and no API
key is read. Intents returned by a plugin are discarded.

A positive funding rate means longs pay shorts. A missing rate is left
unknown. It is not stored as zero. Bybit funding is not scored.
"""
from __future__ import annotations

import json
from datetime import datetime, timezone
from itertools import combinations
from pathlib import Path
from zoneinfo import ZoneInfo

from paper.config import active_coins, entry_threshold_bps
from paper.data import hl_public, okx_public
from paper.data.httputil import request_json
from paper.engine.signals import quote_freshness_ms
from paper.strategies.funding_math import known_edge_bps
from paper.strategies.registry import create_strategy
from paper.strategies.risk_limits import round_trip_hurdle_bps
from paper.strategies.types import BookView, FundingView, StrategyContext, VenueSettlement
from paper.venues.clock import edge_from_projected, project_settlement, resolve_interval
from paper.venues.costs import pair_cost
from paper.venues.cross_sim import PAIRS, _cfg_for
from paper.venues.paths import assert_safe_report_path
from paper.venues.registry import get_venue, is_locked_hl_okx, list_venues, skipped_venues

BJT = ZoneInfo("Asia/Shanghai")
PT = ZoneInfo("America/Los_Angeles")
_HOUR_MS = 3_600_000
_HOLD_MS = 24 * _HOUR_MS

RATE_CONVENTION = "positive funding rate means longs pay shorts"
ORDERS_SUBMITTED = False

# Same instrument ids the BTC/ETH cache fetch uses, plus SOL and the Bybit
# symbol that a public ticker would use. Bybit is still not scored for funding.
COIN_SYMBOLS = {
    "BTC": {
        "okx": "BTC-USDT-SWAP",
        "bitget": "BTCUSDT",
        "gate": "BTC_USDT",
        "hl": "BTC",
        "kraken": "PF_XBTUSD",
        "dydx": "BTC-USD",
        "bybit": "BTCUSDT",
    },
    "ETH": {
        "okx": "ETH-USDT-SWAP",
        "bitget": "ETHUSDT",
        "gate": "ETH_USDT",
        "hl": "ETH",
        "kraken": "PF_ETHUSD",
        "dydx": "ETH-USD",
        "bybit": "ETHUSDT",
    },
    "SOL": {
        "okx": "SOL-USDT-SWAP",
        "bitget": "SOLUSDT",
        "gate": "SOL_USDT",
        "hl": "SOL",
        "kraken": "PF_SOLUSD",
        "dydx": "SOL-USD",
        "bybit": "SOLUSDT",
    },
}

BYBIT_BLOCK_NOTE = (
    "Bybit v5 market API returned HTTP 403 from this host. "
    "No live Bybit price was read. Bybit funding was not scored and was not treated as zero."
)


def _num(value) -> float | None:
    if value is None or value == "":
        return None
    try:
        return float(value)
    except (TypeError, ValueError):
        return None


def _iso_ms(text: str) -> int | None:
    if not text:
        return None
    try:
        stamp = datetime.fromisoformat(str(text).replace("Z", "+00:00"))
    except ValueError:
        return None
    return int(stamp.timestamp() * 1000)


def _freshness(exchange_ts_ms: int | None, fetched_at_ms: int, limit_ms: int) -> tuple[bool, str, int | None]:
    if exchange_ts_ms is None:
        return True, "fetched_this_scan_no_exchange_clock", None
    age = int(fetched_at_ms) - int(exchange_ts_ms)
    if -30_000 <= age <= int(limit_ms):
        return True, "exchange_clock", age
    return False, "stale_exchange_clock", age


def _now_ms() -> int:
    return int(datetime.now(timezone.utc).timestamp() * 1000)


def _clocks(now_ms: int) -> dict:
    utc = datetime.fromtimestamp(now_ms / 1000.0, tz=timezone.utc)
    return {
        "utc": utc.strftime("%Y-%m-%d %H:%M:%S UTC"),
        "beijing": utc.astimezone(BJT).strftime("%Y-%m-%d %H:%M:%S"),
        "pacific": utc.astimezone(PT).strftime("%Y-%m-%d %H:%M:%S"),
        "unix_ms": int(now_ms),
    }


def ordered_pairs() -> list[tuple[str, str]]:
    """Every registered venue pair. HL+OKX is ordered okx/hl. Shortlist order is kept."""
    names = [venue.name for venue in list_venues()]
    found = []
    seen = set()
    for left, right in combinations(names, 2):
        if is_locked_hl_okx(left, right):
            pair = ("okx", "hl")
        else:
            pair = next(((a, b) for a, b in PAIRS if {a, b} == {left, right}), tuple(sorted((left, right))))
        if pair not in seen:
            seen.add(pair)
            found.append(pair)
    return found


def _comparison_price(raw: float, quote: str, other_quote: str, fx: dict) -> tuple[float | None, str | None]:
    """Return the price used in the spread, and a skip reason when FX is missing.

    Same-quote pairs are not converted: the FX factor would cancel, and a
    missing print must not be replaced with 1.0. Mixed quotes need both prints.
    """
    if quote == other_quote:
        return float(raw), None
    if quote == "USD":
        return float(raw), None
    row = (fx or {}).get(quote) or {}
    rate = _num(row.get("price"))
    if rate is None or rate <= 0:
        return None, f"missing_{quote.lower()}_fx"
    return float(raw) * rate, None


def _spread_bps(left: float, right: float) -> float | None:
    mid = (left + right) / 2.0
    if mid == 0:
        return None
    return (left - right) / mid * 10000.0


def _events(funding: dict | None) -> list[tuple[int, float]] | None:
    if not funding or funding.get("error"):
        return None
    raw = funding.get("events")
    if raw is None:
        return None
    rows = []
    for item in raw:
        ts, rate = item[0], item[1]
        if ts is None or rate is None:
            continue
        rows.append((int(ts), float(rate)))
    rows.sort()
    return rows


def _project(funding: dict | None, now_ms: int, venue: str) -> dict:
    events = _events(funding)
    note = "" if not funding else str(funding.get("note") or "")
    error = None if not funding else funding.get("error")
    if events is None:
        return {
            "rate": None,
            "next_ms": None,
            "interval_hours": None,
            "interval_source": "missing",
            "note": note or error or f"{venue} funding history was not read",
            "error": error,
        }
    published = None if not funding else funding.get("published_interval_hours")
    if published is None:
        published = get_venue(venue).published_interval_hours
    interval, source = resolve_interval(published, [ts for ts, _ in events])
    rate, nxt = project_settlement(events, now_ms, interval)
    return {
        "rate": rate,
        "next_ms": nxt,
        "interval_hours": interval,
        "interval_source": source,
        "note": note,
        "error": error,
    }


def _distance(hurdle: float | None, magnitude: float | None) -> float | None:
    if hurdle is None or magnitude is None:
        return None
    return float(hurdle) - float(magnitude)


def _standin_book(venue: str, symbol: str, coin: str, price: float) -> BookView:
    """One public print, not a book. Depth ladders stay empty."""
    return BookView(
        venue=venue,
        symbol=symbol,
        coin=coin,
        bid=price,
        ask=price,
        mark=None,
        executable=False,
        bids=(),
        asks=(),
    )


def _funding_edge(now_ms: int, left: dict, right: dict) -> dict:
    """Score one next already-printed settlement per venue. Missing stays unknown."""
    both_rates = left["rate"] is not None and right["rate"] is not None
    both_clocks = (
        left["interval_hours"] is not None
        and right["interval_hours"] is not None
        and left["next_ms"] is not None
        and right["next_ms"] is not None
    )
    if not both_rates or not both_clocks:
        return {
            "known": False,
            "scored": False,
            "best_bps": None,
            "direction": None,
            "note": " ".join(n for n in (left.get("note"), right.get("note")) if n),
        }
    edge = edge_from_projected(
        now_ms=now_ms,
        hold_ms=_HOLD_MS,
        left_rate=left["rate"],
        left_next_ms=left["next_ms"],
        left_interval_h=left["interval_hours"],
        right_rate=right["rate"],
        right_next_ms=right["next_ms"],
        right_interval_h=right["interval_hours"],
    )
    scored = bool(edge["scored_left"] or edge["scored_right"])
    return {
        "known": True,
        "scored": scored,
        "best_bps": float(edge["best_bps"]) if scored else None,
        "direction": edge["direction"] if scored else None,
        "detail": edge,
        "note": "",
    }


def _row_base(**kwargs) -> dict:
    row = {
        "orders_submitted": False,
        "executable_book": False,
        "funding_rate_convention": RATE_CONVENTION,
        "missing_funding_as_zero": False,
    }
    row.update(kwargs)
    return row


def _skip(coin, left, right, reason, **extra) -> dict:
    return _row_base(
        coin=coin,
        left=left,
        right=right,
        pair=f"{left}/{right}",
        locked_hl_okx=is_locked_hl_okx(left, right),
        status="skipped",
        skip_reason=reason,
        fresh=False,
        spread_bps=None,
        basis_hurdle_bps=None,
        distance_to_basis_hurdle_bps=None,
        basis_clears=None,
        next_known_funding_bps=None,
        funding_hurdle_bps=None,
        distance_to_funding_hurdle_bps=None,
        funding_clears=None,
        funding_known=False,
        **extra,
    )


def _quote_for(quotes: dict, venue: str, coin: str) -> dict | None:
    return quotes.get((venue, coin))


def _scan_one(cfg: dict, coin: str, left: str, right: str, quotes: dict, fundings: dict, fx: dict, now_ms: int, symbols: dict) -> dict:
    syms = symbols.get(coin) or {}
    left_symbol = syms.get(left)
    right_symbol = syms.get(right)
    if not left_symbol or not right_symbol:
        return _skip(coin, left, right, "no_symbol_for_coin")
    lq = _quote_for(quotes, left, coin)
    rq = _quote_for(quotes, right, coin)
    if lq is None or lq.get("error") or lq.get("price") is None:
        return _skip(coin, left, right, "missing_left_quote", detail=None if lq is None else lq.get("error") or lq.get("freshness"))
    if rq is None or rq.get("error") or rq.get("price") is None:
        return _skip(coin, left, right, "missing_right_quote", detail=None if rq is None else rq.get("error") or rq.get("freshness"))
    if not lq.get("fresh") or not rq.get("fresh"):
        return _skip(
            coin,
            left,
            right,
            "stale_quote",
            left_price_kind=lq.get("price_kind"),
            right_price_kind=rq.get("price_kind"),
            left_freshness=lq.get("freshness"),
            right_freshness=rq.get("freshness"),
            left_age_ms=lq.get("age_ms"),
            right_age_ms=rq.get("age_ms"),
        )
    left_px, left_fx_reason = _comparison_price(float(lq["price"]), lq["quote_ccy"], rq["quote_ccy"], fx)
    right_px, right_fx_reason = _comparison_price(float(rq["price"]), rq["quote_ccy"], lq["quote_ccy"], fx)
    fx_reason = left_fx_reason or right_fx_reason
    if fx_reason or left_px is None or right_px is None:
        return _skip(coin, left, right, fx_reason or "missing_fx")
    spread = _spread_bps(left_px, right_px)
    if spread is None:
        return _skip(coin, left, right, "bad_spread")
    left_proj = _project(fundings.get((left, coin)), now_ms, left)
    right_proj = _project(fundings.get((right, coin)), now_ms, right)
    funding = _funding_edge(now_ms, left_proj, right_proj)
    fresh = True
    common = dict(
        coin=coin,
        left=left,
        right=right,
        pair=f"{left}/{right}",
        locked_hl_okx=is_locked_hl_okx(left, right),
        status="scanned",
        skip_reason=None,
        fresh=fresh,
        left_symbol=left_symbol,
        right_symbol=right_symbol,
        left_price=float(lq["price"]),
        right_price=float(rq["price"]),
        left_price_kind=lq.get("price_kind"),
        right_price_kind=rq.get("price_kind"),
        left_quote=lq.get("quote_ccy"),
        right_quote=rq.get("quote_ccy"),
        fx_applied=lq.get("quote_ccy") != rq.get("quote_ccy"),
        left_freshness=lq.get("freshness"),
        right_freshness=rq.get("freshness"),
        left_age_ms=lq.get("age_ms"),
        right_age_ms=rq.get("age_ms"),
        spread_bps=spread,
        left_funding_rate=left_proj["rate"],
        right_funding_rate=right_proj["rate"],
        left_next_funding_ms=left_proj["next_ms"],
        right_next_funding_ms=right_proj["next_ms"],
        left_interval_hours=left_proj["interval_hours"],
        right_interval_hours=right_proj["interval_hours"],
        funding_known=funding["known"],
        funding_scored=funding["scored"],
        funding_direction=funding.get("direction"),
        funding_note=funding.get("note") or "",
    )
    if is_locked_hl_okx(left, right):
        basis_hurdle = float(entry_threshold_bps(cfg, coin))
        funding_hurdle = float(round_trip_hurdle_bps(cfg, {}))
        basis_clears = abs(spread) + 1e-12 >= basis_hurdle
        if funding["scored"] and funding["best_bps"] is not None:
            edge = known_edge_bps(
                now_ms=now_ms,
                hold_ms=_HOLD_MS,
                okx_rate=left_proj["rate"] if left == "okx" else right_proj["rate"],
                okx_next_ms=left_proj["next_ms"] if left == "okx" else right_proj["next_ms"],
                okx_interval_hours=left_proj["interval_hours"] if left == "okx" else right_proj["interval_hours"],
                hl_hourly=left_proj["rate"] if left == "hl" else right_proj["rate"],
                hl_next_ms=left_proj["next_ms"] if left == "hl" else right_proj["next_ms"],
            )
            funding_hurdle = float(round_trip_hurdle_bps(cfg, {}))
            funding_clears = float(edge["best_bps"]) + 1e-12 >= funding_hurdle and float(edge["best_bps"]) > 0
            next_bps = float(edge["best_bps"])
        else:
            funding_clears = None
            next_bps = None
        return _row_base(
            **common,
            next_known_funding_bps=next_bps,
            plugin_intents_discarded=0,
            basis_hurdle_bps=basis_hurdle,
            basis_hurdle_source="locked_entry_threshold",
            basis_hurdle_formula=f"config entry threshold {basis_hurdle:.4g} bps (32 major / 40 alt). Not the cross-venue taker formula.",
            distance_to_basis_hurdle_bps=_distance(basis_hurdle, abs(spread)),
            basis_clears=basis_clears,
            funding_hurdle_bps=funding_hurdle,
            funding_hurdle_source="locked_round_trip_27",
            distance_to_funding_hurdle_bps=_distance(funding_hurdle, next_bps),
            funding_clears=funding_clears,
            plugin="locked_hl_okx_thresholds",
            hl_okx_basis_invoked=False,
        )
    cost = pair_cost(get_venue(left), get_venue(right))
    hurdle = float(cost["entry_hurdle_bps"])
    settlements = (
        VenueSettlement(left, left_proj["rate"], left_proj["next_ms"], left_proj["interval_hours"], left_proj["interval_source"]),
        VenueSettlement(right, right_proj["rate"], right_proj["next_ms"], right_proj["interval_hours"], right_proj["interval_source"]),
    )
    books = [
        _standin_book(left, left_symbol, coin, left_px),
        _standin_book(right, right_symbol, coin, right_px),
    ]
    ctx = StrategyContext(
        now_ms=now_ms,
        equity=float(cfg["capital_usd"]),
        books=books,
        funding=[FundingView(coin=coin, settlements=settlements)],
    )
    basis = create_strategy("cross_venue_basis", _cfg_for(cfg, "cross_venue_basis", coin, left, right))
    carry = create_strategy("cross_venue_funding", _cfg_for(cfg, "cross_venue_funding", coin, left, right))
    basis.on_start(ctx)
    carry.on_start(ctx)
    basis_intents = basis.on_bar(ctx) or []
    carry_intents = carry.on_bar(ctx) or []
    # Intents are not orders. Nothing in this module submits them.
    discarded = len(basis_intents) + len(carry_intents)
    bdiag = basis.last_diagnostics or {}
    fdiag = carry.last_diagnostics or {}
    plugin_spread = bdiag.get("spread_bps")
    if plugin_spread is not None:
        spread = float(plugin_spread)
    basis_clears = bool(bdiag.get("enter"))
    if funding["scored"] and funding["best_bps"] is not None and fdiag.get("funding_known"):
        next_bps = float(fdiag.get("best_bps"))
        funding_clears = bool(fdiag.get("enter"))
    else:
        next_bps = None
        funding_clears = None
    common["spread_bps"] = spread
    return _row_base(
        **common,
        basis_hurdle_bps=hurdle,
        basis_hurdle_source="pair_cost",
        basis_hurdle_formula=cost["formula"],
        distance_to_basis_hurdle_bps=_distance(hurdle, abs(spread)),
        basis_clears=basis_clears,
        funding_hurdle_bps=hurdle,
        funding_hurdle_source="pair_cost",
        distance_to_funding_hurdle_bps=_distance(hurdle, next_bps),
        funding_clears=funding_clears,
        next_known_funding_bps=next_bps,
        plugin="cross_venue_basis+cross_venue_funding",
        plugin_intents_discarded=discarded,
        copied_hl_okx_gates=False,
    )


def scan_from_quotes(
    cfg: dict,
    quotes: dict,
    fundings: dict,
    fx: dict,
    *,
    now_ms: int | None = None,
    coins: list[str] | None = None,
    symbols: dict | None = None,
    probes: dict | None = None,
) -> dict:
    now = _now_ms() if now_ms is None else int(now_ms)
    coin_list = list(coins) if coins is not None else active_coins(cfg)
    book = symbols if symbols is not None else COIN_SYMBOLS
    rows = []
    for coin in coin_list:
        for left, right in ordered_pairs():
            try:
                rows.append(_scan_one(cfg, coin, left, right, quotes, fundings, fx, now, book))
            except Exception as exc:  # noqa: BLE001
                rows.append(_skip(coin, left, right, "error", detail=str(exc)))
    scanned = [row for row in rows if row["status"] == "scanned"]
    return {
        "analysis_only": True,
        "orders_submitted": ORDERS_SUBMITTED,
        "keys_used": False,
        "private_api_called": False,
        "paper_rerun": False,
        "live_orders_flag": False,
        "default_strategy_unchanged": cfg.get("strategy"),
        "funding_rate_convention": RATE_CONVENTION,
        "missing_funding_is_not_zero": True,
        "clock": _clocks(now),
        "shared_risk": {
            "capital_usd": cfg.get("capital_usd"),
            "leverage": cfg.get("leverage"),
            "leverage_cap": cfg.get("leverage_cap"),
            "soft_drawdown_pct": (cfg.get("risk") or {}).get("soft_drawdown_pct"),
            "hard_drawdown_pct": (cfg.get("risk") or {}).get("hard_drawdown_pct"),
            "daily_loss_pct": (cfg.get("risk") or {}).get("daily_loss_pct"),
            "single_trade_loss_pct_of_capital": (cfg.get("risk") or {}).get("single_trade_loss_pct_of_capital"),
            "isolated": True,
            "applied_to_an_order": False,
        },
        "quote_freshness_ms": quote_freshness_ms(cfg),
        "coins": coin_list,
        "pairs": [f"{a}/{b}" for a, b in ordered_pairs()],
        "skipped_registry": skipped_venues(),
        "probes": probes or {},
        "fx": fx,
        "counts": {
            "buckets": len(rows),
            "scanned": len(scanned),
            "skipped": len(rows) - len(scanned),
            "basis_clears": sum(1 for row in scanned if row.get("basis_clears") is True),
            "funding_clears": sum(1 for row in scanned if row.get("funding_clears") is True),
            "funding_unknown": sum(1 for row in scanned if row.get("next_known_funding_bps") is None),
        },
        "rows": rows,
        "not_run": [
            "SOL and other-coin historical cross-venue backtests were not run in this pass. No new backtest/data/xvenue cache was written. CROSS_VENUE_PAIRS.md was not rewritten.",
            "Binance was not added. This scan records the live fee-page and fapi probe in probes.binance.",
        ],
    }


def _probe(url: str, timeout: float = 12.0) -> dict:
    import urllib.error
    import urllib.request

    req = urllib.request.Request(
        url,
        headers={"User-Agent": "hl-okx-arb-paper/0.1 (public market data only)", "Accept": "application/json,text/html"},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            body = resp.read(4000)
            text = body.decode("utf-8", errors="replace")
            lowered = text.lower()
            return {
                "url": url,
                "status": int(resp.status),
                "body_bytes_read": len(body),
                "waf_challenge": ("awswaf" in lowered or "challenge.js" in lowered),
                "looks_like_taker_schedule": ("taker" in lowered and "0.0" in text and len(body) > 200 and "awswaf" not in lowered),
                "error": None,
            }
    except urllib.error.HTTPError as exc:
        err_body = exc.read(300).decode("utf-8", errors="replace")
        return {"url": url, "status": int(exc.code), "body_bytes_read": len(err_body), "looks_like_taker_schedule": False, "error": err_body[:180]}
    except Exception as exc:  # noqa: BLE001
        return {"url": url, "status": None, "body_bytes_read": 0, "looks_like_taker_schedule": False, "error": str(exc)[:180]}


def _quote(
    *,
    venue: str,
    coin: str,
    symbol: str,
    price: float | None,
    price_kind: str | None,
    quote_ccy: str,
    exchange_ts_ms: int | None,
    fetched_at_ms: int,
    limit_ms: int,
    source: str,
    error: str | None = None,
) -> dict:
    if error or price is None or price_kind is None:
        return {
            "venue": venue,
            "coin": coin,
            "symbol": symbol,
            "price": None,
            "price_kind": None,
            "quote_ccy": quote_ccy,
            "exchange_ts_ms": exchange_ts_ms,
            "fetched_at_ms": fetched_at_ms,
            "fresh": False,
            "freshness": "error",
            "age_ms": None,
            "source": source,
            "error": error or "missing_price",
        }
    fresh, how, age = _freshness(exchange_ts_ms, fetched_at_ms, limit_ms)
    return {
        "venue": venue,
        "coin": coin,
        "symbol": symbol,
        "price": float(price),
        "price_kind": price_kind,
        "quote_ccy": quote_ccy,
        "exchange_ts_ms": exchange_ts_ms,
        "fetched_at_ms": fetched_at_ms,
        "fresh": fresh,
        "freshness": how,
        "age_ms": age,
        "source": source,
        "error": None,
    }


def _funding(venue: str, coin: str, events, published, note: str, error: str | None = None) -> dict:
    return {
        "venue": venue,
        "coin": coin,
        "events": events,
        "published_interval_hours": published,
        "note": note,
        "error": error,
    }


def _index_symbols(coins: list[str], venue: str) -> dict[str, str]:
    out = {}
    for coin in coins:
        symbol = (COIN_SYMBOLS.get(coin) or {}).get(venue)
        if symbol:
            out[coin] = symbol
    return out


def _take_price(mark, last, oracle) -> tuple[float | None, str | None]:
    mark_px = _num(mark)
    if mark_px is not None:
        return mark_px, "mark"
    last_px = _num(last)
    if last_px is not None:
        return last_px, "last"
    oracle_px = _num(oracle)
    if oracle_px is not None:
        return oracle_px, "oracle"
    return None, None


def fetch_public_snapshot(cfg: dict, now_ms: int | None = None) -> dict:
    """Read public quotes and already-printed funding. One venue failure does not stop the scan."""
    now = _now_ms() if now_ms is None else int(now_ms)
    limit = quote_freshness_ms(cfg)
    coins = [coin for coin in active_coins(cfg) if coin in COIN_SYMBOLS]
    quotes: dict[tuple[str, str], dict] = {}
    fundings: dict[tuple[str, str], dict] = {}
    probes = {
        "binance_fapi": _probe("https://fapi.binance.com/fapi/v1/ticker/price?symbol=BTCUSDT"),
        "binance_fee_page": _probe("https://www.binance.com/en/fee/futureFee"),
        "bybit_v5_ticker": _probe("https://api.bybit.com/v5/market/tickers?category=linear&symbol=BTCUSDT"),
    }
    fee = probes["binance_fee_page"]
    fapi = probes["binance_fapi"]
    probes["binance"] = {
        "added": False,
        "reason": (
            f"fapi.binance.com status {fapi.get('status')}. "
            f"https://www.binance.com/en/fee/futureFee status {fee.get('status')}, "
            f"body bytes read {fee.get('body_bytes_read')}, "
            f"aws waf challenge {fee.get('waf_challenge')}, "
            f"taker schedule visible {fee.get('looks_like_taker_schedule')}. "
            "Binance was not added. No taker fee was invented."
        ),
    }

    def fail_venue(venue: str, message: str, funding_note: str) -> None:
        spec = get_venue(venue)
        for coin, symbol in _index_symbols(coins, venue).items():
            quotes[(venue, coin)] = _quote(
                venue=venue,
                coin=coin,
                symbol=symbol,
                price=None,
                price_kind=None,
                quote_ccy=spec.quote,
                exchange_ts_ms=None,
                fetched_at_ms=now,
                limit_ms=limit,
                source="",
                error=message,
            )
            fundings[(venue, coin)] = _funding(venue, coin, None, spec.published_interval_hours, funding_note, error=message)

    def run_venue(venue: str, fn) -> None:
        try:
            fn()
        except Exception as exc:  # noqa: BLE001
            fail_venue(venue, str(exc), f"{venue} funding was not read ({exc}). It was not set to zero.")

    def fetch_okx() -> None:
        spec = get_venue("okx")
        marks, _ = request_json("GET", "https://www.okx.com/api/v5/public/mark-price?instType=SWAP", timeout=30)
        tickers, _ = request_json("GET", "https://www.okx.com/api/v5/market/tickers?instType=SWAP", timeout=30)
        mark_rows = {row.get("instId"): row for row in (marks.get("data") or [])}
        last_rows = {row.get("instId"): row for row in (tickers.get("data") or [])}
        fetched = _now_ms()
        for coin, symbol in _index_symbols(coins, "okx").items():
            mark = mark_rows.get(symbol) or {}
            last = last_rows.get(symbol) or {}
            price, kind = _take_price(mark.get("markPx"), last.get("last"), None)
            ts = _num(mark.get("ts") if kind == "mark" else last.get("ts"))
            quotes[("okx", coin)] = _quote(
                venue="okx",
                coin=coin,
                symbol=symbol,
                price=price,
                price_kind=kind,
                quote_ccy=spec.quote,
                exchange_ts_ms=None if ts is None else int(ts),
                fetched_at_ms=fetched,
                limit_ms=limit,
                source="https://www.okx.com/api/v5/public/mark-price and /api/v5/market/tickers",
                error=None if price is not None else f"{symbol} missing from OKX public mark and ticker",
            )
            try:
                hist, _ = okx_public.funding_rate_history(symbol, limit=8)
                events = []
                for row in hist.get("data") or []:
                    rate = _num(row.get("realizedRate"))
                    if rate is None:
                        rate = _num(row.get("fundingRate"))
                    ts_f = _num(row.get("fundingTime"))
                    if rate is None or ts_f is None:
                        continue
                    events.append((int(ts_f), rate))
                fundings[("okx", coin)] = _funding(
                    "okx",
                    coin,
                    events,
                    spec.published_interval_hours,
                    "OKX funding-rate-history realized print. The live predicted fundingRate was not scored.",
                )
            except Exception as exc:  # noqa: BLE001
                fundings[("okx", coin)] = _funding(
                    "okx",
                    coin,
                    None,
                    spec.published_interval_hours,
                    f"OKX funding history failed ({exc}). Not set to zero.",
                    error=str(exc),
                )

    def fetch_hl() -> None:
        spec = get_venue("hl")
        raw, _ = hl_public.meta_and_ctxs()
        universe = raw[0]["universe"]
        ctxs = raw[1]
        by_name = {row["name"]: ctxs[i] for i, row in enumerate(universe) if i < len(ctxs)}
        fetched = _now_ms()
        for coin, symbol in _index_symbols(coins, "hl").items():
            ctx = by_name.get(symbol) or {}
            price, kind = _take_price(ctx.get("markPx"), None, None)
            quotes[("hl", coin)] = _quote(
                venue="hl",
                coin=coin,
                symbol=symbol,
                price=price,
                price_kind=kind,
                quote_ccy=spec.quote,
                exchange_ts_ms=None,
                fetched_at_ms=fetched,
                limit_ms=limit,
                source="https://api.hyperliquid.xyz/info metaAndAssetCtxs markPx",
                error=None if price is not None else f"{symbol} missing from HL meta",
            )
            try:
                batch, _ = hl_public.funding_history(symbol, now - 48 * _HOUR_MS, now)
                events = []
                if isinstance(batch, list):
                    for row in batch:
                        ts_f = _num(row.get("time"))
                        rate = _num(row.get("fundingRate"))
                        if ts_f is None or rate is None:
                            continue
                        events.append((int(ts_f), rate))
                fundings[("hl", coin)] = _funding(
                    "hl",
                    coin,
                    events,
                    spec.published_interval_hours,
                    "HL fundingHistory print. The asset-ctx funding field is the live estimate and was not scored.",
                )
            except Exception as exc:  # noqa: BLE001
                fundings[("hl", coin)] = _funding(
                    "hl",
                    coin,
                    None,
                    spec.published_interval_hours,
                    f"HL funding history failed ({exc}). Not set to zero.",
                    error=str(exc),
                )

    def fetch_bitget() -> None:
        spec = get_venue("bitget")
        doc, _ = request_json(
            "GET",
            "https://api.bitget.com/api/v2/mix/market/tickers?productType=USDT-FUTURES",
            timeout=30,
        )
        rows = {row.get("symbol"): row for row in (doc.get("data") or [])}
        batch_ts = _num(doc.get("requestTime"))
        fetched = _now_ms()
        for coin, symbol in _index_symbols(coins, "bitget").items():
            row = rows.get(symbol) or {}
            price, kind = _take_price(row.get("markPrice"), row.get("lastPr"), None)
            ts = _num(row.get("ts")) or batch_ts
            quotes[("bitget", coin)] = _quote(
                venue="bitget",
                coin=coin,
                symbol=symbol,
                price=price,
                price_kind=kind,
                quote_ccy=spec.quote,
                exchange_ts_ms=None if ts is None else int(ts),
                fetched_at_ms=fetched,
                limit_ms=limit,
                source="https://api.bitget.com/api/v2/mix/market/tickers markPrice",
                error=None if price is not None else f"{symbol} missing from Bitget tickers",
            )
            try:
                hist, _ = request_json(
                    "GET",
                    "https://api.bitget.com/api/v2/mix/market/history-fund-rate"
                    f"?symbol={symbol}&productType=usdt-futures&pageSize=8&pageNo=1",
                    timeout=20,
                )
                events = []
                for item in hist.get("data") or []:
                    ts_f = _num(item.get("fundingTime"))
                    rate = _num(item.get("fundingRate"))
                    if ts_f is None or rate is None:
                        continue
                    events.append((int(ts_f), rate))
                fundings[("bitget", coin)] = _funding(
                    "bitget",
                    coin,
                    events,
                    spec.published_interval_hours,
                    "Bitget history-fund-rate print. The ticker fundingRate was not scored.",
                )
            except Exception as exc:  # noqa: BLE001
                fundings[("bitget", coin)] = _funding(
                    "bitget",
                    coin,
                    None,
                    spec.published_interval_hours,
                    f"Bitget funding history failed ({exc}). Not set to zero.",
                    error=str(exc),
                )

    def fetch_gate() -> None:
        spec = get_venue("gate")
        rows, _ = request_json("GET", "https://api.gateio.ws/api/v4/futures/usdt/tickers", timeout=30)
        by_contract = {row.get("contract"): row for row in (rows or [])}
        fetched = _now_ms()
        for coin, symbol in _index_symbols(coins, "gate").items():
            row = by_contract.get(symbol) or {}
            price, kind = _take_price(row.get("mark_price"), row.get("last"), None)
            quotes[("gate", coin)] = _quote(
                venue="gate",
                coin=coin,
                symbol=symbol,
                price=price,
                price_kind=kind,
                quote_ccy=spec.quote,
                exchange_ts_ms=None,
                fetched_at_ms=fetched,
                limit_ms=limit,
                source="https://api.gateio.ws/api/v4/futures/usdt/tickers mark_price",
                error=None if price is not None else f"{symbol} missing from Gate tickers",
            )
            try:
                hist, _ = request_json(
                    "GET",
                    f"https://api.gateio.ws/api/v4/futures/usdt/funding_rate?contract={symbol}&limit=8",
                    timeout=20,
                )
                events = []
                for item in hist or []:
                    ts_f = _num(item.get("t"))
                    rate = _num(item.get("r"))
                    if ts_f is None or rate is None:
                        continue
                    events.append((int(ts_f * 1000), rate))
                fundings[("gate", coin)] = _funding(
                    "gate",
                    coin,
                    events,
                    spec.published_interval_hours,
                    "Gate funding_rate history print. The ticker funding_rate was not scored.",
                )
            except Exception as exc:  # noqa: BLE001
                fundings[("gate", coin)] = _funding(
                    "gate",
                    coin,
                    None,
                    spec.published_interval_hours,
                    f"Gate funding history failed ({exc}). Not set to zero.",
                    error=str(exc),
                )

    def fetch_kraken() -> None:
        spec = get_venue("kraken")
        doc, _ = request_json("GET", "https://futures.kraken.com/derivatives/api/v3/tickers", timeout=40)
        server_ms = _iso_ms((doc or {}).get("serverTime") or "")
        by_symbol = {row.get("symbol"): row for row in (doc.get("tickers") or [])}
        fetched = _now_ms()
        for coin, symbol in _index_symbols(coins, "kraken").items():
            row = by_symbol.get(symbol) or {}
            if row.get("suspended") is True:
                quotes[("kraken", coin)] = _quote(
                    venue="kraken",
                    coin=coin,
                    symbol=symbol,
                    price=None,
                    price_kind=None,
                    quote_ccy=spec.quote,
                    exchange_ts_ms=server_ms,
                    fetched_at_ms=fetched,
                    limit_ms=limit,
                    source="https://futures.kraken.com/derivatives/api/v3/tickers",
                    error=f"{symbol} suspended",
                )
            else:
                price, kind = _take_price(row.get("markPrice"), row.get("last"), None)
                quotes[("kraken", coin)] = _quote(
                    venue="kraken",
                    coin=coin,
                    symbol=symbol,
                    price=price,
                    price_kind=kind,
                    quote_ccy=spec.quote,
                    exchange_ts_ms=server_ms,
                    fetched_at_ms=fetched,
                    limit_ms=limit,
                    source="https://futures.kraken.com/derivatives/api/v3/tickers markPrice",
                    error=None if price is not None else f"{symbol} missing from Kraken tickers",
                )
            try:
                hist, _ = request_json(
                    "GET",
                    "https://futures.kraken.com/derivatives/api/v3/historical-funding-rates?symbol=" + symbol,
                    timeout=60,
                )
                events = []
                for item in hist.get("rates") or []:
                    ts_f = _iso_ms(item.get("timestamp") or "")
                    rate = _num(item.get("relativeFundingRate"))
                    if ts_f is None or rate is None:
                        continue
                    if ts_f < now - 48 * _HOUR_MS:
                        continue
                    events.append((ts_f, rate))
                fundings[("kraken", coin)] = _funding(
                    "kraken",
                    coin,
                    events,
                    spec.published_interval_hours,
                    "Kraken historical relativeFundingRate. The absolute fundingRate and the ticker's current rate were not scored.",
                )
            except Exception as exc:  # noqa: BLE001
                fundings[("kraken", coin)] = _funding(
                    "kraken",
                    coin,
                    None,
                    spec.published_interval_hours,
                    f"Kraken funding history failed ({exc}). Not set to zero.",
                    error=str(exc),
                )

    def fetch_dydx() -> None:
        spec = get_venue("dydx")
        doc, _ = request_json("GET", "https://indexer.dydx.trade/v4/perpetualMarkets", timeout=30)
        markets = (doc or {}).get("markets") or {}
        fetched = _now_ms()
        for coin, symbol in _index_symbols(coins, "dydx").items():
            row = markets.get(symbol) or {}
            if row and row.get("status") not in (None, "ACTIVE"):
                quotes[("dydx", coin)] = _quote(
                    venue="dydx",
                    coin=coin,
                    symbol=symbol,
                    price=None,
                    price_kind=None,
                    quote_ccy=spec.quote,
                    exchange_ts_ms=None,
                    fetched_at_ms=fetched,
                    limit_ms=limit,
                    source="https://indexer.dydx.trade/v4/perpetualMarkets",
                    error=f"{symbol} status {row.get('status')}",
                )
            else:
                price, kind = _take_price(None, None, row.get("oraclePrice"))
                quotes[("dydx", coin)] = _quote(
                    venue="dydx",
                    coin=coin,
                    symbol=symbol,
                    price=price,
                    price_kind=kind,
                    quote_ccy=spec.quote,
                    exchange_ts_ms=None,
                    fetched_at_ms=fetched,
                    limit_ms=limit,
                    source="https://indexer.dydx.trade/v4/perpetualMarkets oraclePrice",
                    error=None if price is not None else f"{symbol} missing from dYdX markets",
                )
            try:
                hist, _ = request_json(
                    "GET",
                    f"https://indexer.dydx.trade/v4/historicalFunding/{symbol}?limit=8",
                    timeout=20,
                )
                events = []
                for item in hist.get("historicalFunding") or []:
                    ts_f = _iso_ms(item.get("effectiveAt") or "")
                    rate = _num(item.get("rate"))
                    if ts_f is None or rate is None:
                        continue
                    events.append((ts_f, rate))
                fundings[("dydx", coin)] = _funding(
                    "dydx",
                    coin,
                    events,
                    spec.published_interval_hours,
                    "dYdX historicalFunding print. nextFundingRate was not scored. The price is the oracle, not a mark, last, or close.",
                )
            except Exception as exc:  # noqa: BLE001
                fundings[("dydx", coin)] = _funding(
                    "dydx",
                    coin,
                    None,
                    spec.published_interval_hours,
                    f"dYdX funding history failed ({exc}). Not set to zero.",
                    error=str(exc),
                )

    def fetch_bybit() -> None:
        probe = probes["bybit_v5_ticker"]
        if probe.get("status") != 200:
            fail_venue("bybit", BYBIT_BLOCK_NOTE, BYBIT_BLOCK_NOTE)
            return
        spec = get_venue("bybit")
        fetched = _now_ms()
        for coin, symbol in _index_symbols(coins, "bybit").items():
            try:
                doc, _ = request_json(
                    "GET",
                    f"https://api.bybit.com/v5/market/tickers?category=linear&symbol={symbol}",
                    timeout=15,
                )
                row = ((doc.get("result") or {}).get("list") or [{}])[0]
                price, kind = _take_price(row.get("markPrice"), row.get("lastPrice"), None)
                quotes[("bybit", coin)] = _quote(
                    venue="bybit",
                    coin=coin,
                    symbol=symbol,
                    price=price,
                    price_kind=kind,
                    quote_ccy=spec.quote,
                    exchange_ts_ms=None,
                    fetched_at_ms=fetched,
                    limit_ms=limit,
                    source="https://api.bybit.com/v5/market/tickers",
                    error=None if price is not None else f"{symbol} missing from Bybit ticker",
                )
            except Exception as exc:  # noqa: BLE001
                quotes[("bybit", coin)] = _quote(
                    venue="bybit",
                    coin=coin,
                    symbol=symbol,
                    price=None,
                    price_kind=None,
                    quote_ccy=spec.quote,
                    exchange_ts_ms=None,
                    fetched_at_ms=fetched,
                    limit_ms=limit,
                    source="https://api.bybit.com/v5/market/tickers",
                    error=str(exc),
                )
            fundings[("bybit", coin)] = _funding(
                "bybit",
                coin,
                None,
                None,
                "Bybit ticker fundingRate was not used. No already-printed funding archive was read. Funding is not zero.",
                error="bybit_funding_not_scored",
            )

    for venue, fn in (
        ("okx", fetch_okx),
        ("hl", fetch_hl),
        ("bitget", fetch_bitget),
        ("gate", fetch_gate),
        ("kraken", fetch_kraken),
        ("dydx", fetch_dydx),
        ("bybit", fetch_bybit),
    ):
        run_venue(venue, fn)

    fx = {"USD": {"price": 1.0, "price_kind": "identity", "source": "quote is already USD", "error": None}}
    try:
        doc, _ = request_json("GET", "https://api.kraken.com/0/public/Ticker?pair=USDTZUSD,USDCUSD", timeout=20)
        result = (doc or {}).get("result") or {}
        mapping = {"USDTZUSD": "USDT", "USDCUSD": "USDC"}
        for key, value in result.items():
            ccy = mapping.get(key)
            if ccy is None:
                continue
            last = _num((value.get("c") or [None])[0])
            fx[ccy] = {
                "price": last,
                "price_kind": "last",
                "source": "https://api.kraken.com/0/public/Ticker last trade",
                "error": None if last else f"{key} had no last",
                "freshness": "fetched_this_scan_no_exchange_clock",
            }
    except Exception as exc:  # noqa: BLE001
        fx["USDT"] = {"price": None, "price_kind": "last", "error": str(exc)}
        fx["USDC"] = {"price": None, "price_kind": "last", "error": str(exc)}
    return {"quotes": quotes, "fundings": fundings, "fx": fx, "probes": probes, "now_ms": now}


def render_markdown(doc: dict) -> str:
    clock = doc["clock"]
    counts = doc["counts"]
    lines = [
        "# Analysis-only realtime scan",
        "",
        f"Scanned at {clock['utc']} / Beijing {clock['beijing']} / Pacific {clock['pacific']}.",
        "",
        "This is one public snapshot of already-connected same-underlying buckets. It is not a paper-trading restart and not a live bot. No order was submitted, no private or trading endpoint was called, and no API key was read. Plugin intents, when a spread or funding print cleared its hurdle, were discarded.",
        "",
        f"A {doc['funding_rate_convention']}. That convention was not changed. A missing funding print is unknown, not zero. Only the next already-printed settlement inside 24 hours is scored. A live predicted rate and a hindsight 24-hour sum are not fills.",
        "",
        "Locked Hyperliquid+OKX uses the config entry threshold (32 bps on BTC, ETH, and SOL, 40 bps on anything else) and the settlement-aligned 27 bps funding hurdle. `hl_okx_basis` was not invoked, because this scan does not read a book. Other pairs use `2*(taker_a+taker_b)+4*1+2` bps from the recorded taker fees. Those pairs do not copy 32/40.",
        "",
        "Each price is the venue's public mark, last, or oracle. Bid and ask were not read. The in-memory plugin view repeats that single print with empty depth and `executable` false so the existing hurdle check can run. That stand-in is not an order book. dYdX's print is the indexer oracle, which is not a mark, last, or close.",
        "",
        "Distance to a hurdle is the hurdle minus the absolute spread, or minus the next known funding edge. Positive means the print is still short of the hurdle. Zero or negative means it meets the hurdle. Unknown funding has no distance.",
        "",
        "A cross-venue result of 27 bps on hl/bitget is `2*(4.5+6)+4*1+2`. That is that pair's own taker hurdle. It is not the locked okx/hl funding gate. The locked 27 bps figure appears only on okx/hl funding.",
        "",
        f"Shared risk is unchanged and was not applied to an order: {doc['shared_risk']['capital_usd']} USD, leverage {doc['shared_risk']['leverage']}x, hard cap {doc['shared_risk']['leverage_cap']}x, circuits {doc['shared_risk']['soft_drawdown_pct']}% / {doc['shared_risk']['hard_drawdown_pct']}% / {doc['shared_risk']['daily_loss_pct']}%, single-trade mark-to-market {doc['shared_risk']['single_trade_loss_pct_of_capital']}%, isolated accounts. Default strategy remains `{doc.get('default_strategy_unchanged')}`.",
        "",
        f"Buckets {counts['buckets']}. Scanned {counts['scanned']}. Skipped {counts['skipped']}. Basis clears {counts['basis_clears']}. Funding clears {counts['funding_clears']}. Scanned rows with unknown next funding {counts['funding_unknown']}.",
        "",
        "## Venues not added",
        "",
    ]
    for row in doc.get("skipped_registry") or []:
        lines.append(f"- **{row['venue']}**: {row['reason']}")
    binance = (doc.get("probes") or {}).get("binance") or {}
    if binance:
        lines.append(f"- **binance this scan**: {binance.get('reason')}")
    bybit = (doc.get("probes") or {}).get("bybit_v5_ticker") or {}
    lines.append(
        f"- **bybit this scan**: v5 ticker status {bybit.get('status')}. {BYBIT_BLOCK_NOTE}"
    )
    lines += [
        "",
        "## FX",
        "",
        "Mixed USDT, USDC, and USD legs use Kraken's public last trade. A missing FX print skips the bucket. It is not replaced with 1.0. Same-quote pairs are not converted, because the factor would cancel.",
        "",
    ]
    for name, row in (doc.get("fx") or {}).items():
        lines.append(f"- {name}: {row.get('price_kind')} {row.get('price')} ({row.get('error') or row.get('source')})")
    no_clock = set()
    for row in doc["rows"]:
        if row.get("status") != "scanned":
            continue
        for side in ("left", "right"):
            if row.get(f"{side}_freshness") == "fetched_this_scan_no_exchange_clock":
                no_clock.add(row[side])
    if no_clock:
        names = ", ".join(sorted(no_clock))
        lines += [
            "",
            f"Fresh in the table means the quote was accepted for this snapshot. An exchange timestamp, when the payload had one, had to fall inside the configured {doc.get('quote_freshness_ms')} ms window. These venues returned no exchange timestamp on the public payload used here: {names}. Their legs are fresh because the response arrived in this scan.",
        ]
    lines += [
        "",
        "## Scanned buckets",
        "",
        "| coin | pair | fresh | prices | spread bps | basis hurdle | distance | basis clears | next funding bps | funding hurdle | funding distance | funding clears |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]

    def cell(value, nd=4):
        if value is None:
            return "unknown"
        if isinstance(value, float):
            return f"{value:.{nd}f}"
        if isinstance(value, bool):
            return "yes" if value else "no"
        return str(value)

    for row in doc["rows"]:
        if row["status"] != "scanned":
            continue
        prices = f"{row.get('left_price_kind')}/{row.get('right_price_kind')}"
        lines.append(
            "| {coin} | {pair} | {fresh} | {prices} | {spread} | {bh} | {bd} | {bc} | {fund} | {fh} | {fd} | {fc} |".format(
                coin=row["coin"],
                pair=row["pair"],
                fresh="yes" if row.get("fresh") else "no",
                prices=prices,
                spread=cell(row.get("spread_bps")),
                bh=cell(row.get("basis_hurdle_bps"), 2),
                bd=cell(row.get("distance_to_basis_hurdle_bps")),
                bc=cell(row.get("basis_clears")),
                fund=cell(row.get("next_known_funding_bps")),
                fh=cell(row.get("funding_hurdle_bps"), 2),
                fd=cell(row.get("distance_to_funding_hurdle_bps")),
                fc=cell(row.get("funding_clears")),
            )
        )
    lines += ["", "## Skipped buckets", ""]
    skipped = [row for row in doc["rows"] if row["status"] != "scanned"]
    if not skipped:
        lines.append("None.")
    else:
        lines.append("| coin | pair | reason | detail |")
        lines.append("| --- | --- | --- | --- |")
        for row in skipped:
            detail = row.get("detail") or row.get("funding_note") or ""
            lines.append(f"| {row['coin']} | {row['pair']} | {row.get('skip_reason')} | {detail} |")
    lines += ["", "## Not run", ""]
    for note in doc.get("not_run") or []:
        lines.append(f"- {note}")
    lines += [
        "",
        "Hourly historical backtests of SOL were not added here. Locked caches and locked HL+OKX reports were not rewritten.",
        "",
    ]
    return "\n".join(lines) + "\n"


def write_scan_report(cfg: dict, doc: dict) -> dict:
    stamp = datetime.fromtimestamp(doc["clock"]["unix_ms"] / 1000.0, tz=timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_dir = Path(cfg["_repo_root"]) / "paper" / "reports" / "scan"
    out_dir.mkdir(parents=True, exist_ok=True)
    md_path = out_dir / f"scan_{stamp}.md"
    json_path = out_dir / f"scan_{stamp}.json"
    assert_safe_report_path(md_path)
    assert_safe_report_path(json_path)
    md_path.write_text(render_markdown(doc), encoding="utf-8")
    json_path.write_text(json.dumps(doc, indent=2, default=str) + "\n", encoding="utf-8")
    return {"markdown": str(md_path), "json": str(json_path)}


def run_scan(cfg: dict, *, write: bool = True, fetcher=None, now_ms: int | None = None) -> dict:
    """Fetch public data, score buckets, and optionally write the sample report.

    There is no order flag. ``fetcher`` exists so tests can inject quotes.
    """
    if fetcher is None:
        payload = fetch_public_snapshot(cfg, now_ms=now_ms)
    else:
        payload = fetcher(cfg)
    doc = scan_from_quotes(
        cfg,
        payload.get("quotes") or {},
        payload.get("fundings") or {},
        payload.get("fx") or {},
        now_ms=payload.get("now_ms", now_ms),
        coins=payload.get("coins"),
        symbols=payload.get("symbols"),
        probes=payload.get("probes"),
    )
    doc["orders_submitted"] = False
    if write:
        doc["wrote"] = write_scan_report(cfg, doc)
    return doc
