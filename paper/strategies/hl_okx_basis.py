"""Default plugin: same-underlying HL-OKX taker basis. Entry stays 32/40 bps.

Hold is the shared 24h max and 48h hard cap. Candle backtests use the hourly
close mid and still refuse to enter below that threshold. Executable books
go through the existing ``evaluate_entry`` / ``evaluate_exit`` rules.
"""
from __future__ import annotations

from paper.config import entry_threshold_bps, stop_adverse_bps, converge_bps
from paper.engine.books import Book, Level
from paper.engine.signals import Snapshot, evaluate_entry, evaluate_exit
from paper.strategies.context import book_for, coins_in, funding_for, hedge_position, venue_symbol
from paper.strategies.registry import register
from paper.strategies.risk_limits import (
    LOCKED_HARD_HOLD_H,
    LOCKED_MAX_HOLD_H,
    assert_shared_caps,
    per_venue_notional,
)
from paper.strategies.types import Intent, StrategyContext


def _clamp_hold(cfg: dict) -> tuple[float, float]:
    risk = cfg["risk"]
    max_h = min(float(risk["max_hold_hours"]), LOCKED_MAX_HOLD_H)
    hard_h = min(float(risk["hard_hold_hours"]), LOCKED_HARD_HOLD_H)
    return max_h, hard_h


def _mid_spread_bps(okx: float, hl: float) -> float | None:
    mid = (okx + hl) / 2.0
    if mid == 0:
        return None
    return (okx - hl) / mid * 10000.0


def _snapshot(ctx: StrategyContext, cfg: dict, coin: str) -> Snapshot | None:
    okx = book_for(ctx, "okx", coin)
    hl = book_for(ctx, "hl", coin)
    fund = funding_for(ctx, coin)
    if okx is None or hl is None or not okx.executable or not hl.executable:
        return None
    if not okx.bids or not okx.asks or not hl.bids or not hl.asks:
        return None
    if okx.bid is None or okx.ask is None or hl.bid is None or hl.ask is None:
        return None
    okx_book = Book(
        [Level(px, sz) for px, sz in okx.bids],
        [Level(px, sz) for px, sz in okx.asks],
        ts_ms=okx.ts_ms,
        request_sent_ms=okx.request_sent_ms,
    )
    hl_book = Book(
        [Level(px, sz) for px, sz in hl.bids],
        [Level(px, sz) for px, sz in hl.asks],
        ts_ms=hl.ts_ms,
        request_sent_ms=hl.request_sent_ms,
    )
    return Snapshot(
        coin=coin,
        ts_ms=ctx.now_ms,
        okx_bid=float(okx.bid),
        okx_ask=float(okx.ask),
        okx_mid=(float(okx.bid) + float(okx.ask)) / 2.0,
        okx_index=okx.index,
        okx_mark=okx.mark,
        hl_bid=float(hl.bid),
        hl_ask=float(hl.ask),
        hl_mid=(float(hl.bid) + float(hl.ask)) / 2.0,
        hl_oracle=hl.index,
        hl_mark=hl.mark,
        okx_book=okx_book,
        hl_book=hl_book,
        okx_funding_rate=None if fund is None else fund.okx_rate,
        okx_funding_time_ms=None if fund is None else fund.okx_funding_time_ms,
        okx_interval_hours=None if fund is None else fund.okx_interval_hours,
        hl_funding_hourly=None if fund is None else fund.hl_hourly,
        usdc_usdt_mid=ctx.fx,
        source="strategy",
    )


@register
class HlOkxBasis:
    name = "hl_okx_basis"
    summary = (
        "Same-underlying OKX USDT vs HL USDC perpetual hedge. "
        "Coin-equal, taker, 32 bps majors / 40 bps alts, 24h hold / 48h hard cap."
    )
    directional = False

    def __init__(self, cfg: dict) -> None:
        assert_shared_caps(cfg)
        self.cfg = cfg
        self._entry_spread: dict[str, float] = {}
        self._entry_exec: dict[str, float] = {}
        self._opened: dict[str, int] = {}

    def on_start(self, ctx: StrategyContext) -> None:
        self._entry_spread.clear()
        self._entry_exec.clear()
        self._opened.clear()

    def on_stop(self, ctx: StrategyContext) -> list[Intent]:
        intents: list[Intent] = []
        for coin in coins_in(ctx):
            held = hedge_position(ctx, coin)
            if not held:
                continue
            direction, size, _opened = held
            intents.extend(self._close(coin, direction, size, "hl_okx_basis:stop"))
        return intents

    def on_bar(self, ctx: StrategyContext) -> list[Intent]:
        intents: list[Intent] = []
        for coin in coins_in(ctx):
            snap = _snapshot(ctx, self.cfg, coin)
            if snap is not None:
                intents.extend(self._executable(ctx, coin, snap))
            else:
                intents.extend(self._candle(ctx, coin))
        return intents

    def _size(self, px: float) -> float:
        if px <= 0:
            return 0.0
        return per_venue_notional(self.cfg) / px

    def _open(self, coin: str, direction: str, size: float, reason: str) -> list[Intent]:
        if size <= 0:
            return []
        okx_s = venue_symbol(self.cfg, coin, "okx")
        hl_s = venue_symbol(self.cfg, coin, "hl")
        if direction == "losh":
            legs = (("okx", okx_s, "buy"), ("hl", hl_s, "sell"))
        else:
            legs = (("okx", okx_s, "sell"), ("hl", hl_s, "buy"))
        return [Intent(venue, symbol, side, size, "market", reason) for venue, symbol, side in legs]

    def _close(self, coin: str, direction: str, size: float, reason: str) -> list[Intent]:
        if size <= 0:
            return []
        okx_s = venue_symbol(self.cfg, coin, "okx")
        hl_s = venue_symbol(self.cfg, coin, "hl")
        if direction == "losh":
            legs = (("okx", okx_s, "sell"), ("hl", hl_s, "buy"))
        else:
            legs = (("okx", okx_s, "buy"), ("hl", hl_s, "sell"))
        return [Intent(venue, symbol, side, size, "market", reason) for venue, symbol, side in legs]

    def _executable(self, ctx: StrategyContext, coin: str, snap: Snapshot) -> list[Intent]:
        held = hedge_position(ctx, coin)
        if held:
            direction, size, opened = held
            opened_ms = opened if opened is not None else self._opened.get(coin, ctx.now_ms)
            entry_exec = self._entry_exec.get(coin, 0.0)
            dec = evaluate_exit(
                snap,
                self.cfg,
                {"direction": direction, "entry_exec_bps": entry_exec, "opened_ms": opened_ms},
                ctx.now_ms,
            )
            # evaluate_exit reads cfg hold hours. Also force the locked 24/48 ceiling.
            max_h, hard_h = _clamp_hold(self.cfg)
            age_h = (ctx.now_ms - int(opened_ms)) / 3_600_000.0
            if dec.action == "exit" or age_h >= hard_h or age_h >= max_h:
                reason = dec.reason if dec.action == "exit" else ("hard_hold_cap" if age_h >= hard_h else "max_hold_cap")
                self._entry_exec.pop(coin, None)
                self._opened.pop(coin, None)
                return self._close(coin, direction, size, f"hl_okx_basis:{reason}")
            return []
        dec = evaluate_entry(snap, self.cfg, now_ms=ctx.now_ms)
        if dec.action not in ("enter_losh", "enter_lhso"):
            return []
        direction = "losh" if dec.action == "enter_losh" else "lhso"
        px = snap.okx_mid or snap.hl_mid
        size = self._size(px or 0.0)
        self._entry_exec[coin] = float(dec.details.get("exec_losh_bps" if direction == "losh" else "exec_lhso_bps") or 0.0)
        self._opened[coin] = ctx.now_ms
        return self._open(coin, direction, size, f"hl_okx_basis:{direction}")

    def _candle(self, ctx: StrategyContext, coin: str) -> list[Intent]:
        okx = book_for(ctx, "okx", coin)
        hl = book_for(ctx, "hl", coin)
        if okx is None or hl is None or okx.bid is None or hl.bid is None:
            return []
        # Candle stand-in stores the close on both bid and ask.
        sp = _mid_spread_bps(float(okx.bid), float(hl.bid))
        if sp is None:
            return []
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
                return self._close(coin, direction, size, f"hl_okx_basis:{reason}")
            return []
        thr = entry_threshold_bps(self.cfg, coin)
        if abs(sp) < thr:
            return []
        direction = "losh" if sp < 0 else "lhso"
        px = (float(okx.bid) + float(hl.bid)) / 2.0
        size = self._size(px)
        self._entry_spread[coin] = sp
        self._opened[coin] = ctx.now_ms
        return self._open(coin, direction, size, f"hl_okx_basis:{direction}")
