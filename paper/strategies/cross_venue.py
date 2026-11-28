"""Same-underlying hedges on any two registered venues.

Both plugins return Intent only. The hurdle is that pair's public taker
fees plus the stated slip and extra buffers. The HL+OKX pair is refused
here so the locked 32/40 and 27 bps plugins stay the only path for it.

``cross_venue_basis`` enters when the USD-converted close spread clears
the hurdle. ``cross_venue_funding`` enters only when the next already-printed
settlement on each venue, inside the planned hold, clears that same hurdle.
Later settlements are not added up. Maker fees are not used.
"""
from __future__ import annotations

from paper.engine.universe import is_banned_from_cfg
from paper.strategies.registry import register
from paper.strategies.risk_limits import assert_shared_caps, per_venue_notional
from paper.strategies.types import Intent, StrategyContext, VenueSettlement
from paper.venues.clock import edge_from_projected
from paper.venues.costs import pair_cost
from paper.venues.registry import get_venue, is_locked_hl_okx

_HOUR_MS = 3_600_000


def _params(cfg: dict, name: str) -> dict:
    raw = (cfg.get("strategy_params") or {}).get(name) or {}
    return raw if isinstance(raw, dict) else {}


def _book(ctx: StrategyContext, venue: str, coin: str):
    for book in ctx.books:
        if book.venue == venue and book.coin == coin:
            return book
    return None


def _mid(book) -> float | None:
    if book is None:
        return None
    if book.bid is not None and book.ask is not None:
        return (float(book.bid) + float(book.ask)) / 2.0
    if book.bid is not None:
        return float(book.bid)
    if book.ask is not None:
        return float(book.ask)
    return None


def _settlement(ctx: StrategyContext, coin: str, venue: str) -> VenueSettlement | None:
    for row in ctx.funding:
        if row.coin != coin:
            continue
        for item in row.settlements or ():
            if getattr(item, "venue", None) == venue:
                return item
    return None


def _pair_pos(ctx: StrategyContext, left: str, right: str, coin: str):
    longs = {}
    shorts = {}
    opened = None
    size = None
    for pos in ctx.positions:
        if pos.coin != coin or pos.size <= 0:
            continue
        if pos.venue not in (left, right):
            continue
        if pos.side == "long":
            longs[pos.venue] = pos
        elif pos.side == "short":
            shorts[pos.venue] = pos
        if pos.opened_ms is not None:
            opened = pos.opened_ms if opened is None else min(opened, pos.opened_ms)
        size = pos.size if size is None else min(size, pos.size)
    if left in longs and right in shorts:
        return "long_left", float(size or 0.0), opened
    if left in shorts and right in longs:
        return "short_left", float(size or 0.0), opened
    return None


class _CrossBase:
    name = "cross_venue_basis"
    directional = False
    summary = ""

    def __init__(self, cfg: dict) -> None:
        assert_shared_caps(cfg)
        self.cfg = cfg
        self.params = _params(cfg, self.name)
        self.left = str(self.params.get("left") or "").lower()
        self.right = str(self.params.get("right") or "").lower()
        self.coin = str(self.params.get("coin") or "BTC").upper()
        hold_h = float(self.params.get("planned_hold_hours") or 24)
        self.hold_ms = int(min(hold_h, 24.0) * _HOUR_MS)
        self._entry_spread: dict[str, float] = {}
        self._exit_after: dict[str, int] = {}
        self._left_symbol = ""
        self._right_symbol = ""
        self.last_diagnostics: dict = {}
        self.cost: dict | None = None
        self._ready = False
        if self.left and self.right and not is_locked_hl_okx(self.left, self.right):
            self.cost = pair_cost(
                get_venue(self.left),
                get_venue(self.right),
                slip_bps_per_leg=self.params.get("slip_bps_per_leg"),
                extra_buffer_bps=self.params.get("extra_buffer_bps"),
            )
            self._ready = True

    def on_start(self, ctx: StrategyContext) -> None:
        self._entry_spread.clear()
        self._exit_after.clear()
        self.last_diagnostics = {}

    def on_stop(self, ctx: StrategyContext) -> list[Intent]:
        if not self._ready:
            return []
        held = _pair_pos(ctx, self.left, self.right, self.coin)
        if not held:
            return []
        self._remember_symbols(ctx)
        direction, size, _ = held
        return self._close(direction, size, f"{self.name}:stop")

    def _remember_symbols(self, ctx: StrategyContext, left_book=None, right_book=None) -> None:
        if left_book is not None:
            self._left_symbol = left_book.symbol
        if right_book is not None:
            self._right_symbol = right_book.symbol
        for pos in ctx.positions:
            if pos.venue == self.left and pos.symbol:
                self._left_symbol = pos.symbol
            if pos.venue == self.right and pos.symbol:
                self._right_symbol = pos.symbol

    def on_bar(self, ctx: StrategyContext) -> list[Intent]:
        if not self._ready or self.cost is None:
            self.last_diagnostics = {
                "enter": False,
                "reason": "locked_hl_okx_pair" if is_locked_hl_okx(self.left, self.right) else "venue_not_configured",
            }
            return []
        if is_banned_from_cfg(self.coin, self.cfg):
            self.last_diagnostics = {"enter": False, "reason": "blacklist"}
            return []
        left_book = _book(ctx, self.left, self.coin)
        right_book = _book(ctx, self.right, self.coin)
        if left_book is None or right_book is None:
            self.last_diagnostics = {"enter": False, "reason": "missing_book"}
            return []
        if is_banned_from_cfg(left_book.symbol, self.cfg) or is_banned_from_cfg(right_book.symbol, self.cfg):
            self.last_diagnostics = {"enter": False, "reason": "blacklist"}
            return []
        decision = self._decision(ctx, left_book, right_book)
        self.last_diagnostics = decision
        self._remember_symbols(ctx, left_book, right_book)
        held = _pair_pos(ctx, self.left, self.right, self.coin)
        if held:
            return self._manage(ctx, held, decision)
        if decision.get("enter"):
            return self._open(ctx, decision, left_book, right_book)
        return []

    def _decision(self, ctx, left_book, right_book) -> dict:
        raise NotImplementedError

    def _open(self, ctx, decision, left_book, right_book) -> list[Intent]:
        left_px = _mid(left_book)
        right_px = _mid(right_book)
        if left_px is None or right_px is None or left_px <= 0 or right_px <= 0:
            return []
        cap = per_venue_notional(self.cfg, self.params)
        size = cap / max(left_px, right_px)
        if size <= 0:
            return []
        direction = str(decision["direction"])
        self._entry_spread[self.coin] = float(decision.get("spread_bps") or 0.0)
        exit_after = decision.get("exit_after_ms")
        if exit_after is not None:
            self._exit_after[self.coin] = int(exit_after)
        return self._legs(direction, size, f"{self.name}:{direction}")

    def _manage(self, ctx, held, decision) -> list[Intent]:
        direction, size, opened = held
        if opened is None or int(opened) >= int(ctx.now_ms):
            return []
        reason = self._exit_reason(ctx, direction, opened, decision)
        if not reason:
            return []
        self._entry_spread.pop(self.coin, None)
        self._exit_after.pop(self.coin, None)
        return self._close(direction, size, f"{self.name}:{reason}")

    def _exit_reason(self, ctx, direction, opened, decision) -> str:
        if int(ctx.now_ms) - int(opened) >= self.hold_ms:
            return "max_hold"
        return ""

    def _legs(self, direction: str, size: float, reason: str) -> list[Intent]:
        if not self._left_symbol or not self._right_symbol:
            return []
        if direction == "long_left":
            sides = ("buy", "sell")
        else:
            sides = ("sell", "buy")
        return [
            Intent(self.left, self._left_symbol, sides[0], size, "market", reason),
            Intent(self.right, self._right_symbol, sides[1], size, "market", reason),
        ]

    def _close(self, direction: str, size: float, reason: str) -> list[Intent]:
        opposite = "short_left" if direction == "long_left" else "long_left"
        return self._legs(opposite, size, reason)


@register
class CrossVenueBasis(_CrossBase):
    name = "cross_venue_basis"
    summary = (
        "Delta-neutral close-to-close basis on two venues. "
        "Entry hurdle is that pair's taker round trip plus 1 bp slip per leg plus 2 bp extra. "
        "Hourly closes are not books. HL+OKX stays on hl_okx_basis."
    )

    def _decision(self, ctx, left_book, right_book) -> dict:
        left_px = _mid(left_book)
        right_px = _mid(right_book)
        cost = self.cost or {}
        hurdle = float(cost.get("entry_hurdle_bps") or 0.0)
        if left_px is None or right_px is None or left_px <= 0 or right_px <= 0:
            return {"enter": False, "reason": "missing_price", "hurdle_bps": hurdle}
        mid = (left_px + right_px) / 2.0
        spread = (left_px - right_px) / mid * 10000.0 if mid else 0.0
        if spread >= hurdle:
            direction = "short_left"
        elif spread <= -hurdle:
            direction = "long_left"
        else:
            direction = ""
        return {
            "enter": bool(direction),
            "direction": direction or "flat",
            "spread_bps": spread,
            "hurdle_bps": hurdle,
            "all_in_cost_bps": cost.get("all_in_cost_bps"),
            "formula": cost.get("formula"),
            "maker_not_used": True,
            "executable_book": False,
        }

    def _exit_reason(self, ctx, direction, opened, decision) -> str:
        timed = super()._exit_reason(ctx, direction, opened, decision)
        if timed:
            return timed
        spread = decision.get("spread_bps")
        if spread is None:
            return ""
        spread = float(spread)
        extra = float((self.cost or {}).get("extra_buffer_bps") or 0.0)
        all_in = float((self.cost or {}).get("all_in_cost_bps") or 0.0)
        entry = self._entry_spread.get(self.coin)
        if abs(spread) <= extra:
            return "converged"
        if entry is None:
            return ""
        if direction == "long_left" and spread <= entry - all_in:
            return "adverse_spread"
        if direction == "short_left" and spread >= entry + all_in:
            return "adverse_spread"
        return ""


@register
class CrossVenueFunding(_CrossBase):
    name = "cross_venue_funding"
    summary = (
        "Delta-neutral funding hedge. Scores only the next already-printed settlement "
        "on each venue inside a 24h hold. Does not sum later settlements or a hindsight 24h window. "
        "HL+OKX stays on funding_carry at 27 bps."
    )

    def _decision(self, ctx, left_book, right_book) -> dict:
        cost = self.cost or {}
        hurdle = float(cost.get("entry_hurdle_bps") or 0.0)
        left_s = _settlement(ctx, self.coin, self.left)
        right_s = _settlement(ctx, self.coin, self.right)
        edge = edge_from_projected(
            now_ms=ctx.now_ms,
            hold_ms=self.hold_ms,
            left_rate=None if left_s is None else left_s.rate,
            left_next_ms=None if left_s is None else left_s.next_ms,
            left_interval_h=None if left_s is None else left_s.interval_hours,
            right_rate=None if right_s is None else right_s.rate,
            right_next_ms=None if right_s is None else right_s.next_ms,
            right_interval_h=None if right_s is None else right_s.interval_hours,
        )
        left_px = _mid(left_book)
        right_px = _mid(right_book)
        spread = None
        if left_px and right_px and left_px > 0 and right_px > 0:
            mid = (left_px + right_px) / 2.0
            spread = (left_px - right_px) / mid * 10000.0
        best = float(edge["best_bps"])
        known = (
            left_s is not None
            and right_s is not None
            and left_s.rate is not None
            and right_s.rate is not None
            and left_s.interval_hours is not None
            and right_s.interval_hours is not None
        )
        enter = (
            known
            and best > 0
            and best + 1e-12 >= hurdle
            and (edge["scored_left"] or edge["scored_right"])
        )
        exit_after = None
        if enter:
            times = []
            if edge["scored_left"] and left_s and left_s.next_ms is not None:
                times.append(int(left_s.next_ms))
            if edge["scored_right"] and right_s and right_s.next_ms is not None:
                times.append(int(right_s.next_ms))
            if times:
                exit_after = max(times)
        return {
            "enter": enter,
            "direction": edge["direction"],
            "best_bps": best,
            "spread_bps": spread,
            "hurdle_bps": hurdle,
            "all_in_cost_bps": cost.get("all_in_cost_bps"),
            "formula": cost.get("formula"),
            "maker_not_used": True,
            "funding_known": known,
            "summed_future_settlements": False,
            "exit_after_ms": exit_after,
            **{k: edge[k] for k in edge if k not in ("direction", "best_bps")},
        }

    def _exit_reason(self, ctx, direction, opened, decision) -> str:
        timed = super()._exit_reason(ctx, direction, opened, decision)
        if timed:
            return timed
        exit_after = self._exit_after.get(self.coin)
        if exit_after is not None and int(ctx.now_ms) > int(exit_after):
            return "scored_settlement_passed"
        return ""
