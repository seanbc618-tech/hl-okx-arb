"""Funding-carry plugins.

Both score only the next OKX settlement and the next HL hour. Later
settlements inside the hold are not locked income, and the HL hourly rate
is not multiplied by 8.

``funding_carry`` exits on the shared 24h / 48h clock.
``patient_funding_carry`` may stay delta-neutral until a 30-day review.
Shared leverage and circuits are unchanged and can flatten it earlier.
"""
from __future__ import annotations

from paper.strategies.context import book_for, coins_in, funding_for, hedge_position, venue_symbol
from paper.strategies.funding_math import carry_decision, known_edge_bps, snap_okx_interval_hours
from paper.strategies.registry import register
from paper.strategies.risk_limits import (
    LOCKED_HARD_HOLD_H,
    LOCKED_MAX_HOLD_H,
    assert_shared_caps,
    per_venue_notional,
    round_trip_hurdle_bps,
)
from paper.strategies.types import Intent, StrategyContext

_MS_HOUR = 3_600_000
_MS_DAY = 86_400_000


def _params(cfg: dict, name: str) -> dict:
    root = cfg.get("strategy_params") or {}
    raw = root.get(name) or {}
    return raw if isinstance(raw, dict) else {}


def _price(ctx: StrategyContext, coin: str) -> float | None:
    okx = book_for(ctx, "okx", coin)
    hl = book_for(ctx, "hl", coin)
    vals = []
    for book in (okx, hl):
        if book is None:
            continue
        if book.bid is not None and book.ask is not None:
            vals.append((float(book.bid) + float(book.ask)) / 2.0)
        elif book.bid is not None:
            vals.append(float(book.bid))
    if not vals:
        return None
    return sum(vals) / len(vals)


class _CarryBase:
    name = "funding_carry"
    directional = False
    summary = ""

    def __init__(self, cfg: dict) -> None:
        assert_shared_caps(cfg)
        self.cfg = cfg
        self.params = _params(cfg, self.name)
        self.hurdle_bps = round_trip_hurdle_bps(cfg, self.params)
        self._opened: dict[str, int] = {}
        self._dir: dict[str, str] = {}
        self.last_diagnostics: dict = {}

    def on_start(self, ctx: StrategyContext) -> None:
        self._opened.clear()
        self._dir.clear()
        self.last_diagnostics = {}

    def hold_ms(self) -> int:
        raise NotImplementedError

    def review_due(self, now_ms: int, opened_ms: int) -> bool:
        raise NotImplementedError

    def on_stop(self, ctx: StrategyContext) -> list[Intent]:
        out: list[Intent] = []
        for coin in coins_in(ctx):
            held = hedge_position(ctx, coin)
            if not held:
                continue
            direction, size, _ = held
            out.extend(self._close(coin, direction, size, f"{self.name}:stop"))
        return out

    def on_bar(self, ctx: StrategyContext) -> list[Intent]:
        intents: list[Intent] = []
        diags = []
        for coin in coins_in(ctx):
            decision = self._decision(ctx, coin)
            diags.append({"coin": coin, **decision})
            held = hedge_position(ctx, coin)
            if held:
                intents.extend(self._manage(ctx, coin, held, decision))
            elif decision.get("enter"):
                intents.extend(self._try_open(ctx, coin, decision))
        self.last_diagnostics = {"coins": diags, "hl_hourly_times_8_used": False}
        return intents

    def _decision(self, ctx: StrategyContext, coin: str) -> dict:
        fund = funding_for(ctx, coin)
        interval = None if fund is None else snap_okx_interval_hours(fund.okx_interval_hours)
        edge = known_edge_bps(
            now_ms=ctx.now_ms,
            hold_ms=self.hold_ms(),
            okx_rate=None if fund is None else fund.okx_rate,
            okx_next_ms=None if fund is None else fund.okx_funding_time_ms,
            okx_interval_hours=interval,
            hl_hourly=None if fund is None else fund.hl_hourly,
            hl_next_ms=None if fund is None else fund.hl_funding_time_ms,
        )
        decided = carry_decision(edge, self.cfg, self.params)
        decided["okx_interval_source"] = "" if fund is None else fund.okx_interval_source
        return decided

    def _try_open(self, ctx: StrategyContext, coin: str, decision: dict) -> list[Intent]:
        px = _price(ctx, coin)
        if px is None or px <= 0:
            return []
        direction = str(decision["direction"])
        size = per_venue_notional(self.cfg, self.params) / px
        self._opened[coin] = ctx.now_ms
        self._dir[coin] = direction
        return self._open(coin, direction, size, f"{self.name}:{direction}")

    def _manage(self, ctx: StrategyContext, coin: str, held: tuple, decision: dict) -> list[Intent]:
        direction, size, opened = held
        opened_ms = self._opened.get(coin, opened if opened is not None else ctx.now_ms)
        self._opened[coin] = int(opened_ms)
        self._dir[coin] = direction
        if not self.review_due(ctx.now_ms, int(opened_ms)):
            return []
        return self._on_review(ctx, coin, direction, size, decision)

    def _on_review(self, ctx: StrategyContext, coin: str, direction: str, size: float, decision: dict) -> list[Intent]:
        return self._close(coin, direction, size, f"{self.name}:max_hold")

    def _open(self, coin: str, direction: str, size: float, reason: str) -> list[Intent]:
        okx_s = venue_symbol(self.cfg, coin, "okx")
        hl_s = venue_symbol(self.cfg, coin, "hl")
        if direction == "losh":
            legs = (("okx", okx_s, "buy"), ("hl", hl_s, "sell"))
        else:
            legs = (("okx", okx_s, "sell"), ("hl", hl_s, "buy"))
        return [Intent(v, s, side, size, "market", reason) for v, s, side in legs]

    def _close(self, coin: str, direction: str, size: float, reason: str) -> list[Intent]:
        self._opened.pop(coin, None)
        self._dir.pop(coin, None)
        okx_s = venue_symbol(self.cfg, coin, "okx")
        hl_s = venue_symbol(self.cfg, coin, "hl")
        if direction == "losh":
            legs = (("okx", okx_s, "sell"), ("hl", hl_s, "buy"))
        else:
            legs = (("okx", okx_s, "buy"), ("hl", hl_s, "sell"))
        return [Intent(v, s, side, size, "market", reason) for v, s, side in legs]


@register
class FundingCarry(_CarryBase):
    name = "funding_carry"
    summary = (
        "Funding-first hedge. Enters only when the next OKX settlement plus the next "
        "HL hour, and only those, cover four-leg taker plus the slip buffer. "
        "24h hold, 48h hard cap. Does not treat HL hourly x 8 as income."
    )

    def __init__(self, cfg: dict) -> None:
        super().__init__(cfg)
        risk = cfg["risk"]
        requested = float(self.params.get("planned_hold_hours", risk["max_hold_hours"]))
        # Tighter than 24h is allowed. Longer than 24h is not.
        self.planned_hold_h = min(requested, min(float(risk["max_hold_hours"]), LOCKED_MAX_HOLD_H))
        self.hard_hold_h = min(float(risk["hard_hold_hours"]), LOCKED_HARD_HOLD_H)

    def hold_ms(self) -> int:
        return int(self.planned_hold_h * _MS_HOUR)

    def review_due(self, now_ms: int, opened_ms: int) -> bool:
        age_h = (now_ms - opened_ms) / _MS_HOUR
        return age_h >= self.planned_hold_h or age_h >= self.hard_hold_h

    def _on_review(self, ctx: StrategyContext, coin: str, direction: str, size: float, decision: dict) -> list[Intent]:
        age_h = (ctx.now_ms - int(self._opened.get(coin, ctx.now_ms))) / _MS_HOUR
        reason = "hard_hold_cap" if age_h >= self.hard_hold_h else "max_hold"
        return self._close(coin, direction, size, f"{self.name}:{reason}")


@register
class PatientFundingCarry(_CarryBase):
    name = "patient_funding_carry"
    summary = (
        "Delta-neutral funding carry with a 30-day review/flip clock. "
        "Same settlement scoring as funding_carry (one OKX settlement, one HL hour, no HL x 8). "
        "Does not use the 24h/48h hold. Shared 2x/3x, 5%/8%/4%, and 0.8% MTM still apply."
    )

    def __init__(self, cfg: dict) -> None:
        super().__init__(cfg)
        requested = float(self.params.get("review_days", 30))
        if requested <= 0:
            raise ValueError("review_days must be positive")
        # The allowed exception stops at 30 days. Shorter is tighter.
        self.review_days = min(requested, 30.0)

    def hold_ms(self) -> int:
        return int(self.review_days * _MS_DAY)

    def review_due(self, now_ms: int, opened_ms: int) -> bool:
        return (now_ms - opened_ms) >= int(self.review_days * _MS_DAY)

    def _on_review(self, ctx: StrategyContext, coin: str, direction: str, size: float, decision: dict) -> list[Intent]:
        """Flatten unless the same side still clears the cost hurdle.

        A flip to the other side happens only when that side itself clears
        the same taker-plus-slip hurdle. One known hour does not get scaled
        into a 30-day locked receipt.
        """
        favored = decision.get("direction")
        if decision.get("enter") and favored == direction:
            self._opened[coin] = ctx.now_ms
            self._dir[coin] = direction
            return []
        if decision.get("enter") and favored in ("losh", "lhso") and favored != direction:
            close = self._close(coin, direction, size, f"{self.name}:flip_close")
            px = _price(ctx, coin) or 0.0
            new_size = per_venue_notional(self.cfg, self.params) / px if px > 0 else size
            self._opened[coin] = ctx.now_ms
            self._dir[coin] = str(favored)
            return close + self._open(coin, str(favored), new_size, f"{self.name}:flip_open")
        return self._close(coin, direction, size, f"{self.name}:review_flat")
