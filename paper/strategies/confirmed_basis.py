"""Stricter candle entry for the same HL-OKX basis hedge.

The default ``hl_okx_basis`` plugin is unchanged. This one will not enter
on a single hourly close. The prior close and the current close both have
to be past the locked 32/40 bps gate, and they have to share a sign.
Stop, hold, taker, and slip are the parent's. Candle bid/ask are still
the close, not a book.
"""
from __future__ import annotations

from paper.config import entry_threshold_bps, stop_adverse_bps, converge_bps
from paper.strategies.context import book_for, coins_in, hedge_position
from paper.strategies.hl_okx_basis import HlOkxBasis, _clamp_hold, _mid_spread_bps
from paper.strategies.registry import register
from paper.strategies.types import Intent, StrategyContext


@register
class ConfirmedHlOkxBasis(HlOkxBasis):
    name = "confirmed_hl_okx_basis"
    summary = (
        "Same HL-OKX taker hedge as hl_okx_basis, but a candle entry needs "
        "two consecutive hourly closes past 32/40 bps with the same sign. "
        "Stop, 24h/48h hold, and taker-plus-slip costs are unchanged."
    )
    directional = False

    def __init__(self, cfg: dict) -> None:
        super().__init__(cfg)
        self._prev_spread: dict[str, float] = {}

    def on_start(self, ctx: StrategyContext) -> None:
        super().on_start(ctx)
        self._prev_spread.clear()

    def _candle(self, ctx: StrategyContext, coin: str) -> list[Intent]:
        okx = book_for(ctx, "okx", coin)
        hl = book_for(ctx, "hl", coin)
        if okx is None or hl is None or okx.bid is None or hl.bid is None:
            return []
        sp = _mid_spread_bps(float(okx.bid), float(hl.bid))
        if sp is None:
            return []
        prev = self._prev_spread.get(coin)
        intents = self._decide(ctx, coin, sp, prev)
        self._prev_spread[coin] = sp
        return intents

    def _confirmed(self, coin: str, sp: float, prev: float | None) -> bool:
        if prev is None:
            return False
        thr = entry_threshold_bps(self.cfg, coin)
        if abs(sp) < thr or abs(prev) < thr:
            return False
        return (sp < 0 and prev < 0) or (sp > 0 and prev > 0)

    def _decide(self, ctx: StrategyContext, coin: str, sp: float, prev: float | None) -> list[Intent]:
        held = hedge_position(ctx, coin)
        max_h, hard_h = _clamp_hold(self.cfg)
        if held:
            direction, size, opened = held
            opened_ms = self._opened.get(coin, opened if opened is not None else ctx.now_ms)
            entry = self._entry_spread.get(coin, sp)
            adverse = (sp - entry) if direction == "losh" else (entry - sp)
            stop = stop_adverse_bps(self.cfg, coin)
            tp = converge_bps(self.cfg, coin)
            age_h = (ctx.now_ms - int(opened_ms)) / 3_600_000.0
            reason = None
            if adverse >= stop:
                reason = "stop_adverse"
            elif abs(sp) <= tp:
                reason = "converged"
            elif age_h >= hard_h:
                reason = "hard_hold_cap"
            elif age_h >= max_h:
                reason = "max_hold_cap"
            if reason:
                self._entry_spread.pop(coin, None)
                self._opened.pop(coin, None)
                return self._close(coin, direction, size, f"{self.name}:{reason}")
            return []
        if not self._confirmed(coin, sp, prev):
            return []
        direction = "losh" if sp < 0 else "lhso"
        px = (float(book_for(ctx, "okx", coin).bid) + float(book_for(ctx, "hl", coin).bid)) / 2.0
        size = self._size(px)
        self._entry_spread[coin] = sp
        self._opened[coin] = ctx.now_ms
        return self._open(coin, direction, size, f"{self.name}:{direction}")

    def on_stop(self, ctx: StrategyContext) -> list[Intent]:
        intents: list[Intent] = []
        for coin in coins_in(ctx):
            held = hedge_position(ctx, coin)
            if not held:
                continue
            direction, size, _opened = held
            intents.extend(self._close(coin, direction, size, f"{self.name}:stop"))
        return intents
