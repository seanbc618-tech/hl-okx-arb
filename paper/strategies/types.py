"""Shared strategy plugin contract.

This is the only strategy interface in this repo. Do not add a second
protocol or a parallel order type.

A strategy sees a :class:`StrategyContext` and returns :class:`Intent`
values. An intent is not an order. The host risk wrapper and the paper
or backtest fill layer decide whether anything is simulated. Strategies
cannot submit live orders and cannot disable shared risk caps.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from typing import Protocol


@dataclass(frozen=True)
class Intent:
    """Intention only. ``type`` is ``market`` or ``limit``; neither is sent to an exchange."""

    venue: str
    symbol: str
    side: str  # buy or sell
    size: float  # base-asset size
    type: str
    reason: str


@dataclass
class BookView:
    venue: str
    symbol: str
    coin: str
    bid: float | None
    ask: float | None
    bid_size: float | None = None
    ask_size: float | None = None
    mark: float | None = None
    index: float | None = None
    ts_ms: int | None = None
    request_sent_ms: int | None = None
    # False when bid/ask are a candle close stand-in, not an executable book.
    executable: bool = False
    bids: tuple = ()
    asks: tuple = ()


@dataclass(frozen=True)
class VenueSettlement:
    """One venue's next already-printed settlement. Not a stack of future periods."""

    venue: str
    rate: float | None
    next_ms: int | None
    interval_hours: float | None
    interval_source: str = ""


@dataclass
class FundingView:
    """Rates the host is willing to treat as already known at ``now_ms``.

    ``okx_funding_time_ms`` is the settlement the ``okx_rate`` applies to
    (the next OKX settlement, not a stack of future periods).
    ``hl_funding_time_ms`` is the next HL hourly settlement.
    ``okx_interval_hours`` is 1, 2, 4, or 8 when the public schedule says so.

    ``settlements`` is the same idea for any venue: at most the next
    already-printed settlement on that venue. Locked HL+OKX plugins keep
    using the okx/hl fields and ignore ``settlements``.
    """

    coin: str
    okx_rate: float | None = None
    okx_interval_hours: float | None = None
    okx_funding_time_ms: int | None = None
    okx_interval_source: str = ""
    hl_hourly: float | None = None
    hl_funding_time_ms: int | None = None
    settlements: tuple = ()


@dataclass
class PositionView:
    venue: str
    symbol: str
    coin: str
    side: str  # long or short
    size: float
    entry_px: float | None = None
    opened_ms: int | None = None
    tag: str = ""


@dataclass
class StrategyContext:
    now_ms: int
    equity: float
    positions: list[PositionView] = field(default_factory=list)
    books: list[BookView] = field(default_factory=list)
    funding: list[FundingView] = field(default_factory=list)
    fx: float | None = None  # USDC-USDT mid when the host has one


class Strategy(Protocol):
    name: str

    def on_start(self, ctx: StrategyContext) -> None: ...

    def on_bar(self, ctx: StrategyContext) -> list[Intent]: ...

    def on_stop(self, ctx: StrategyContext) -> list[Intent]: ...
