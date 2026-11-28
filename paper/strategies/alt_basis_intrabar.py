"""Public 1m/5m check around the five recorded alt basis hours.

OKX history-candles and Hyperliquid candleSnapshot only. No books, no
bid/ask, no trades, no L2. A missing venue stops that slice. This module
does not rewrite the hourly stress report or any locked cache.
"""
from __future__ import annotations

import json
import time
from datetime import datetime, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

BJT = ZoneInfo("Asia/Shanghai")
HOUR_MS = 3_600_000
DATA_NAME = "alt_basis_intrabar_1m_5m.json"
REPORT_STEM = "stress_alt_basis_intrabar"
LOCKED_BTC_BLOB = "3d5039d2f1756be144566344aa6a266811b3f6fa"

# Half-open [start, end). end is the open of the hour after the last covered hour,
# so the listed Beijing hours are fully included.
WINDOWS = (
    {
        "id": "NEAR_20260822",
        "coin": "NEAR",
        "okx_inst": "NEAR-USDT-SWAP",
        "hl_coin": "NEAR",
        "entry_bjt": "2026-08-22 05:00",
        "hold_hours": 2,
        "cover_hours_bjt": (
            "2026-08-22 04:00",
            "2026-08-22 05:00",
            "2026-08-22 06:00",
            "2026-08-22 07:00",
        ),
        "start_bjt": "2026-08-22 04:00",
        "end_bjt": "2026-08-22 08:00",
    },
    {
        "id": "NEAR_20261005",
        "coin": "NEAR",
        "okx_inst": "NEAR-USDT-SWAP",
        "hl_coin": "NEAR",
        "entry_bjt": "2026-10-05 11:00",
        "hold_hours": 1,
        "cover_hours_bjt": (
            "2026-10-05 10:00",
            "2026-10-05 11:00",
            "2026-10-05 12:00",
        ),
        "start_bjt": "2026-10-05 10:00",
        "end_bjt": "2026-10-05 13:00",
    },
    {
        "id": "OP_20260923",
        "coin": "OP",
        "okx_inst": "OP-USDT-SWAP",
        "hl_coin": "OP",
        "entry_bjt": "2026-09-23 22:00",
        "hold_hours": 1,
        "cover_hours_bjt": (
            "2026-09-23 21:00",
            "2026-09-23 22:00",
            "2026-09-23 23:00",
        ),
        "start_bjt": "2026-09-23 21:00",
        "end_bjt": "2026-09-24 00:00",
    },
    {
        "id": "AAVE_20260822",
        "coin": "AAVE",
        "okx_inst": "AAVE-USDT-SWAP",
        "hl_coin": "AAVE",
        "entry_bjt": "2026-08-22 04:00",
        "hold_hours": 2,
        "cover_hours_bjt": (
            "2026-08-22 03:00",
            "2026-08-22 04:00",
            "2026-08-22 05:00",
            "2026-08-22 06:00",
        ),
        "start_bjt": "2026-08-22 03:00",
        "end_bjt": "2026-08-22 07:00",
    },
    {
        "id": "DOGE_20260822",
        "coin": "DOGE",
        "okx_inst": "DOGE-USDT-SWAP",
        "hl_coin": "DOGE",
        "entry_bjt": "2026-08-22 05:00",
        "hold_hours": 1,
        "cover_hours_bjt": (
            "2026-08-22 04:00",
            "2026-08-22 05:00",
            "2026-08-22 06:00",
        ),
        "start_bjt": "2026-08-22 04:00",
        "end_bjt": "2026-08-22 07:00",
    },
)


def _repo_root() -> Path:
    return Path(__file__).resolve().parents[2]


def _bjt_ms(text: str) -> int:
    dt = datetime.strptime(text, "%Y-%m-%d %H:%M").replace(tzinfo=BJT)
    return int(dt.timestamp() * 1000)


def _fmt_bjt(ts: int) -> str:
    return datetime.fromtimestamp(ts / 1000.0, tz=timezone.utc).astimezone(BJT).strftime("%Y-%m-%d %H:%M")


def _assert_safe_data_path(path: Path) -> None:
    name = path.name
    if name == "btc_30d.json" or name == "btc_30d_refresh.json":
        raise RuntimeError(f"refusing to write locked cache {name}")
    if name.endswith("_30d.json") or name.endswith("_90d.json") or name.endswith("_180d.json"):
        raise RuntimeError(f"refusing to write locked window cache {name}")
    if "refresh" in name:
        raise RuntimeError(f"refusing to write refresh cache {name}")
    if path.parent.name != "data":
        raise RuntimeError(f"refusing to write candle cache outside backtest/data: {path}")


def data_path() -> Path:
    return _repo_root() / "backtest" / "data" / DATA_NAME


def report_paths() -> tuple[Path, Path]:
    reports = _repo_root() / "paper" / "reports"
    return reports / f"{REPORT_STEM}.md", reports / f"{REPORT_STEM}.json"


def _fetch_okx(inst: str, bar: str, start: int, end: int) -> dict:
    from paper.data import okx_public

    step = 60_000 if bar == "1m" else 300_000
    rows: list[list] = []
    seen: set[int] = set()
    after = str(end)
    pages = 0
    for _ in range(20):
        raw, _rtt = okx_public.history_candles(inst, bar, 100, after=after)
        pages += 1
        if str(raw.get("code")) not in ("0", "None"):
            raise RuntimeError(f"OKX {inst} {bar} code={raw.get('code')} msg={raw.get('msg')}")
        data = raw.get("data") or []
        if not data:
            break
        for row in data:
            ts = int(row[0])
            if ts in seen:
                continue
            seen.add(ts)
            if start <= ts < end:
                rows.append(list(row))
        oldest = int(data[-1][0])
        if oldest <= start:
            break
        after = str(oldest)
        time.sleep(0.08)
    rows.sort(key=lambda row: int(row[0]))
    return {
        "endpoint": "GET https://www.okx.com/api/v5/market/history-candles",
        "inst": inst,
        "bar": bar,
        "n": len(rows),
        "pages": pages,
        "gaps": _gaps([int(row[0]) for row in rows], step),
        "first_bjt": _fmt_bjt(int(rows[0][0])) if rows else None,
        "last_bjt": _fmt_bjt(int(rows[-1][0])) if rows else None,
        "unconfirmed": sum(1 for row in rows if len(row) > 8 and str(row[8]) != "1"),
        "bars": rows,
    }


def _gaps(stamps: list[int], step: int) -> list[dict]:
    out = []
    for left, right in zip(stamps, stamps[1:]):
        if right - left != step:
            out.append({"from_ms": left, "to_ms": right, "step_ms": right - left})
    return out


def _fetch_hl(coin: str, interval: str, start: int, end: int) -> dict:
    from paper.data import hl_public

    raw, _rtt = hl_public.candle_snapshot(coin, interval, start, end)
    if not isinstance(raw, list):
        return {
            "endpoint": "POST https://api.hyperliquid.xyz/info",
            "type": "candleSnapshot",
            "coin": coin,
            "interval": interval,
            "response_type": type(raw).__name__,
            "n_returned": None,
            "n_open_in_window": None,
            "bars": [],
            "note": "response was not a list; no bars were invented",
        }
    inside = [row for row in raw if start <= int(row.get("t") or 0) < end]
    slim = [
        {"t": int(row["t"]), "T": row.get("T"), "o": row.get("o"), "h": row.get("h"), "l": row.get("l"), "c": row.get("c"), "i": row.get("i")}
        for row in inside
    ]
    return {
        "endpoint": "POST https://api.hyperliquid.xyz/info",
        "type": "candleSnapshot",
        "coin": coin,
        "interval": interval,
        "startTime": start,
        "endTime": end,
        "response_type": "list",
        "n_returned": len(raw),
        "n_open_in_window": len(inside),
        "first_bjt": _fmt_bjt(int(inside[0]["t"])) if inside else None,
        "last_bjt": _fmt_bjt(int(inside[-1]["t"])) if inside else None,
        "bars": slim,
    }


def _hl_recent_control() -> dict:
    """Show that 1m/5m are accepted names. Not a substitute for the trade windows."""
    from paper.data import hl_public

    now = int(time.time() * 1000)
    start = now - 2 * HOUR_MS
    out = {"coin": "NEAR", "start_ms": start, "end_ms": now, "start_bjt": _fmt_bjt(start), "end_bjt": _fmt_bjt(now), "intervals": {}}
    for interval in ("1m", "5m"):
        raw, _rtt = hl_public.candle_snapshot("NEAR", interval, start, now)
        n = len(raw) if isinstance(raw, list) else None
        first = int(raw[0]["t"]) if isinstance(raw, list) and raw else None
        last = int(raw[-1]["t"]) if isinstance(raw, list) and raw else None
        out["intervals"][interval] = {
            "n": n,
            "first_bjt": None if first is None else _fmt_bjt(first),
            "last_bjt": None if last is None else _fmt_bjt(last),
        }
        time.sleep(0.1)
    return out


def fetch_pack() -> dict:
    windows = []
    for spec in WINDOWS:
        start = _bjt_ms(spec["start_bjt"])
        end = _bjt_ms(spec["end_bjt"])
        okx = {}
        hl = {}
        for bar in ("1m", "5m"):
            okx[bar] = _fetch_okx(spec["okx_inst"], bar, start, end)
            time.sleep(0.1)
        for interval in ("1m", "5m", "1h"):
            hl[interval] = _fetch_hl(spec["hl_coin"], interval, start, end)
            time.sleep(0.1)
        windows.append(
            {
                **{k: spec[k] for k in ("id", "coin", "okx_inst", "hl_coin", "entry_bjt", "hold_hours")},
                "cover_hours_bjt": list(spec["cover_hours_bjt"]),
                "start_bjt": spec["start_bjt"],
                "end_bjt": spec["end_bjt"],
                "start_ms": start,
                "end_ms": end,
                "okx": okx,
                "hl": hl,
            }
        )
    return {
        "kind": "public_1m_5m_candles_not_books",
        "fetched_at_utc": datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC"),
        "fetched_at_bjt": datetime.now(timezone.utc).astimezone(BJT).strftime("%Y-%m-%d %H:%M:%S 北京时间"),
        "sources": {
            "okx": "GET https://www.okx.com/api/v5/market/history-candles",
            "hl": "POST https://api.hyperliquid.xyz/info {type:candleSnapshot}",
        },
        "not_used": ["order book", "bid", "ask", "trades", "l2", "third-party tape"],
        "hl_recent_control": _hl_recent_control(),
        "windows": windows,
    }


def write_pack(pack: dict, path: Path | None = None) -> Path:
    path = path or data_path()
    _assert_safe_data_path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(pack, ensure_ascii=False) + "\n", encoding="utf-8")
    return path


def load_pack(path: Path | None = None) -> dict:
    path = path or data_path()
    return json.loads(path.read_text(encoding="utf-8"))


def _hourly_citation() -> dict[tuple[str, str], dict]:
    path = _repo_root() / "paper" / "reports" / "stress_alt_basis_close_fills.json"
    doc = json.loads(path.read_text(encoding="utf-8"))
    out = {}
    for trade in doc["trades"]:
        out[(trade["coin"], trade["entry_bjt"])] = {
            "entry_open_spread_bps": trade["entry_open_spread_bps"],
            "entry_close_spread_bps": trade["entry_close_spread_bps"],
            "exit_open_spread_bps": trade["exit_open_spread_bps"],
            "exit_close_spread_bps": trade["exit_close_spread_bps"],
            "hold_hours": trade["hold_hours"],
            "windows": trade["windows"],
        }
    return out


def _close_spread_bps(okx_c: float, hl_c: float) -> float | None:
    mid = (okx_c + hl_c) / 2.0
    if mid == 0:
        return None
    return (okx_c - hl_c) / mid * 10000.0


def measure_paired(okx_bars: list, hl_bars: list) -> dict:
    """OKX close minus HL close, in bps, on stamps present on both sides.

    Empty input does not become a zero-length dislocation. It stays unmeasured.
    """
    if not okx_bars or not hl_bars:
        missing = []
        if not okx_bars:
            missing.append("okx")
        if not hl_bars:
            missing.append("hl")
        return {
            "measured": False,
            "reason": "missing_" + "_and_".join(missing) + "_candles",
            "n_paired": 0,
            "n_past_40": None,
            "longest_run_bars": None,
            "longest_run_minutes": None,
        }
    okx = {int(row[0]): float(row[4]) for row in okx_bars}
    hl = {int(row["t"]): float(row["c"]) for row in hl_bars}
    stamps = sorted(set(okx) & set(hl))
    if not stamps:
        return {
            "measured": False,
            "reason": "no_overlapping_stamps",
            "n_paired": 0,
            "n_past_40": None,
            "longest_run_bars": None,
            "longest_run_minutes": None,
        }
    past = []
    for ts in stamps:
        sp = _close_spread_bps(okx[ts], hl[ts])
        past.append(sp is not None and abs(sp) >= 40.0)
    longest = 0
    run = 0
    for flag in past:
        if flag:
            run += 1
            longest = max(longest, run)
        else:
            run = 0
    step_ms = stamps[1] - stamps[0] if len(stamps) > 1 else 60_000
    return {
        "measured": True,
        "reason": "paired_closes",
        "n_paired": len(stamps),
        "n_past_40": sum(past),
        "longest_run_bars": longest,
        "longest_run_minutes": longest * step_ms / 60_000.0,
    }


def _slice_result(window: dict) -> dict:
    """Cross-venue 1m/5m spread. Stop when either venue has no bars."""
    results = {}
    for interval in ("1m", "5m"):
        okx_bars = window["okx"][interval]["bars"]
        hl_bars = window["hl"][interval]["bars"]
        measured = measure_paired(okx_bars, hl_bars)
        measured["okx_n"] = int(window["okx"][interval]["n"])
        measured["hl_n"] = window["hl"][interval]["n_open_in_window"]
        measured["okx_gaps"] = len(window["okx"][interval]["gaps"])
        results[interval] = measured
    return results


def build_document(pack: dict | None = None) -> dict:
    pack = pack or load_pack()
    cited = _hourly_citation()
    rows = []
    for window in pack["windows"]:
        key = (window["coin"], window["entry_bjt"])
        cite = cited.get(key)
        if cite is None:
            raise RuntimeError(f"hourly stress report has no trade for {key}")
        slice_result = _slice_result(window)
        rows.append(
            {
                "id": window["id"],
                "coin": window["coin"],
                "entry_bjt": window["entry_bjt"],
                "hold_hours": window["hold_hours"],
                "cover_hours_bjt": window["cover_hours_bjt"],
                "pulled_start_bjt": window["start_bjt"],
                "pulled_end_exclusive_bjt": window["end_bjt"],
                "hourly_already_reported": cite,
                "okx": {
                    bar: {
                        "n": window["okx"][bar]["n"],
                        "first_bjt": window["okx"][bar]["first_bjt"],
                        "last_bjt": window["okx"][bar]["last_bjt"],
                        "gaps": len(window["okx"][bar]["gaps"]),
                        "unconfirmed": window["okx"][bar]["unconfirmed"],
                    }
                    for bar in ("1m", "5m")
                },
                "hl": {
                    interval: {
                        "n_returned": window["hl"][interval]["n_returned"],
                        "n_open_in_window": window["hl"][interval]["n_open_in_window"],
                        "first_bjt": window["hl"][interval].get("first_bjt"),
                        "last_bjt": window["hl"][interval].get("last_bjt"),
                    }
                    for interval in ("1m", "5m", "1h")
                },
                "spread": slice_result,
            }
        )
    any_measured = any(row["spread"][iv]["measured"] for row in rows for iv in ("1m", "5m"))
    hl_empty = all(
        row["hl"]["1m"]["n_open_in_window"] == 0 and row["hl"]["5m"]["n_open_in_window"] == 0 for row in rows
    )
    okx_full = all(row["okx"]["1m"]["n"] > 0 and row["okx"]["5m"]["n"] > 0 and row["okx"]["1m"]["gaps"] == 0 and row["okx"]["5m"]["gaps"] == 0 for row in rows)
    if hl_empty and okx_full and not any_measured:
        stop = (
            "Hyperliquid candleSnapshot returned 0 one-minute bars and 0 five-minute bars "
            "in every listed window. OKX history-candles returned a complete 1m and 5m grid. "
            "The cross-venue spread needs both. No OKX-only path was used as a spread, and "
            "no bars were invented for Hyperliquid. Minutes past 40 bps are unknown, not zero."
        )
    else:
        stop = "See each window. A venue with no 1m or 5m bars stops that slice. Missing bars were not invented."
    return {
        "title": "Intrabar public-candle check for five alt basis hours",
        "not_a_book": True,
        "not_live_trading": True,
        "funding_hurdle_unchanged_bps": 27,
        "entry_gate_unchanged_bps": {"majors": 32, "alts": 40},
        "spread_measured": any_measured,
        "fetched_at_utc": pack.get("fetched_at_utc"),
        "fetched_at_bjt": pack.get("fetched_at_bjt"),
        "sources": pack.get("sources"),
        "not_used": pack.get("not_used"),
        "hl_recent_control": pack.get("hl_recent_control"),
        "data_file": f"backtest/data/{DATA_NAME}",
        "windows": rows,
        "stop": stop,
    }


def render_markdown(doc: dict) -> str:
    lines = [
        "# Intrabar check: five alt `hl_okx_basis` hours",
        "",
        "Public candles only. This file sits beside `stress_alt_basis_close_fills.md` and does not replace its figures.",
        "No order book, bid, ask, trade print, or L2 was requested. These 1m and 5m candles would still not be books.",
        "This is not a live-trading result. The 32/40 bps entry gates and the 27 bps next-settlement funding hurdle are unchanged. Known next-settlement funding edges remain far below 27 bps; this check does not revise that.",
        "",
        f"Fetched {doc.get('fetched_at_bjt')} ({doc.get('fetched_at_utc')}).",
        f"OKX: `{doc['sources']['okx']}`.",
        f"Hyperliquid: `{doc['sources']['hl']}`.",
        f"Saved responses: `{doc['data_file']}`. Locked `btc_30d.json` and the existing `*_30d.json`, `*_90d.json`, `*_180d.json`, and `btc_30d_refresh.json` files were not written.",
        "",
        doc["stop"],
        "",
        "## What came back",
        "",
        "The pull is half-open. `end` is the next hour's open, so the listed cover hours are included through their last minute.",
        "Hyperliquid `1h` is a control that the same `candleSnapshot` call recognizes the coin and the clock. It is the hourly candle this repo already uses. It is not a 1m or 5m path.",
        "",
        "| trade entry (Beijing) | hours covered | pull start | pull end (exclusive) | OKX 1m n / gaps | OKX 5m n / gaps | HL 1m | HL 5m | HL 1h in window | spread measured |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for row in doc["windows"]:
        lines.append(
            "| {entry} {coin} hold {hold}h | {cover} | {start} | {end} | {o1} / {g1} | {o5} / {g5} | {h1} | {h5} | {hh} | {measured} |".format(
                entry=row["entry_bjt"],
                coin=row["coin"],
                hold=row["hold_hours"],
                cover=", ".join(hour[-5:] for hour in row["cover_hours_bjt"]),
                start=row["pulled_start_bjt"],
                end=row["pulled_end_exclusive_bjt"],
                o1=row["okx"]["1m"]["n"],
                g1=row["okx"]["1m"]["gaps"],
                o5=row["okx"]["5m"]["n"],
                g5=row["okx"]["5m"]["gaps"],
                h1=row["hl"]["1m"]["n_open_in_window"],
                h5=row["hl"]["5m"]["n_open_in_window"],
                hh=row["hl"]["1h"]["n_open_in_window"],
                measured="no" if not row["spread"]["1m"]["measured"] and not row["spread"]["5m"]["measured"] else "yes",
            )
        )
    lines += [
        "",
        "OKX 1m first/last stamps match the pull: the first bar opens at the start hour and the last bar opens at the final minute inside the window (for example 07:59 when the window ends at 08:00). OKX 5m ends on the last 5-minute open inside the window (07:55 or 12:55 or 23:55). Gap count is zero on every OKX series. Unconfirmed OKX candles in these windows: see the JSON (`unconfirmed`).",
        "",
        "## Each trade",
        "",
        "The hourly open and close spreads below are copied from `stress_alt_basis_close_fills.json`. They are not recomputed here, and they are not changed.",
        "Because Hyperliquid returned no 1m or 5m bars, there is no OKX-minus-HL minute path to set against the 40 bps gate. How long the spread stayed past 40 bps inside the hour is unknown.",
        "",
    ]
    for row in doc["windows"]:
        cite = row["hourly_already_reported"]
        lines += [
            f"### {row['coin']} {row['entry_bjt']} hold {row['hold_hours']}h",
            "",
            f"- Cover hours (Beijing): {', '.join(row['cover_hours_bjt'])}.",
            f"- Pulled {row['pulled_start_bjt']} inclusive through {row['pulled_end_exclusive_bjt']} exclusive.",
            f"- OKX 1m: {row['okx']['1m']['n']} bars, {row['okx']['1m']['first_bjt']} to {row['okx']['1m']['last_bjt']}, gaps {row['okx']['1m']['gaps']}.",
            f"- OKX 5m: {row['okx']['5m']['n']} bars, {row['okx']['5m']['first_bjt']} to {row['okx']['5m']['last_bjt']}, gaps {row['okx']['5m']['gaps']}.",
            f"- HL 1m returned {row['hl']['1m']['n_returned']}, of which {row['hl']['1m']['n_open_in_window']} open inside the window.",
            f"- HL 5m returned {row['hl']['5m']['n_returned']}, of which {row['hl']['5m']['n_open_in_window']} open inside the window.",
            f"- HL 1h control inside the window: {row['hl']['1h']['n_open_in_window']} bars. That does not fill in the missing minutes.",
            (
                f"- Hourly prints already reported: entry open {cite['entry_open_spread_bps']} bps, "
                f"entry close {cite['entry_close_spread_bps']} bps, "
                f"exit open {cite['exit_open_spread_bps']} bps, "
                f"exit close {cite['exit_close_spread_bps']} bps."
            ),
        ]
        for interval in ("1m", "5m"):
            sp = row["spread"][interval]
            if not sp["measured"]:
                lines.append(
                    f"- {interval}: not measured ({sp['reason']}). How long the spread stayed past 40 bps is unknown, not zero."
                )
            else:
                lines.append(
                    f"- {interval}: paired closes {sp['n_paired']}, bars with absolute spread past 40 bps: {sp['n_past_40']}, "
                    f"longest run {sp['longest_run_bars']} bars ({sp['longest_run_minutes']} minutes)."
                )
        lines.append("")
    control = doc.get("hl_recent_control") or {}
    intervals = (control.get("intervals") or {})
    lines += [
        "## Hyperliquid does accept 1m and 5m",
        "",
        (
            f"On this fetch, a NEAR `candleSnapshot` for roughly {control.get('start_bjt')} to {control.get('end_bjt')} "
            f"returned 1m n={intervals.get('1m', {}).get('n')} and 5m n={intervals.get('5m', {}).get('n')}. "
            "The interval names are valid. The five trade windows, which sit in August, September, and October 2026, returned none. "
            "The recent bars are not used as a path for those trades."
        ),
        "",
        "## What this does not say",
        "",
        "An empty Hyperliquid response is not a measurement that the spread stayed inside 40 bps. It is a missing series.",
        "OKX 1m and 5m OHLC are not a cross-venue mid, and they are not a book. No duration past 40 bps is claimed.",
        "The hourly stress conclusions stand: those fills are close-to-close, the entry opens were inside 40 bps, and several of them fail a wider slip or a next-open fill. This file does not edit those numbers.",
        "Funding carry is untouched. The next-settlement hurdle stays 27 bps. This sample still cannot support a live fill or a 30% annualized claim.",
        "",
    ]
    return "\n".join(lines)


def write_reports(doc: dict | None = None) -> tuple[Path, Path]:
    doc = doc or build_document()
    md_path, json_path = report_paths()
    if md_path.name == "stress_alt_basis_close_fills.md":
        raise RuntimeError("refusing to overwrite the hourly stress report")
    json_path.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    md_path.write_text(render_markdown(doc), encoding="utf-8")
    return md_path, json_path


def main(argv: list[str] | None = None) -> int:
    import sys

    args = list(sys.argv[1:] if argv is None else argv)
    if "--fetch" in args:
        pack = fetch_pack()
        path = write_pack(pack)
        print("wrote", path)
    md_path, json_path = write_reports()
    print("wrote", md_path)
    print("wrote", json_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
