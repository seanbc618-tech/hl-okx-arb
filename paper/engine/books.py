"""Order-book helpers: depth within X bps, taker walk."""
from __future__ import annotations

from dataclasses import dataclass


@dataclass
class Level:
    px: float
    sz_base: float


@dataclass
class Book:
    bids: list[Level]
    asks: list[Level]
    ts_ms: int | None = None
    # Local time the HTTP request for this book was issued (not exchange ts).
    # Quote freshness uses this so RTT is not double-counted as staleness.
    request_sent_ms: int | None = None
    rtt_ms: float | None = None

    @property
    def bid(self) -> float | None:
        return self.bids[0].px if self.bids else None

    @property
    def ask(self) -> float | None:
        return self.asks[0].px if self.asks else None

    @property
    def mid(self) -> float | None:
        if self.bid is None or self.ask is None:
            return None
        return (self.bid + self.ask) / 2.0


def depth_within_bps(levels: list[Level], mid: float, bps: float, side: str) -> float:
    """Cumulative notional of levels within `bps` of mid.

    side='bid' uses mid-px; side='ask' uses px-mid.
    If all returned levels stay inside the band, return their full sum
    (a lower bound on in-band depth).
    """
    if not levels or mid <= 0:
        return 0.0
    band = bps / 10000.0
    total = 0.0
    for lv in levels:
        move = (mid - lv.px) / mid if side == "bid" else (lv.px - mid) / mid
        if move < -1e-12:
            # crossed / inverted; still count at this price
            move = 0.0
        if move <= band + 1e-12:
            total += lv.px * lv.sz_base
        else:
            return total
    return total


def taker_walk(levels: list[Level], qty_base: float, min_slip_bps: float, mid: float) -> dict:
    """Walk the book to buy (asks) or sell (bids) qty_base. VWAP fill."""
    if qty_base <= 0 or not levels:
        return {"ok": False, "reason": "empty_book_or_qty", "filled_qty": 0.0}
    remain = qty_base
    notional = 0.0
    filled = 0.0
    worst = None
    for lv in levels:
        take = min(remain, lv.sz_base)
        notional += take * lv.px
        filled += take
        worst = lv.px
        remain -= take
        if remain <= 1e-16:
            break
    if remain > 1e-12:
        return {"ok": False, "reason": "insufficient_depth", "filled_qty": filled, "vwap": notional / filled if filled else None}
    vwap = notional / filled
    # Enforce a minimum slip vs mid (never assume zero friction).
    if mid and mid > 0:
        raw_slip = abs(vwap - mid) / mid * 10000.0
        if raw_slip < min_slip_bps:
            # worsen vwap away from mid
            sign = 1.0 if vwap >= mid else -1.0
            # if vwap == mid, use direction inferred from first level vs mid
            if abs(vwap - mid) < 1e-18:
                sign = 1.0 if levels[0].px >= mid else -1.0
            vwap = mid * (1.0 + sign * min_slip_bps / 10000.0)
    return {"ok": True, "filled_qty": filled, "vwap": vwap, "worst_px": worst, "notional": abs(vwap * filled)}
