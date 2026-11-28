"""Major-coin moving-average / channel breakout. New module. Directional.

This is not copied from any other tree. It is a long/short channel on
public hourly closes of one venue (default OKX BTC). Not arbitrage.
Shared leverage and circuits still apply. No maker fee.
"""
from __future__ import annotations

from paper.strategies.context import book_for, single_position, venue_symbol
from paper.strategies.registry import register
from paper.strategies.risk_limits import assert_shared_caps, per_venue_notional
from paper.strategies.types import Intent, StrategyContext


@register
class MaTrend:
    name = "ma_trend"
    directional = True
    summary = (
        "Directional MA/channel breakout on one venue (default OKX BTC). "
        "Not a hedge and not related to any other trend program. Taker fees, no maker."
    )

    def __init__(self, cfg: dict) -> None:
        assert_shared_caps(cfg)
        self.cfg = cfg
        params = (cfg.get("strategy_params") or {}).get("ma_trend") or {}
        self.venue = str(params.get("venue") or "okx")
        self.coin = str(params.get("symbol") or params.get("coin") or "BTC")
        self.channel_bars = int(params.get("channel_bars") or 24)
        self.ma_bars = int(params.get("ma_bars") or 24)
        if self.channel_bars < 2 or self.ma_bars < 2:
            raise ValueError("ma_trend lookbacks must be at least 2")
        self.closes: list[float] = []
        self.params = params if isinstance(params, dict) else {}

    def on_start(self, ctx: StrategyContext) -> None:
        self.closes = []

    def on_stop(self, ctx: StrategyContext) -> list[Intent]:
        pos = single_position(ctx, self.venue, self.coin)
        if not pos or pos.size <= 0:
            return []
        side = "sell" if pos.side == "long" else "buy"
        return [Intent(self.venue, pos.symbol, side, pos.size, "market", "ma_trend:stop")]

    def on_bar(self, ctx: StrategyContext) -> list[Intent]:
        book = book_for(ctx, self.venue, self.coin)
        if book is None or book.bid is None:
            return []
        px = float(book.bid if book.ask is None else (book.bid + book.ask) / 2.0)
        if px <= 0:
            return []
        # Decide with prior closes only, then record this close.
        prior = list(self.closes)
        self.closes.append(px)
        if len(prior) < max(self.channel_bars, self.ma_bars):
            return []
        window = prior[-self.channel_bars :]
        hi = max(window)
        lo = min(window)
        ma = sum(prior[-self.ma_bars :]) / self.ma_bars
        pos = single_position(ctx, self.venue, self.coin)
        symbol = venue_symbol(self.cfg, self.coin, self.venue)
        ntl = per_venue_notional(self.cfg, self.params)
        size = ntl / px
        if pos is None:
            if px > hi:
                return [Intent(self.venue, symbol, "buy", size, "market", "ma_trend:breakout_long")]
            if px < lo:
                return [Intent(self.venue, symbol, "sell", size, "market", "ma_trend:breakout_short")]
            return []
        if pos.side == "long" and px < ma:
            return [Intent(self.venue, symbol, "sell", pos.size, "market", "ma_trend:exit_long")]
        if pos.side == "short" and px > ma:
            return [Intent(self.venue, symbol, "buy", pos.size, "market", "ma_trend:exit_short")]
        return []
