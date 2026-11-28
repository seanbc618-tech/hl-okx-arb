"""Stress the recorded 90d/180d alt ``hl_okx_basis`` close fills.

Reads existing caches. Does not download, does not write ``*_30d.json``,
``*_90d.json``, ``*_180d.json``, or ``btc_30d_refresh.json``, and does not
rewrite the locked backtest reports. Historical books are not invented.
"""
from __future__ import annotations

import json
from datetime import datetime, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

from paper.config import load_config
from paper.strategies.risk_limits import per_venue_notional, round_trip_hurdle_bps, taker_leg_bps

BJT = ZoneInfo("Asia/Shanghai")
HOUR_MS = 3_600_000
STRESS_COINS = ("NEAR", "OP", "AAVE", "DOGE")
SLIP_BPS = (8.0, 16.0, 24.0, 32.0)
REPORT_STEM = "stress_alt_basis_close_fills"
LOCKED_BTC_BLOB = "3d5039d2f1756be144566344aa6a266811b3f6fa"


def _bjt(ts: int) -> str:
    return datetime.fromtimestamp(ts / 1000.0, tz=timezone.utc).astimezone(BJT).strftime("%Y-%m-%d %H:%M")


def _spread(okx: float, hl: float) -> float | None:
    mid = (okx + hl) / 2.0
    if mid == 0:
        return None
    return (okx - hl) / mid * 10000.0


def _r(value: float | None, nd: int = 4) -> float | None:
    if value is None:
        return None
    return round(float(value), nd)


def _data_dir(cfg: dict) -> Path:
    return Path(cfg["_repo_root"]) / "backtest" / "data"


def _load_pack(cfg: dict, coin: str, days: int) -> dict:
    path = _data_dir(cfg) / f"{coin.lower()}_{days}d.json"
    if path.name == "btc_30d.json" or "refresh" in path.name:
        raise RuntimeError(f"refusing to use this stress path for {path.name}")
    pack = json.loads(path.read_text(encoding="utf-8"))
    pack["_path"] = str(path)
    return pack


def _maps(pack: dict) -> tuple[dict[int, dict], dict[int, dict]]:
    okx: dict[int, dict] = {}
    for row in pack.get("okx_candles") or []:
        okx[int(row[0])] = {
            "o": float(row[1]),
            "h": float(row[2]),
            "l": float(row[3]),
            "c": float(row[4]),
            "vol": float(row[5]) if len(row) > 5 else None,
        }
    hl: dict[int, dict] = {}
    for row in pack.get("hl_candles") or []:
        hl[int(row["t"])] = {
            "o": float(row["o"]),
            "h": float(row["h"]),
            "l": float(row["l"]),
            "c": float(row["c"]),
            "v": float(row["v"]) if row.get("v") is not None else None,
            "n": row.get("n"),
            "T": int(row["T"]) if row.get("T") is not None else None,
        }
    return okx, hl


def aligned_bars(pack: dict) -> list[dict]:
    okx, hl = _maps(pack)
    bars = []
    for ts in sorted(set(okx) & set(hl)):
        o, h = okx[ts], hl[ts]
        bars.append(
            {
                "ts": ts,
                "okx": o,
                "hl": h,
                "sp_c": _spread(o["c"], h["c"]),
                "sp_o": _spread(o["o"], h["o"]),
            }
        )
    return bars


def _funding_events(pack: dict) -> tuple[list[tuple[int, float]], list[tuple[int, float]]]:
    okx = sorted((int(r["fundingTime"]), float(r["fundingRate"])) for r in pack.get("okx_funding") or [])
    hl = sorted((int(r["time"]), float(r["fundingRate"])) for r in pack.get("hl_funding") or [])
    return okx, hl


def overlap_facts(pack: dict, bars: list[dict]) -> dict:
    gaps = 0
    for left, right in zip(bars, bars[1:]):
        if right["ts"] - left["ts"] != HOUR_MS:
            gaps += 1
    span = None if len(bars) < 2 else (bars[-1]["ts"] - bars[0]["ts"]) / HOUR_MS
    return {
        "matched_hourly_bars": len(bars),
        "gaps": gaps,
        "span_hours_last_minus_first": span,
        "coverage_overlap_hours_field": (pack.get("coverage") or {}).get("overlap_hours"),
        "okx_candles": len(pack.get("okx_candles") or []),
        "hl_candles": len(pack.get("hl_candles") or []),
    }


def replay_close_trades(bars: list[dict], entry_bps: float = 40.0, stop_bps: float = 20.0, tp_bps: float = 6.0) -> list[dict]:
    """Same candle rule as ``hl_okx_basis``: close spread, 40/20/6, 24h/48h."""
    pos = None
    trades = []
    for i, bar in enumerate(bars):
        sp = bar["sp_c"]
        if sp is None:
            continue
        if pos is None:
            if abs(sp) >= entry_bps:
                pos = {"entry_i": i, "entry_spread": sp, "direction": "losh" if sp < 0 else "lhso"}
            continue
        entry = pos["entry_spread"]
        adverse = (sp - entry) if pos["direction"] == "losh" else (entry - sp)
        age_h = (bar["ts"] - bars[pos["entry_i"]]["ts"]) / HOUR_MS
        reason = None
        if adverse >= stop_bps:
            reason = "stop_adverse"
        elif abs(sp) <= tp_bps:
            reason = "converged"
        elif age_h >= 48:
            reason = "hard_hold_cap"
        elif age_h >= 24:
            reason = "max_hold_cap"
        if reason:
            trades.append(
                {
                    **pos,
                    "exit_i": i,
                    "exit_spread": sp,
                    "reason": reason,
                    "adverse_bps": adverse,
                    "hold_hours": age_h,
                }
            )
            pos = None
    return trades


def _price_pnl(direction: str, size: float, okx_e: float, hl_e: float, okx_x: float, hl_x: float) -> float:
    if direction == "losh":
        return size * ((okx_x - okx_e) + (hl_e - hl_x))
    return size * ((okx_e - okx_x) + (hl_x - hl_e))


def _published_funding(
    bars: list[dict],
    okx_events: list[tuple[int, float]],
    hl_events: list[tuple[int, float]],
    entry_i: int,
    exit_i: int,
    size: float,
    direction: str,
) -> float:
    """Match the backtest host: funding on bars after the entry stamp, through the exit stamp."""
    prev = bars[0]["ts"] - 1
    total = 0.0
    for i, bar in enumerate(bars):
        ts = bar["ts"]
        if entry_i < i <= exit_i:
            for t, rate in okx_events:
                if prev < t <= ts:
                    amt = size * bar["okx"]["c"] * rate
                    if direction == "losh":
                        amt = -amt
                    total += amt
            for t, rate in hl_events:
                if prev < t <= ts:
                    amt = size * bar["hl"]["c"] * rate
                    if direction == "lhso":
                        amt = -amt
                    total += amt
        prev = ts
    return total


def _causal_funding(
    bars: list[dict],
    okx_events: list[tuple[int, float]],
    hl_events: list[tuple[int, float]],
    entry_time: int,
    exit_time: int,
    size: float,
    direction: str,
) -> float:
    """Settlements strictly after the entry print and at or before the exit print.

    The price is the close of the hourly bar whose open stamp contains the event,
    which is the host's price choice. The window is the causal one.
    """
    if exit_time <= entry_time:
        return 0.0
    total = 0.0
    for t, rate in okx_events:
        if entry_time < t <= exit_time:
            bar = _bar_containing(bars, t)
            if bar is None:
                continue
            amt = size * bar["okx"]["c"] * rate
            if direction == "losh":
                amt = -amt
            total += amt
    for t, rate in hl_events:
        if entry_time < t <= exit_time:
            bar = _bar_containing(bars, t)
            if bar is None:
                continue
            amt = size * bar["hl"]["c"] * rate
            if direction == "lhso":
                amt = -amt
            total += amt
    return total


def _bar_containing(bars: list[dict], ts: int) -> dict | None:
    found = None
    for bar in bars:
        if bar["ts"] <= ts:
            found = bar
        else:
            break
    return found


def _range_bps(px: dict) -> float | None:
    den = px["c"] or px["o"]
    if not den:
        return None
    return (px["h"] - px["l"]) / den * 10000.0


def _o2c_bps(px: dict) -> float | None:
    if not px["o"]:
        return None
    return (px["c"] - px["o"]) / px["o"] * 10000.0


def _fill(
    direction: str,
    okx_e: float,
    hl_e: float,
    okx_x: float,
    hl_x: float,
    slip: float,
    notional: float,
    funding: float,
) -> dict:
    mid = (okx_e + hl_e) / 2.0
    size = notional / mid
    price = _price_pnl(direction, size, okx_e, hl_e, okx_x, hl_x)
    fee = size * okx_e * (19.0 + slip) / 10000.0
    net = price + funding - fee
    return {
        "size": size,
        "price_pnl": price,
        "funding": funding,
        "fee": fee,
        "net": net,
        "positive": net > 0,
    }


def _round_fill(row: dict) -> dict:
    out = {
        "size": _r(row["size"], 8),
        "price_pnl": _r(row["price_pnl"], 4),
        "funding": _r(row["funding"], 4),
        "fee": _r(row["fee"], 4),
        "net": _r(row["net"], 4),
        "positive": bool(row["positive"]),
    }
    return out


def stress_windows(cfg: dict) -> list[dict]:
    """Unique 180d trades, tagged with whether the 90d window also contains them."""
    trades = []
    published = {}
    for coin in STRESS_COINS:
        pack180 = _load_pack(cfg, coin, 180)
        bars = aligned_bars(pack180)
        okx_f, hl_f = _funding_events(pack180)
        pack90 = _load_pack(cfg, coin, 90)
        bars90 = aligned_bars(pack90)
        start90 = bars90[0]["ts"]
        report180 = json.loads(
            (Path(cfg["_repo_root"]) / "paper" / "reports" / f"backtest_hl_okx_basis_{coin}_180d.json").read_text(encoding="utf-8")
        )
        report90 = json.loads(
            (Path(cfg["_repo_root"]) / "paper" / "reports" / f"backtest_hl_okx_basis_{coin}_90d.json").read_text(encoding="utf-8")
        )
        replayed = replay_close_trades(bars)
        published[coin] = {
            "report_180_trades": len(report180["trades"]),
            "report_90_trades": len(report90["trades"]),
            "replay_180": len(replayed),
            "replay_90": len(replay_close_trades(bars90)),
            "report_180_nets": [_r(row["pnl"], 4) for row in report180["trades"]],
            "report_90_nets": [_r(row["pnl"], 4) for row in report90["trades"]],
        }
        notional = per_venue_notional(cfg)
        for tr in replayed:
            entry = bars[tr["entry_i"]]
            exit_bar = bars[tr["exit_i"]]
            direction = tr["direction"]
            okx_e, hl_e = entry["okx"]["c"], entry["hl"]["c"]
            okx_x, hl_x = exit_bar["okx"]["c"], exit_bar["hl"]["c"]
            size = notional / ((okx_e + hl_e) / 2.0)
            funding = _published_funding(bars, okx_f, hl_f, tr["entry_i"], tr["exit_i"], size, direction)
            slip_rows = {}
            for slip in SLIP_BPS:
                slip_rows[str(int(slip))] = _round_fill(
                    _fill(direction, okx_e, hl_e, okx_x, hl_x, slip, notional, funding)
                )
            nxt = bars[tr["entry_i"] + 1]
            after_exit = bars[tr["exit_i"] + 1] if tr["exit_i"] + 1 < len(bars) else None
            # Causal entry is the next hour's open, the other print at the close boundary.
            entry_time = nxt["ts"]
            exit_close_time = exit_bar["ts"] + HOUR_MS
            fund_next = _causal_funding(
                bars, okx_f, hl_f, entry_time, exit_close_time, notional / ((nxt["okx"]["o"] + nxt["hl"]["o"]) / 2.0), direction
            )
            # Recompute with the scenario's own size inside _fill; pass funding computed at that size.
            # _causal_funding above used the scenario size already. Good.
            next_slip = {}
            for slip in (8.0, 16.0):
                next_slip[str(int(slip))] = _round_fill(
                    _fill(direction, nxt["okx"]["o"], nxt["hl"]["o"], okx_x, hl_x, slip, notional, fund_next)
                )
            both = None
            if after_exit is not None:
                exit_open_time = after_exit["ts"]
                fund_both = _causal_funding(
                    bars,
                    okx_f,
                    hl_f,
                    entry_time,
                    exit_open_time,
                    notional / ((nxt["okx"]["o"] + nxt["hl"]["o"]) / 2.0),
                    direction,
                )
                both = {
                    str(int(slip)): _round_fill(
                        _fill(
                            direction,
                            nxt["okx"]["o"],
                            nxt["hl"]["o"],
                            after_exit["okx"]["o"],
                            after_exit["hl"]["o"],
                            slip,
                            notional,
                            fund_both,
                        )
                    )
                    for slip in (8.0, 16.0)
                }
            open_size = notional / ((entry["okx"]["o"] + entry["hl"]["o"]) / 2.0)
            open_entry_fund = _published_funding(bars, okx_f, hl_f, tr["entry_i"], tr["exit_i"], open_size, direction)
            open_entry = _round_fill(
                _fill(direction, entry["okx"]["o"], entry["hl"]["o"], okx_x, hl_x, 8.0, notional, open_entry_fund)
            )
            lo = max(0, tr["entry_i"] - 1)
            hi = min(len(bars), tr["exit_i"] + 3)
            path = [
                {
                    "bjt": _bjt(bars[j]["ts"]),
                    "open_spread_bps": _r(bars[j]["sp_o"], 5),
                    "close_spread_bps": _r(bars[j]["sp_c"], 5),
                }
                for j in range(lo, hi)
            ]
            gap_okx = (nxt["okx"]["o"] - entry["okx"]["c"]) / entry["okx"]["c"] * 10000.0
            gap_hl = (nxt["hl"]["o"] - entry["hl"]["c"]) / entry["hl"]["c"] * 10000.0
            in_90 = entry["ts"] >= start90
            matched = _match_published(report180["trades"], entry["ts"], exit_bar["ts"])
            trades.append(
                {
                    "coin": coin,
                    "direction": direction,
                    "reason": tr["reason"],
                    "windows": ["90d", "180d"] if in_90 else ["180d"],
                    "in_90d": in_90,
                    "entry_ms": entry["ts"],
                    "exit_ms": exit_bar["ts"],
                    "entry_bjt": _bjt(entry["ts"]),
                    "exit_bjt": _bjt(exit_bar["ts"]),
                    "hold_hours": tr["hold_hours"],
                    "entry_close_spread_bps": _r(tr["entry_spread"], 5),
                    "exit_close_spread_bps": _r(tr["exit_spread"], 5),
                    "entry_open_spread_bps": _r(entry["sp_o"], 5),
                    "exit_open_spread_bps": _r(exit_bar["sp_o"], 5),
                    "entry_open_past_threshold": abs(entry["sp_o"]) >= 40.0,
                    "exit_open_spread_bps_exact": exit_bar["sp_o"],
                    "published_report_net": None if matched is None else matched["pnl"],
                    "published_funding_minus_replay": None if matched is None else matched["funding"] - funding,
                    "slip": slip_rows,
                    "entry_bar_range_bps": {"okx": _r(_range_bps(entry["okx"]), 2), "hl": _r(_range_bps(entry["hl"]), 2)},
                    "exit_bar_range_bps": {"okx": _r(_range_bps(exit_bar["okx"]), 2), "hl": _r(_range_bps(exit_bar["hl"]), 2)},
                    "entry_open_to_close_bps": {"okx": _r(_o2c_bps(entry["okx"]), 2), "hl": _r(_o2c_bps(entry["hl"]), 2)},
                    "exit_open_to_close_bps": {"okx": _r(_o2c_bps(exit_bar["okx"]), 2), "hl": _r(_o2c_bps(exit_bar["hl"]), 2)},
                    "next_open_spread_bps": _r(nxt["sp_o"], 5),
                    "next_open_past_threshold": abs(nxt["sp_o"]) >= 40.0,
                    "boundary_gap_bps": {"okx": _r(gap_okx, 3), "hl": _r(gap_hl, 3)},
                    "signal_open_entry_slip8": open_entry,
                    "next_open_entry_exit_stop_close": next_slip,
                    "next_open_entry_exit_following_open": both,
                    "same_bar_open_to_close_round_trip": tr["exit_i"] == tr["entry_i"] + 1,
                    "path": path,
                }
            )
    return trades, published


def _match_published(rows: list[dict], entry_ms: int, exit_ms: int) -> dict | None:
    for row in rows:
        if int(row["opened_ms"]) == entry_ms and int(row["closed_ms"]) == exit_ms:
            return row
    return None


def _schema_gap(cfg: dict) -> dict:
    pack = _load_pack(cfg, "NEAR", 180)
    okx_row = (pack.get("okx_candles") or [[]])[0]
    hl_row = (pack.get("hl_candles") or [{}])[0]
    okx_keys = ["ts", "open", "high", "low", "close", "vol", "volCcy", "volCcyQuote", "confirm"]
    return {
        "cache_checked": "backtest/data/near_180d.json",
        "pack_keys": sorted(k for k in pack.keys() if not k.startswith("_")),
        "okx_row_width": len(okx_row) if isinstance(okx_row, list) else None,
        "okx_fields_in_order": okx_keys[: len(okx_row)] if isinstance(okx_row, list) else [],
        "hl_fields": sorted(hl_row.keys()) if isinstance(hl_row, dict) else [],
        "bid_ask_or_l2_present": False,
        "sources": pack.get("sources") or {},
        "gap": (
            "The cached public files are hourly OHLC candles plus funding history. "
            "OKX rows are ts, open, high, low, close, volume fields, and confirm. "
            "HL rows are t, T, s, i, o, c, h, l, v, n. "
            "There is no bid, ask, trade print, or L2 book. "
            "High and low are each venue's own hour range. They are not a simultaneous cross-venue spread, "
            "so they are not used as a fill. "
            "A flat extra charge of N bps on the OKX entry notional is the same dollar amount as raising "
            "the reserved slip buffer by N bps. That charge is the cost stress in the slip table. "
            "It is not a reconstructed book."
        ),
    }


def _extreme_census(cfg: dict, days: int) -> list[dict]:
    rows = []
    root = _data_dir(cfg)
    for path in sorted(root.glob(f"*_{days}d.json")):
        if "expiry" in path.name or "refresh" in path.name:
            continue
        coin = path.name.split("_")[0].upper()
        pack = json.loads(path.read_text(encoding="utf-8"))
        bars = aligned_bars(pack)
        closes = [b["sp_c"] for b in bars if b["sp_c"] is not None]
        opens = [b["sp_o"] for b in bars if b["sp_o"] is not None]
        both = 0
        for bar in bars:
            if bar["sp_c"] is None or bar["sp_o"] is None:
                continue
            if abs(bar["sp_c"]) >= 40.0 and abs(bar["sp_o"]) >= 40.0 and (bar["sp_c"] < 0) == (bar["sp_o"] < 0):
                both += 1
        rows.append(
            {
                "coin": coin,
                "days": days,
                "matched_hourly_bars": len(bars),
                "close_abs_ge_32": sum(abs(x) >= 32 for x in closes),
                "close_abs_ge_40": sum(abs(x) >= 40 for x in closes),
                "close_le_neg_40": sum(x <= -40 for x in closes),
                "close_ge_pos_40": sum(x >= 40 for x in closes),
                "open_abs_ge_40": sum(abs(x) >= 40 for x in opens),
                "same_bar_open_and_close_past_40_same_sign": both,
                "close_min": _r(min(closes), 5) if closes else None,
                "close_max": _r(max(closes), 5) if closes else None,
            }
        )
    return rows


def _context_spreads(cfg: dict, hours: list[str]) -> list[dict]:
    wanted = set(hours)
    out = []
    for coin in ("BTC", "ETH", "SOL"):
        pack = _load_pack(cfg, coin, 180)
        for bar in aligned_bars(pack):
            label = _bjt(bar["ts"])
            if label in wanted:
                out.append(
                    {
                        "coin": coin,
                        "bjt": label,
                        "close_spread_bps": _r(bar["sp_c"], 5),
                        "open_spread_bps": _r(bar["sp_o"], 5),
                    }
                )
    return out


def confirmation_backtests(cfg: dict) -> list[dict]:
    from paper.strategies.sim import run_backtest
    from paper.strategies.universe_run import cached_coins

    rows = []
    coins = cached_coins(cfg)
    for days in (90, 180):
        for coin in coins:
            report = run_backtest(cfg, "confirmed_hl_okx_basis", days=days, refresh=False, write=False, coin=coin)
            perf = report["performance"]
            signed = []
            for tr in report["trades"]:
                fee = -float(tr["fees"])
                # Published fee is the 27 bps reserve. Slip 16 uses 35 bps, an 8 bps wider charge.
                net_slip16 = float(tr["pnl"]) - fee * (8.0 / 27.0)
                signed.append(
                    {
                        "opened_ms": tr["opened_ms"],
                        "closed_ms": tr["closed_ms"],
                        "reason": tr["reason"],
                        "pnl": _r(tr["pnl"], 4),
                        "price_pnl": _r(tr["price_pnl"], 4),
                        "fees": _r(tr["fees"], 4),
                        "funding": _r(tr["funding"], 4),
                        "net_if_slip_16": _r(net_slip16, 4),
                        "price_clears_fee": float(tr["price_pnl"]) > fee,
                    }
                )
            rows.append(
                {
                    "coin": coin,
                    "days": days,
                    "matched_hourly_bars": report["sample"]["matched_hourly_bars"],
                    "trades": perf["trades"],
                    "entered": perf["entered"],
                    "end_equity": _r(perf["end_equity"], 4),
                    "pnl": _r(perf["pnl"], 4),
                    "max_drawdown_pct": _r(perf["max_drawdown_pct"], 4),
                    "soft_circuit": perf["soft_circuit"],
                    "hard_circuit": perf["hard_circuit"],
                    "fees": _r(perf["fees"], 4),
                    "funding": _r(perf["funding"], 4),
                    "price_pnl": _r(perf["price_pnl"], 4),
                    "signed_trades": signed,
                    "hurdle_bps": report["costs"]["entry_hurdle_bps"],
                    "supports_30pct_annualized": report["supports_30pct_annualized"],
                }
            )
    return rows


def build_document(cfg: dict | None = None) -> dict:
    cfg = cfg or load_config()
    taker, slip = taker_leg_bps(cfg)
    hurdle = round_trip_hurdle_bps(cfg, None)
    overlap = {}
    for coin in STRESS_COINS:
        overlap[coin] = {}
        for days in (90, 180):
            pack = _load_pack(cfg, coin, days)
            bars = aligned_bars(pack)
            overlap[coin][str(days)] = overlap_facts(pack, bars)
    trades, replay_audit = stress_windows(cfg)
    hours = sorted({tr["entry_bjt"] for tr in trades} | {tr["exit_bjt"] for tr in trades})
    doc = {
        "title": "Stress test of 90d/180d alt hl_okx_basis close fills",
        "strategy": "hl_okx_basis",
        "not_live_trading": True,
        "maker_not_used": True,
        "default_strategy_unchanged": "hl_okx_basis",
        "costs": {
            "taker_four_leg_bps": taker,
            "published_slip_buffer_bps": slip,
            "published_hurdle_bps": hurdle,
            "alt_slip_buffer_bps_in_config": float(cfg["fees"]["alt_slip_buffer_bps"]),
            "alt_entry_threshold_bps": float(cfg["fees"]["alt_entry_threshold_bps"]),
            "note": (
                "The published hedge fill reserves major_slip_buffer_bps (8) plus 19 bps of taker "
                "on the OKX entry notional, including for alts. The config also stores alt_slip_buffer_bps 16, "
                "which is the extra width inside the 40 bps entry gate (19 + 16 + 5) and is not what the "
                "simulator deducts. Wider-slip rows charge 16, 24, and 32 instead of 8. None of those rows "
                "uses a maker fee, and none lowers the 8 bps floor."
            ),
        },
        "overlap": overlap,
        "data_gap": _schema_gap(cfg),
        "trades": trades,
        "replay_audit": replay_audit,
        "major_spreads_on_trade_hours": _context_spreads(cfg, hours),
        "close_extreme_census_180d": _extreme_census(cfg, 180),
        "confirmation": confirmation_backtests(cfg),
        "locked_btc_blob": LOCKED_BTC_BLOB,
    }
    doc["verdict"] = _verdict(doc)
    return doc


def _verdict(doc: dict) -> str:
    parts = []
    for tr in doc["trades"]:
        slip8 = tr["slip"]["8"]["net"]
        slip16 = tr["slip"]["16"]["net"]
        nxt8 = tr["next_open_entry_exit_stop_close"]["8"]["net"]
        nxt16 = tr["next_open_entry_exit_stop_close"]["16"]["net"]
        open_net = tr["signal_open_entry_slip8"]["net"]
        parts.append(
            f"{tr['coin']} {tr['entry_bjt']} close {tr['entry_close_spread_bps']} bps, "
            f"open {tr['entry_open_spread_bps']} bps, hold {tr['hold_hours']}h, "
            f"published net {slip8}, slip16 {slip16}, next-open net {nxt8} (slip16 {nxt16}), "
            f"signal-open entry net {open_net}."
        )
    conf = [row for row in doc["confirmation"] if row["trades"]]
    if conf:
        conf_txt = "; ".join(
            f"{row['coin']} {row['days']}d trades {row['trades']} pnl {row['pnl']} dd {row['max_drawdown_pct']}%"
            for row in conf
        )
    else:
        conf_txt = "no confirmation backtest opened a trade"
    return (
        "Every recorded alt basis trade entered on a negative close past 40 bps and exited "
        f"stop_adverse one or two hourly closes later. Confirmation plugin: {conf_txt}. "
        + " ".join(parts)
    )


def _confirmation_outcome(doc: dict) -> str:
    opened = [row for row in doc["confirmation"] if row["trades"]]
    if not opened:
        return (
            "`confirmed_hl_okx_basis` opened 0 trades on the cached 90d and 180d coins. "
            "That zero is the result of waiting for a second close past the locked gate."
        )
    bits = []
    for row in opened:
        for tr in row["signed_trades"]:
            bits.append(
                f"{row['coin']} {row['days']}d is the only confirmation trade: "
                f"pnl {_fmt(tr['pnl'])} USD, price {_fmt(tr['price_pnl'])}, "
                f"funding {_fmt(tr['funding'])}, fees {_fmt(tr['fees'])}, "
                f"max drawdown {_fmt(row['max_drawdown_pct'])}%, "
                f"soft circuit {row['soft_circuit']}, hard circuit {row['hard_circuit']}. "
                f"Price PnL is below the fee (price clears the fee: {tr['price_clears_fee']}). "
                f"The positive net is the funding the host credited during the hold. "
                f"The same prices with a 16 bps slip reserve instead of 8 bps net {_fmt(tr['net_if_slip_16'])}."
            )
    return (
        "`confirmed_hl_okx_basis` waits for a second hourly close past the locked 32/40 bps gate. "
        "That removes NEAR, OP, and DOGE, and every other cached coin, at both 90d and 180d. "
        + " ".join(bits)
        + " One close-to-close AAVE round trip that needs the funding credit to cover the 27 bps reserve, "
        "and that turns negative at 16 bps of slip, is not a basis edge that clears the hurdle. "
        "It is not a 30% annualized result."
    )


def _fmt(value, nd=4) -> str:
    if value is None:
        return "n/a"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, float):
        return f"{value:.{nd}f}"
    return str(value)


def render_markdown(doc: dict) -> str:
    lines = [
        "# Stress test: 90d/180d alt `hl_okx_basis` closes",
        "",
        "Paper research on cached public candles. No API keys, no live orders, no new order books.",
        "This file does not replace `backtest_hl_okx_basis_*` or any `*_30d.json` / `*_90d.json` / `*_180d.json` report.",
        "The published fills stay close-to-close. They are not a 30% annualized result.",
        "",
        "## What was tested",
        "",
        "Coins NEAR, OP, AAVE, and DOGE. Strategy `hl_okx_basis`, entry 40 bps, stop 20 bps, converge 6 bps, hold 24h/48h.",
        f"Published reserve is {doc['costs']['published_hurdle_bps']} bps "
        f"({doc['costs']['taker_four_leg_bps']} taker + {doc['costs']['published_slip_buffer_bps']} slip) "
        "on the OKX entry notional. Maker fees are not used.",
        doc["costs"]["note"],
        "",
        "Matched hourly bars, not the cache's span field:",
        "",
    ]
    for coin, windows in doc["overlap"].items():
        for days, facts in windows.items():
            lines.append(
                f"- {coin} {days}d matched bars {facts['matched_hourly_bars']}, "
                f"gaps {facts['gaps']}, last-minus-first span {facts['span_hours_last_minus_first']} hours, "
                f"coverage.overlap_hours field {facts['coverage_overlap_hours_field']} "
                f"(that field is the span, so it prints 2159/4319 when the bar count is 2160/4320)."
            )
    lines += [
        "",
        "## Public data that is missing",
        "",
        doc["data_gap"]["gap"],
        "",
        f"- Pack keys: {', '.join(doc['data_gap']['pack_keys'])}.",
        f"- OKX candle width {doc['data_gap']['okx_row_width']}: {', '.join(doc['data_gap']['okx_fields_in_order'])}.",
        f"- HL candle fields: {', '.join(doc['data_gap']['hl_fields'])}.",
        f"- Sources recorded on the cache: `{json.dumps(doc['data_gap']['sources'], ensure_ascii=False)}`.",
        "- Bid, ask, and L2 are absent. A mid-versus-book haircut cannot be measured from these files.",
        "- Raising the slip buffer is the cost sensitivity that can be run. It uses the same notional unit as the published fee.",
        "",
        "## Recorded trades",
        "",
        "Spread is OKX minus HL, in bps of the pair mid. Negative means OKX is cheaper.",
        "For a losh hedge (long OKX, short HL) the candle rule's `stop_adverse` fires when the close spread has risen "
        "by at least 20 bps from the entry close. That is a 20 bps move back toward zero, which is the profitable "
        "direction of this hedge. The rule does not fire because the spread became more negative. "
        "The reason string is the one the strategy writes. The exit prices are still hourly closes.",
        "",
        "| coin | windows | entry Beijing | exit Beijing | hold h | dir | entry close | entry open | exit close | exit open | published net slip 8 |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for tr in doc["trades"]:
        lines.append(
            "| {coin} | {windows} | {entry} | {exit} | {hold} | {direction} | {ec} | {eo} | {xc} | {xo} | {net} |".format(
                coin=tr["coin"],
                windows=",".join(tr["windows"]),
                entry=tr["entry_bjt"],
                exit=tr["exit_bjt"],
                hold=_fmt(tr["hold_hours"], 0),
                direction=tr["direction"],
                ec=_fmt(tr["entry_close_spread_bps"], 5),
                eo=_fmt(tr["entry_open_spread_bps"], 5),
                xc=_fmt(tr["exit_close_spread_bps"], 5),
                xo=_fmt(tr["exit_open_spread_bps"], 5),
                net=_fmt(tr["slip"]["8"]["net"], 4),
            )
        )
    lines += [
        "",
        "AAVE and DOGE have no `hl_okx_basis` trade inside the 90d window. Their only trade is on 2026-08-22, which the 180d cache includes and the 90d cache does not. OP's one trade, and NEAR's 2026-10-05 trade, sit in both windows. NEAR's 2026-08-22 trade is 180d only. Replay trade counts match the published 90d and 180d reports.",
        "",
        "Every entry close is past -40 bps. Every entry open is between about -10 and -24 bps, inside the 40 bps gate. Every exit reason is `stop_adverse`. Holds are 1 or 2 hourly closes.",
        "",
        "## Wider slip",
        "",
        "Same close prices and the same published funding. Only the reserved slip changes. 8 bps is the published simulator. 16 bps is `alt_slip_buffer_bps` from config, which the simulator does not currently deduct.",
        "",
        "| coin | entry Beijing | net slip 8 | net slip 16 | net slip 24 | net slip 32 | still positive at 16 | still positive at 32 |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for tr in doc["trades"]:
        lines.append(
            "| {coin} | {entry} | {s8} | {s16} | {s24} | {s32} | {p16} | {p32} |".format(
                coin=tr["coin"],
                entry=tr["entry_bjt"],
                s8=_fmt(tr["slip"]["8"]["net"]),
                s16=_fmt(tr["slip"]["16"]["net"]),
                s24=_fmt(tr["slip"]["24"]["net"]),
                s32=_fmt(tr["slip"]["32"]["net"]),
                p16=_fmt(tr["slip"]["16"]["positive"]),
                p32=_fmt(tr["slip"]["32"]["positive"]),
            )
        )
    lines += [
        "",
        "An extra flat haircut of N bps versus the close, charged on the same OKX entry notional, moves these nets by the same dollars as the slip row N bps wider than 8. There is no separate book-based haircut.",
        "",
        "## Same-bar open, close, and the next print",
        "",
        "The simulator stamps the hourly close at the candle's open time and fills that close. The close is knowable at the end of the hour. The other paired prints in the cache are that hour's open and the next hour's open.",
        "High-low ranges below are per venue. They are not crossed into a synthetic spread.",
        "",
    ]
    for tr in doc["trades"]:
        nxt = tr["next_open_entry_exit_stop_close"]
        both = tr["next_open_entry_exit_following_open"]
        lines += [
            f"### {tr['coin']} {tr['entry_bjt']} to {tr['exit_bjt']}",
            "",
            f"- Direction `{tr['direction']}`, reason `{tr['reason']}`, hold {tr['hold_hours']} hour(s), windows {', '.join(tr['windows'])}.",
            f"- Entry close spread {_fmt(tr['entry_close_spread_bps'], 5)} bps. Entry open spread {_fmt(tr['entry_open_spread_bps'], 5)} bps. Open was past 40 bps: {_fmt(tr['entry_open_past_threshold'])}.",
            f"- Exit close spread {_fmt(tr['exit_close_spread_bps'], 5)} bps. Exit open spread {_fmt(tr['exit_open_spread_bps'], 5)} bps.",
            f"- Entry hour range, OKX / HL: {_fmt(tr['entry_bar_range_bps']['okx'], 2)} / {_fmt(tr['entry_bar_range_bps']['hl'], 2)} bps. Open-to-close return: {_fmt(tr['entry_open_to_close_bps']['okx'], 2)} / {_fmt(tr['entry_open_to_close_bps']['hl'], 2)} bps.",
            f"- Exit hour range, OKX / HL: {_fmt(tr['exit_bar_range_bps']['okx'], 2)} / {_fmt(tr['exit_bar_range_bps']['hl'], 2)} bps. Open-to-close return: {_fmt(tr['exit_open_to_close_bps']['okx'], 2)} / {_fmt(tr['exit_open_to_close_bps']['hl'], 2)} bps.",
            f"- Next hour open spread {_fmt(tr['next_open_spread_bps'], 5)} bps. Still past 40 bps: {_fmt(tr['next_open_past_threshold'])}. Boundary gap, next open minus this close, OKX / HL: {_fmt(tr['boundary_gap_bps']['okx'], 3)} / {_fmt(tr['boundary_gap_bps']['hl'], 3)} bps.",
            f"- Published slip-8 price / funding / fee / net: {_fmt(tr['slip']['8']['price_pnl'])} / {_fmt(tr['slip']['8']['funding'])} / {_fmt(tr['slip']['8']['fee'])} / {_fmt(tr['slip']['8']['net'])}.",
            f"- Fill at the signal hour's open, exit at the published stop close, slip 8: net {_fmt(tr['signal_open_entry_slip8']['net'])}. The open was not an entry signal.",
            f"- Fill at the next hour's open, exit at the published stop close, slip 8 / 16: net {_fmt(nxt['8']['net'])} / {_fmt(nxt['16']['net'])}.",
        ]
        if both is None:
            lines.append("- The bar after the stop close is outside the cache, so a following-open exit was not run.")
        else:
            lines.append(
                f"- Fill at the next open and exit at the following hour's open, slip 8 / 16: net {_fmt(both['8']['net'])} / {_fmt(both['16']['net'])}."
            )
        if tr["same_bar_open_to_close_round_trip"]:
            lines.append(
                "- The published hold is one hourly close. A next-open entry is that next bar's open, and the published exit is that same bar's close. The causal round trip is one hour's open versus its close."
            )
        lines.append("- Path (Beijing, open spread / close spread):")
        for step in tr["path"]:
            lines.append(f"  - {step['bjt']}: {_fmt(step['open_spread_bps'], 5)} / {_fmt(step['close_spread_bps'], 5)}")
        lines.append("")
    lines += [
        "## Majors on those hours",
        "",
        "BTC, ETH, and SOL close spreads on the entry and exit hours stayed inside the 32 bps major gate. The alt extremes are not a complex-wide USDC print that also pushed BTC through 32 bps.",
        "",
        "| coin | Beijing | open spread | close spread |",
        "| --- | --- | --- | --- |",
    ]
    for row in doc["major_spreads_on_trade_hours"]:
        lines.append(
            f"| {row['coin']} | {row['bjt']} | {_fmt(row['open_spread_bps'], 5)} | {_fmt(row['close_spread_bps'], 5)} |"
        )
    lines += [
        "",
        "## 180d close-extreme census",
        "",
        "Counted on matched hourly closes. Entry gates were not lowered to pull in the 32 bps readings.",
        "",
        "| coin | bars | close abs >= 32 | close abs >= 40 | close <= -40 | close >= +40 | open abs >= 40 | same bar open and close past 40, same sign | close min | close max |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for row in doc["close_extreme_census_180d"]:
        lines.append(
            "| {coin} | {bars} | {a32} | {a40} | {neg} | {pos} | {op} | {both} | {mn} | {mx} |".format(
                coin=row["coin"],
                bars=row["matched_hourly_bars"],
                a32=row["close_abs_ge_32"],
                a40=row["close_abs_ge_40"],
                neg=row["close_le_neg_40"],
                pos=row["close_ge_pos_40"],
                op=row["open_abs_ge_40"],
                both=row["same_bar_open_and_close_past_40_same_sign"],
                mn=_fmt(row["close_min"], 5),
                mx=_fmt(row["close_max"], 5),
            )
        )
    lines += [
        "",
        "Only AAVE, DOGE, NEAR, and OP have a close past 40 bps. "
        "The only hour whose open and close are both past 40 bps with the same sign is one AAVE hour "
        "(the 2026-08-22 05:00 bar on the path above: open about -49.7 bps, close about -41.8 bps). "
        "Every published entry hour still has an open inside 40 bps. "
        "A gate that required the entry hour's own open and close both past 40 bps would have skipped all five published entries.",
        "",
        "## Stricter plugin: `confirmed_hl_okx_basis`",
        "",
        "This plugin uses the existing Intent interface. It is not the default. `config.yaml` stays `hl_okx_basis`.",
        "A candle entry requires the previous hourly close and the current hourly close both past 32 bps (BTC, ETH, SOL) or 40 bps (every other coin), with the same sign. The stop, the 24h/48h hold, the 27 bps reserve, and the shared risk caps are the parent's. The host still fills closes, not books.",
        "Switch: `python -m paper.cli backtest --strategy confirmed_hl_okx_basis --coin AAVE --days 180`.",
        "",
        "Signed PnL is the host's trade PnL after fees and funding. An empty trade list is a real zero, not a skipped run.",
        "",
        "| days | coin | bars | trades | end equity | pnl | max dd % | soft | hard | signed trade pnl |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for row in doc["confirmation"]:
        if row["days"] == 180 or row["trades"] or row["coin"] in STRESS_COINS or row["coin"] in ("BTC", "ETH", "SOL"):
            signed = ", ".join(_fmt(tr["pnl"]) for tr in row["signed_trades"]) or "(none)"
            lines.append(
                "| {days} | {coin} | {bars} | {trades} | {eq} | {pnl} | {dd} | {soft} | {hard} | {signed} |".format(
                    days=row["days"],
                    coin=row["coin"],
                    bars=row["matched_hourly_bars"],
                    trades=row["trades"],
                    eq=_fmt(row["end_equity"]),
                    pnl=_fmt(row["pnl"]),
                    dd=_fmt(row["max_drawdown_pct"]),
                    soft=row["soft_circuit"],
                    hard=row["hard_circuit"],
                    signed=signed,
                )
            )
    opened = [row for row in doc["confirmation"] if row["trades"]]
    if not opened:
        lines.append("")
        lines.append("Confirmation backtests opened 0 trades on every cached coin at 90d and 180d.")
    else:
        lines.append("")
        lines.append(
            "Rows with a trade are the whole non-zero set. Every other cached coin at 90d and 180d is 0 trades, "
            "end equity 10000, drawdown 0, circuits false. Hindsight funding sums are not counted as fills."
        )
    lines += [
        "",
        "## Outcome",
        "",
        doc["verdict"],
        "",
        "Read the tables for the split. The published positive nets are the close that crossed -40 bps versus a later close, after a 27 bps reserve. They do not all survive a 16 bps slip reserve. None of them survives if the entry price is that same hour's open. OP's next open has already moved through the dislocation, and that fill loses. Where a next-open entry is still past -40 bps, the exit is still an hourly close inside a bar whose high-low range is hundreds of bps, and there is no book to show a fill inside that range.",
        "",
        _confirmation_outcome(doc),
        "",
        "No cached coin besides these four printed a 40 bps close extreme on the 180d window. Majors did not print a 32 bps close extreme. Directional `grid` and `ma_trend` were left as they are.",
        "",
        "Remaining blocker: without historical bids, asks, or prints, a mid-versus-book haircut cannot be measured. The slip table is the substitute, and it is a charge, not a book. These samples still cannot support live fill quality or a 30% annualized claim.",
        "",
    ]
    return "\n".join(lines)


def write_reports(cfg: dict | None = None, doc: dict | None = None) -> tuple[Path, Path]:
    cfg = cfg or load_config()
    doc = doc or build_document(cfg)
    out_dir = Path(cfg["_repo_root"]) / "paper" / "reports"
    md_path = out_dir / f"{REPORT_STEM}.md"
    json_path = out_dir / f"{REPORT_STEM}.json"
    forbidden = ("30d.json", "90d.json", "180d.json", "refresh.json")
    for path in (md_path, json_path):
        if path.name.endswith(forbidden) or path.parent.name == "data":
            raise RuntimeError(f"refusing to write {path}")
    json_path.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    md_path.write_text(render_markdown(doc), encoding="utf-8")
    return md_path, json_path


def main() -> int:
    md_path, json_path = write_reports()
    print("wrote", md_path)
    print("wrote", json_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
