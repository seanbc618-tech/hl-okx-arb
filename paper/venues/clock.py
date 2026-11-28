"""Settlement clocks. One next already-printed settlement per venue, never a 24h sum."""
from __future__ import annotations

import statistics

_HOUR_MS = 3_600_000
_COMMON = (1.0, 2.0, 4.0, 8.0)


def infer_interval_hours(times_ms: list[int]) -> tuple[float | None, str]:
    times = sorted({int(t) for t in times_ms})
    gaps = [(b - a) / _HOUR_MS for a, b in zip(times, times[1:]) if b > a]
    if len(gaps) < 2:
        return None, "missing"
    med = float(statistics.median(gaps))
    snapped = min(_COMMON, key=lambda h: abs(h - med))
    if abs(snapped - med) <= 0.25:
        return float(snapped), "history_gap"
    rounded = round(med)
    if 1 <= rounded <= 24 and abs(rounded - med) <= 0.05:
        return float(rounded), "history_gap"
    return None, "unrecognized_gap"


def resolve_interval(published: float | None, times_ms: list[int]) -> tuple[float | None, str]:
    inferred, src = infer_interval_hours(times_ms)
    pub = None
    if published is not None:
        try:
            pub = float(published)
        except (TypeError, ValueError):
            pub = None
        if pub is not None and pub <= 0:
            pub = None
    if pub is not None and inferred is not None and abs(pub - inferred) > 0.25:
        return None, f"published_{pub:g}_disagrees_with_{inferred:g}"
    if inferred is not None:
        if pub is None:
            return inferred, src
        return inferred, f"published_{pub:g}_matches_history"
    if pub is not None:
        return pub, "published_only"
    return None, src


def _step_ms(interval_h: float | None) -> int | None:
    if interval_h is None:
        return None
    step = int(round(float(interval_h) * _HOUR_MS))
    return step if step > 0 else None


def next_after(now_ms: int, last_ms: int | None, interval_h: float | None) -> int | None:
    step = _step_ms(interval_h)
    if last_ms is None or step is None:
        return None
    t = int(last_ms)
    guard = 0
    while t <= int(now_ms) and guard < 100000:
        t += step
        guard += 1
    return t


def last_print(events: list[tuple[int, float]], now_ms: int) -> tuple[int, float] | None:
    last = None
    for ts, rate in events:
        if int(ts) <= int(now_ms):
            last = (int(ts), float(rate))
        else:
            break
    return last


def slots_in_hold(now_ms: int, hold_ms: int, first_ms: int | None, interval_h: float | None) -> int:
    if first_ms is None:
        return 0
    step = _step_ms(interval_h)
    end = int(now_ms) + int(hold_ms)
    t = int(first_ms)
    if step is None:
        return 1 if now_ms < t <= end else 0
    n = 0
    guard = 0
    while t <= end and guard < 100000:
        if t > now_ms:
            n += 1
        t += step
        guard += 1
    return n


def project_settlement(
    events: list[tuple[int, float]],
    now_ms: int,
    interval_h: float | None,
) -> tuple[float | None, int | None]:
    """Carry the last print at or before now forward to the next timestamp.

    Events after ``now_ms`` are ignored. This is not a forecast and not a sum.
    """
    last = last_print(events, now_ms)
    if last is None:
        return None, None
    return last[1], next_after(now_ms, last[0], interval_h)


def edge_from_projected(
    *,
    now_ms: int,
    hold_ms: int,
    left_rate: float | None,
    left_next_ms: int | None,
    left_interval_h: float | None,
    right_rate: float | None,
    right_next_ms: int | None,
    right_interval_h: float | None,
) -> dict:
    """Score at most one settlement per side. Later slots stay unscored."""
    end = int(now_ms) + int(hold_ms)

    def _one(rate, nxt) -> tuple[bool, float]:
        if rate is None or nxt is None:
            return False, 0.0
        if int(now_ms) < int(nxt) <= end:
            return True, float(rate)
        return False, 0.0

    score_l, pay_l = _one(left_rate, left_next_ms)
    score_r, pay_r = _one(right_rate, right_next_ms)
    long_left = (-pay_l + pay_r) * 10000.0
    short_left = (pay_l - pay_r) * 10000.0
    if long_left >= short_left:
        direction, best = "long_left", long_left
    else:
        direction, best = "short_left", short_left
    left_slots = slots_in_hold(now_ms, hold_ms, left_next_ms, left_interval_h)
    right_slots = slots_in_hold(now_ms, hold_ms, right_next_ms, right_interval_h)
    return {
        "direction": direction,
        "best_bps": best,
        "edge_long_left_bps": long_left,
        "edge_short_left_bps": short_left,
        "scored_left": score_l,
        "scored_right": score_r,
        "scored_left_payments": 1 if score_l else 0,
        "scored_right_payments": 1 if score_r else 0,
        "left_slots_in_hold": left_slots,
        "right_slots_in_hold": right_slots,
        "left_unscored_slots": max(0, left_slots - (1 if score_l else 0)),
        "right_unscored_slots": max(0, right_slots - (1 if score_r else 0)),
        "summed_future_settlements": False,
    }


def hindsight_sum(events: list[tuple[int, float]], start_ms: int, end_ms: int) -> float:
    """Sum of prints inside [start, end]. Reporting only. Not an entry signal."""
    return sum(rate for ts, rate in events if start_ms <= int(ts) <= end_ms)


def rolling_hindsight_best(
    left: list[tuple[int, float]],
    right: list[tuple[int, float]],
    window_ms: int,
) -> float:
    times = sorted({int(t) for t, _ in left} | {int(t) for t, _ in right})
    best = 0.0
    for ts in times:
        a = hindsight_sum(left, ts - window_ms, ts) * 10000.0
        b = hindsight_sum(right, ts - window_ms, ts) * 10000.0
        best = max(best, abs(b - a))
    return best
