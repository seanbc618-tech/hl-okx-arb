"""Circuit breakers and sticky flags. No automatic hard-circuit reset."""
from __future__ import annotations

from typing import Any


class RiskState:
    def __init__(self, cfg: dict) -> None:
        self.cfg = cfg
        self.peak_equity = float(cfg["capital_usd"])
        self.day_start_equity = float(cfg["capital_usd"])
        self.day_key = ""
        self.soft_circuit = False
        self.hard_circuit = False
        self.hard_reason = ""
        self.soft_reason = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "peak_equity": self.peak_equity,
            "day_start_equity": self.day_start_equity,
            "day_key": self.day_key,
            "soft_circuit": self.soft_circuit,
            "hard_circuit": self.hard_circuit,
            "hard_reason": self.hard_reason,
            "soft_reason": self.soft_reason,
        }

    def load(self, d: dict[str, Any]) -> None:
        self.peak_equity = float(d.get("peak_equity") or self.peak_equity)
        self.day_start_equity = float(d.get("day_start_equity") or self.day_start_equity)
        self.day_key = str(d.get("day_key") or "")
        self.soft_circuit = bool(d.get("soft_circuit"))
        self.hard_circuit = bool(d.get("hard_circuit"))
        self.hard_reason = str(d.get("hard_reason") or "")
        self.soft_reason = str(d.get("soft_reason") or "")

    def roll_day(self, day_key: str, equity: float) -> None:
        if day_key != self.day_key:
            self.day_key = day_key
            self.day_start_equity = equity
            # Do NOT clear soft/hard flags on a new day.

    def observe_equity(self, equity: float) -> list[str]:
        events = []
        if equity > self.peak_equity:
            self.peak_equity = equity
        cap = float(self.cfg["capital_usd"])
        soft_pct = float(self.cfg["risk"]["soft_drawdown_pct"]) / 100.0
        hard_pct = float(self.cfg["risk"]["hard_drawdown_pct"]) / 100.0
        daily_pct = float(self.cfg["risk"]["daily_loss_pct"]) / 100.0
        if self.peak_equity > 0:
            dd = (self.peak_equity - equity) / self.peak_equity
        else:
            dd = 0.0
        if (not self.soft_circuit) and dd >= soft_pct:
            self.soft_circuit = True
            self.soft_reason = f"drawdown {dd*100:.3f}% >= {soft_pct*100:.1f}%"
            events.append("soft_circuit")
        if (not self.hard_circuit) and dd >= hard_pct:
            self.hard_circuit = True
            self.hard_reason = f"drawdown {dd*100:.3f}% >= {hard_pct*100:.1f}%"
            events.append("hard_circuit_drawdown")
        day_loss = (self.day_start_equity - equity) / cap if cap else 0.0
        if (not self.hard_circuit) and day_loss >= daily_pct:
            self.hard_circuit = True
            self.hard_reason = f"daily loss {day_loss*100:.3f}% >= {daily_pct*100:.1f}%"
            events.append("hard_circuit_daily_loss")
        return events

    def can_open(self) -> tuple[bool, str]:
        if self.hard_circuit:
            return False, "hard_circuit"
        if self.soft_circuit:
            return False, "soft_circuit"
        return True, "ok"

    def reset_soft_after_review(self, confirm: bool) -> None:
        """Never called automatically. Requires explicit confirm after 主BOT review."""
        if not confirm:
            raise RuntimeError("soft circuit reset refused: confirm flag is false")
        if self.hard_circuit:
            raise RuntimeError("hard circuit is set; soft reset is not allowed")
        self.soft_circuit = False
        self.soft_reason = "cleared_after_explicit_review"

    # Intentionally no reset_hard() method.
