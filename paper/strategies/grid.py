"""Single-venue grid on public candles. Directional inventory, not arbitrage.

Fills in the backtest are candle closes with taker fees. No maker fee.
Shared leverage and circuits still apply.
"""
from __future__ import annotations

from paper.strategies.context import book_for, single_position, venue_symbol
from paper.strategies.registry import register
from paper.strategies.risk_limits import assert_shared_caps, per_venue_notional
from paper.strategies.types import Intent, StrategyContext


@register
class Grid:
    name = "grid"
    directional = True
    summary = (
        "Directional single-venue grid (default OKX BTC) on public candles. "
        "Not a hedge. Inventory can lose if price trends. Taker fees, no maker."
    )

    def __init__(self, cfg: dict) -> None:
        assert_shared_caps(cfg)
        self.cfg = cfg
        params = (cfg.get("strategy_params") or {}).get("grid") or {}
        self.venue = str(params.get("venue") or "okx")
        self.coin = str(params.get("symbol") or params.get("coin") or "BTC")
        self.step_bps = float(params.get("step_bps") or 100.0)
        self.max_rungs = int(params.get("max_rungs") or 3)
        if self.step_bps <= 0 or self.max_rungs <= 0:
            raise ValueError("grid step_bps and max_rungs must be positive")
        self.anchor: float | None = None
        self.params = params if isinstance(params, dict) else {}

    def on_start(self, ctx: StrategyContext) -> None:
        self.anchor = None

    def on_stop(self, ctx: StrategyContext) -> list[Intent]:
        pos = single_position(ctx, self.venue, self.coin)
        if not pos or pos.size <= 0:
            return []
        side = "sell" if pos.side == "long" else "buy"
        return [Intent(self.venue, pos.symbol, side, pos.size, "market", "grid:stop")]

    def on_bar(self, ctx: StrategyContext) -> list[Intent]:
        book = book_for(ctx, self.venue, self.coin)
        if book is None or book.bid is None:
            return []
        px = float(book.bid if book.ask is None else (book.bid + book.ask) / 2.0)
        if px <= 0:
            return []
        if self.anchor is None:
            self.anchor = px
            return []
        step = self.anchor * self.step_bps / 10000.0
        if step <= 0:
            return []
        desired = 0
        if px < self.anchor:
            desired = int((self.anchor - px) / step)
        desired = max(0, min(self.max_rungs, desired))
        rung_ntl = per_venue_notional(self.cfg, self.params) / self.max_rungs
        rung_size = rung_ntl / px
        pos = single_position(ctx, self.venue, self.coin)
        have = 0.0 if pos is None or pos.side != "long" else float(pos.size)
        have_rungs = int(round(have / rung_size)) if rung_size > 0 else 0
        symbol = venue_symbol(self.cfg, self.coin, self.venue)
        if desired > have_rungs:
            n = desired - have_rungs
            return [Intent(self.venue, symbol, "buy", n * rung_size, "market", "grid:buy_dip")]
        if desired < have_rungs and have > 0:
            n = have_rungs - desired
            return [Intent(self.venue, symbol, "sell", min(have, n * rung_size), "market", "grid:sell_rung")]
        return []
