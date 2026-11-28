"""Simulated taker execution, one-leg rules, no live orders."""
from __future__ import annotations

from dataclasses import dataclass
from typing import Callable

from paper.config import symbol_spec
from paper.engine.books import Book, taker_walk
from paper.engine.signals import Snapshot


@dataclass
class LegFill:
    venue: str
    side: str  # buy/sell
    qty: float
    px: float
    fee_bps: float
    fee: float
    ok: bool
    reason: str = ""


@dataclass
class HedgeResult:
    ok: bool
    okx: LegFill | None
    hl: LegFill | None
    residual: bool
    flattened_first: bool
    reason: str
    events: list[dict]


class ExecutionSim:
    def __init__(self, cfg: dict, fail_second_leg: bool = False, second_leg_delay_ms: int = 0) -> None:
        self.cfg = cfg
        self.fail_second_leg = fail_second_leg
        self.second_leg_delay_ms = second_leg_delay_ms

    def _fee_bps(self, venue: str) -> float:
        if venue == "okx":
            return float(self.cfg["fees"]["okx_taker_bps"])
        return float(self.cfg["fees"]["hl_taker_bps"])

    def _fill(self, venue: str, book: Book, is_buy: bool, qty: float, mid: float) -> LegFill:
        levels = book.asks if is_buy else book.bids
        min_slip = float(self.cfg["fees"]["min_slip_bps_per_leg"])
        w = taker_walk(levels, qty, min_slip, mid)
        fee_bps = self._fee_bps(venue)
        if not w["ok"]:
            return LegFill(venue, "buy" if is_buy else "sell", w.get("filled_qty") or 0.0, 0.0, fee_bps, 0.0, False, w.get("reason") or "fail")
        px = float(w["vwap"])
        notional = abs(px * qty)
        fee = notional * fee_bps / 10000.0
        return LegFill(venue, "buy" if is_buy else "sell", qty, px, fee_bps, fee, True)

    def open_hedge(
        self,
        snap: Snapshot,
        direction: str,
        qty: float,
        first_venue: str | None = None,
    ) -> HedgeResult:
        """direction losh: long OKX short HL; lhso: long HL short OKX.

        Thinner book first (by top-of-book notional of the taken side).
        """
        events: list[dict] = []
        # taken sides
        if direction == "losh":
            okx_buy, hl_buy = True, False
        elif direction == "lhso":
            okx_buy, hl_buy = False, True
        else:
            return HedgeResult(False, None, None, False, False, "bad_direction", events)

        okx_side_lvls = snap.okx_book.asks if okx_buy else snap.okx_book.bids
        hl_side_lvls = snap.hl_book.asks if hl_buy else snap.hl_book.bids
        okx_top = (okx_side_lvls[0].px * okx_side_lvls[0].sz_base) if okx_side_lvls else 0.0
        hl_top = (hl_side_lvls[0].px * hl_side_lvls[0].sz_base) if hl_side_lvls else 0.0
        if first_venue is None:
            first = "hl" if hl_top <= okx_top else "okx"
        else:
            first = first_venue
        second = "okx" if first == "hl" else "hl"
        events.append({"type": "order_sequence", "first": first, "second": second, "okx_top": okx_top, "hl_top": hl_top})

        def fill_venue(v: str) -> LegFill:
            if v == "okx":
                return self._fill("okx", snap.okx_book, okx_buy, qty, snap.okx_mid)
            return self._fill("hl", snap.hl_book, hl_buy, qty, snap.hl_mid)

        first_fill = fill_venue(first)
        events.append({"type": "leg_fill", "leg": "first", **first_fill.__dict__})
        if not first_fill.ok:
            return HedgeResult(False, first_fill if first == "okx" else None, first_fill if first == "hl" else None, False, False, "first_leg_failed", events)

        # second leg deadline rules are timing constraints; in the simulator we
        # either fill immediately (delay logged) or fail and flatten.
        delay = self.second_leg_delay_ms
        send_dl = int(self.cfg["risk"]["second_leg_send_deadline_ms"])
        fill_dl = int(self.cfg["risk"]["second_leg_fill_deadline_ms"])
        if delay > send_dl:
            # too late to even send — flatten first
            flat = self._flatten_one(snap, first, first_fill)
            events.append({"type": "flatten_first_send_timeout", "delay_ms": delay, "limit_ms": send_dl})
            events.append({"type": "flatten_fill", **flat.__dict__})
            okx_f = first_fill if first == "okx" else None
            hl_f = first_fill if first == "hl" else None
            return HedgeResult(False, okx_f, hl_f, True, True, "second_leg_send_timeout_flattened", events)

        if self.fail_second_leg or delay > fill_dl:
            flat = self._flatten_one(snap, first, first_fill)
            events.append({"type": "flatten_first_fill_timeout_or_fail", "delay_ms": delay, "limit_ms": fill_dl, "forced_fail": self.fail_second_leg})
            events.append({"type": "flatten_fill", **flat.__dict__})
            okx_f = first_fill if first == "okx" else None
            hl_f = first_fill if first == "hl" else None
            return HedgeResult(False, okx_f, hl_f, True, True, "second_leg_failed_flattened", events)

        second_fill = fill_venue(second)
        events.append({"type": "leg_fill", "leg": "second", **second_fill.__dict__})
        if not second_fill.ok:
            flat = self._flatten_one(snap, first, first_fill)
            events.append({"type": "flatten_fill", **flat.__dict__})
            okx_f = first_fill if first == "okx" else second_fill
            hl_f = first_fill if first == "hl" else second_fill
            return HedgeResult(False, okx_f if first == "okx" else None, hl_f if first == "hl" else None, True, True, "second_leg_unfilled_flattened", events)

        okx_f = first_fill if first == "okx" else second_fill
        hl_f = first_fill if first == "hl" else second_fill
        return HedgeResult(True, okx_f, hl_f, False, False, "hedged", events)

    def _flatten_one(self, snap: Snapshot, venue: str, fill: LegFill) -> LegFill:
        # close by taking the opposite side
        is_buy = fill.side != "buy"  # opposite
        mid = snap.okx_mid if venue == "okx" else snap.hl_mid
        book = snap.okx_book if venue == "okx" else snap.hl_book
        return self._fill(venue, book, is_buy, fill.qty, mid)

    def close_hedge(self, snap: Snapshot, direction: str, qty: float) -> HedgeResult:
        # invert direction
        inv = "lhso" if direction == "losh" else "losh"
        return self.open_hedge(snap, inv, qty)
