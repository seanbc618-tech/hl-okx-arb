"""Universe screen for the HL-OKX funding plugins. It does not send orders.

Spread flag for this overlap path stays 40 bps, including on majors.
Funding flag is the same 27 bps next-settlement hurdle. The blacklist is unchanged.
"""
from __future__ import annotations

from paper.strategies.context import book_for, coins_in, funding_for
from paper.strategies.funding_math import carry_decision, known_edge_bps
from paper.strategies.registry import register
from paper.strategies.types import Intent, StrategyContext

OVERLAP_SPREAD_BPS = 40.0


@register
class OverlapCarryScreen:
    name = "overlap_carry_screen"
    directional = False
    summary = (
        "Screen only for funding plugins. No orders. Overlap spread flag stays 40 bps. "
        "Funding flag is the 27 bps next-settlement hurdle. Blacklist unchanged."
    )

    def __init__(self, cfg: dict) -> None:
        self.cfg = cfg
        self.params = dict((cfg.get("strategy_params") or {}).get(self.name) or {})
        self.last_diagnostics: dict = {"coins": [], "orders": False}
        self._best_abs_spread = 0.0
        self._bars_spread_40 = 0
        self._bars_funding_27 = 0

    def on_start(self, ctx: StrategyContext) -> None:
        return None

    def on_stop(self, ctx: StrategyContext) -> list[Intent]:
        return []

    def on_bar(self, ctx: StrategyContext) -> list[Intent]:
        rows = []
        for coin in coins_in(ctx):
            okx = book_for(ctx, "okx", coin)
            hl = book_for(ctx, "hl", coin)
            spread = None
            if okx and hl and okx.bid is not None and hl.bid is not None:
                mid = (float(okx.bid) + float(hl.bid)) / 2.0
                if mid:
                    spread = (float(okx.bid) - float(hl.bid)) / mid * 10000.0
            fund = funding_for(ctx, coin)
            edge = {"best_bps": None, "enter": False}
            if fund is not None:
                known = known_edge_bps(
                    now_ms=ctx.now_ms,
                    hold_ms=int(float(self.params.get("planned_hold_hours", 24)) * 3_600_000),
                    okx_rate=fund.okx_rate,
                    okx_next_ms=fund.okx_funding_time_ms,
                    okx_interval_hours=fund.okx_interval_hours,
                    hl_hourly=fund.hl_hourly,
                    hl_next_ms=fund.hl_funding_time_ms,
                )
                edge = carry_decision(known, self.cfg, self.params)
            abs_spread = abs(spread) if spread is not None else None
            if abs_spread is not None:
                self._best_abs_spread = max(self._best_abs_spread, abs_spread)
                if abs_spread >= OVERLAP_SPREAD_BPS:
                    self._bars_spread_40 += 1
            if edge.get("enter"):
                self._bars_funding_27 += 1
            rows.append(
                {
                    "coin": coin,
                    "spread_bps": spread,
                    "best_bps": edge.get("best_bps"),
                    "spread_flag_40": abs_spread is not None and abs_spread >= OVERLAP_SPREAD_BPS,
                    "funding_flag_27": bool(edge.get("enter")),
                }
            )
        self.last_diagnostics = {
            "coins": rows,
            "orders": False,
            "overlap_spread_bps": OVERLAP_SPREAD_BPS,
            "bars_abs_spread_ge_40": self._bars_spread_40,
            "bars_known_funding_ge_27": self._bars_funding_27,
            "best_abs_spread_bps": self._best_abs_spread,
        }
        return []
