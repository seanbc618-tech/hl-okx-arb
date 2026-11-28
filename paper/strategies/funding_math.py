"""Settlement-aligned funding math.

OKX settles on the public interval (1h, 2h, 4h, or 8h). HL settles every
hour. Only the next already-known OKX settlement and the next HL hour are
scored as income. Later settlements inside the hold are counted as a
schedule, not as locked cash. HL's hourly rate is never multiplied by 8.
"""
from __future__ import annotations

import statistics

from paper.strategies.risk_limits import round_trip_hurdle_bps, taker_leg_bps

_ALLOWED_OKX_HOURS = (1.0, 2.0, 4.0, 8.0)
_HOUR_MS = 3_600_000


def snap_okx_interval_hours(hours: float | None) -> float | None:
    if hours is None:
        return None
    try:
        h = float(hours)
    except (TypeError, ValueError):
        return None
    if h <= 0:
        return None
    best = min(_ALLOWED_OKX_HOURS, key=lambda x: abs(x - h))
    if abs(best - h) > 0.25:
        return None
    return best


def infer_okx_interval_hours(funding_times_ms: list[int]) -> tuple[float | None, str]:
    """Median gap of public fundingTime values, snapped to 1/2/4/8h."""
    times = sorted(int(t) for t in funding_times_ms)
    gaps = [(b - a) / _HOUR_MS for a, b in zip(times, times[1:]) if b > a]
    if not gaps:
        return None, "missing"
    med = statistics.median(gaps)
    snapped = snap_okx_interval_hours(med)
    if snapped is None:
        return None, "unrecognized_gap"
    return snapped, "history_gap"


def interval_from_public_record(fr: dict) -> tuple[float | None, str]:
    """Read the OKX funding-rate payload. Gap is fundingTime -> nextFundingTime, else prev -> fundingTime."""
    def _dh(a, b) -> float | None:
        if not a or not b:
            return None
        return (int(b) - int(a)) / _HOUR_MS

    raw = _dh(fr.get("fundingTime"), fr.get("nextFundingTime"))
    source = "fundingTime_to_nextFundingTime"
    if raw is None:
        raw = _dh(fr.get("prevFundingTime"), fr.get("fundingTime"))
        source = "prevFundingTime_to_fundingTime"
    snapped = snap_okx_interval_hours(raw)
    if snapped is None:
        return None, "missing" if raw is None else "unrecognized_endpoint_gap"
    return snapped, source


def _slots_after(first_ms: int | None, now_ms: int, end_ms: int, step_ms: int | None) -> int:
    if first_ms is None:
        return 0
    t = int(first_ms)
    if step_ms is None or step_ms <= 0:
        return 1 if now_ms < t <= end_ms else 0
    guard = 0
    while t <= now_ms and guard < 100000:
        t += step_ms
        guard += 1
    n = 0
    while t <= end_ms and n < 100000:
        n += 1
        t += step_ms
    return n


def schedule_counts(
    now_ms: int,
    hold_ms: int,
    *,
    okx_next_ms: int | None,
    okx_interval_hours: float | None,
) -> dict:
    """How many settlements fall in (now, now+hold]. Only the first of each venue is scoreable."""
    end = int(now_ms) + int(hold_ms)
    step = None
    if okx_interval_hours:
        step = int(round(float(okx_interval_hours) * _HOUR_MS))
    okx_slots = _slots_after(okx_next_ms, now_ms, end, step)
    next_hour = ((int(now_ms) // _HOUR_MS) + 1) * _HOUR_MS
    hl_slots = _slots_after(next_hour, now_ms, end, _HOUR_MS)
    return {
        "okx_slots_in_hold": okx_slots,
        "hl_slots_in_hold": hl_slots,
        "hl_hourly_times_8_used": False,
    }


def known_edge_bps(
    *,
    now_ms: int,
    hold_ms: int,
    okx_rate: float | None,
    okx_next_ms: int | None,
    okx_interval_hours: float | None,
    hl_hourly: float | None,
    hl_next_ms: int | None,
) -> dict:
    """Score one OKX settlement and one HL hour when each falls inside the hold.

    ``okx_rate`` / ``hl_hourly`` are fractions of notional (exchange sign:
    positive means longs pay). They are not multiplied by the number of
    later settlements.
    """
    counts = schedule_counts(
        now_ms,
        hold_ms,
        okx_next_ms=okx_next_ms,
        okx_interval_hours=okx_interval_hours,
    )
    end = int(now_ms) + int(hold_ms)
    hl_slots = _slots_after(hl_next_ms, now_ms, end, _HOUR_MS) if hl_next_ms is not None else 0
    counts["hl_slots_in_hold"] = hl_slots
    score_okx = (
        okx_rate is not None
        and okx_next_ms is not None
        and now_ms < int(okx_next_ms) <= now_ms + hold_ms
    )
    score_hl = (
        hl_hourly is not None
        and hl_next_ms is not None
        and now_ms < int(hl_next_ms) <= now_ms + hold_ms
    )
    okx = float(okx_rate) if score_okx else 0.0
    hl = float(hl_hourly) if score_hl else 0.0
    losh = (-okx + hl) * 10000.0
    lhso = (okx - hl) * 10000.0
    if losh >= lhso:
        direction, best = "losh", losh
    else:
        direction, best = "lhso", lhso
    okx_slots = int(counts["okx_slots_in_hold"])
    hl_slots = int(counts["hl_slots_in_hold"])
    return {
        "direction": direction,
        "best_bps": best,
        "edge_losh_bps": losh,
        "edge_lhso_bps": lhso,
        "scored_okx": bool(score_okx),
        "scored_hl": bool(score_hl),
        "scored_okx_payments": 1 if score_okx else 0,
        "scored_hl_hours": 1 if score_hl else 0,
        "okx_slots_in_hold": okx_slots,
        "hl_slots_in_hold": hl_slots,
        "okx_unscored_slots": max(0, okx_slots - (1 if score_okx else 0)),
        "hl_unscored_hours": max(0, hl_slots - (1 if score_hl else 0)),
        "hl_hourly_times_8_used": False,
        "okx_rate": okx_rate,
        "hl_hourly": hl_hourly,
        "okx_interval_hours": okx_interval_hours,
    }


def carry_decision(edge: dict, cfg: dict, params: dict | None) -> dict:
    hurdle = round_trip_hurdle_bps(cfg, params)
    taker, slip = taker_leg_bps(cfg)
    best = float(edge["best_bps"])
    return {
        **edge,
        "taker_round_trip_bps": taker,
        "slip_buffer_bps": slip,
        "hurdle_bps": hurdle,
        "enter": best + 1e-12 >= hurdle and best > 0,
        "maker_not_used": True,
    }


def ex_post_static(okx: list[tuple[int, float]], hl: list[tuple[int, float]], start_ms: int, end_ms: int) -> dict:
    """Sum of realized settlement rates inside [start, end]. Not an entry signal.

    Each OKX record is one settlement (its own interval). Each HL record is
    one hour. Nothing is scaled by 8.
    """
    okx_r = [r for t, r in okx if start_ms <= t <= end_ms]
    hl_r = [r for t, r in hl if start_ms <= t <= end_ms]
    okx_bps = sum(okx_r) * 10000.0
    hl_bps = sum(hl_r) * 10000.0
    okx_abs = sum(abs(r) for r in okx_r) * 10000.0
    hl_abs = sum(abs(r) for r in hl_r) * 10000.0
    span_ms = max(1, end_ms - start_ms)
    days = span_ms / 86_400_000.0
    losh = -okx_bps + hl_bps
    lhso = -losh
    return {
        "okx_settlements": len(okx_r),
        "hl_hours": len(hl_r),
        "okx_signed_bps": okx_bps,
        "hl_signed_bps": hl_bps,
        "okx_abs_bps": okx_abs,
        "hl_abs_bps": hl_abs,
        "static_losh_bps": losh,
        "static_lhso_bps": lhso,
        "best_static_bps": max(losh, lhso),
        "best_static_direction": "losh" if losh >= lhso else "lhso",
        "span_days": days,
        "best_static_bps_per_day": max(losh, lhso) / days if days else None,
        "hl_hourly_times_8_used": False,
        "note": (
            "Ex-post sum of public settlement rates while a hedge is imagined "
            "held for the whole window. The favorable direction is known only "
            "after the window. This is not a fill and not locked income."
        ),
    }
