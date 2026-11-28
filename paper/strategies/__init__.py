"""Pluggable paper/backtest strategies.

Contract (do not fork a second API):

- ``Strategy.name``
- ``on_start(ctx) -> None``
- ``on_bar(ctx) -> list[Intent]``
- ``on_stop(ctx) -> list[Intent]``

``Intent`` fields are venue, symbol, side, size, type, reason.
An intent is not an order.

``StrategyContext`` provides now_ms, equity, positions, books, funding, and fx.
"""
from paper.strategies.registry import (
    DEFAULT_STRATEGY,
    create_strategy,
    list_strategies,
    resolve_strategy_name,
)
from paper.strategies.types import Intent, Strategy, StrategyContext

__all__ = [
    "DEFAULT_STRATEGY",
    "Intent",
    "Strategy",
    "StrategyContext",
    "create_strategy",
    "list_strategies",
    "resolve_strategy_name",
]
