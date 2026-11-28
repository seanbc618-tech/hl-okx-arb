"""Funding payments at official timestamps and formulas."""
from __future__ import annotations


def okx_payment_usdt(qty_base: float, mark: float, rate: float, side: str) -> float:
    """USDT linear: payment = position_value * rate. Long pays if rate>0.

    side: 'long' or 'short'. Return value is cash to add to the account
    (negative = pay).
    """
    value = qty_base * mark
    signed = -1.0 if side == "long" else 1.0
    return signed * value * rate


def hl_payment_usdc(qty_base: float, oracle: float, hourly_rate: float, side: str) -> float:
    """HL: payment = size * oracle * funding_rate (hourly). Long pays if rate>0."""
    value = qty_base * oracle
    signed = -1.0 if side == "long" else 1.0
    return signed * value * hourly_rate


def crossed_okx_settlement(prev_ms: int, now_ms: int, funding_time_ms: int | None) -> bool:
    if not funding_time_ms:
        return False
    return prev_ms < funding_time_ms <= now_ms


def crossed_hl_hour(prev_ms: int, now_ms: int) -> list[int]:
    """UTC hour boundaries strictly after prev_ms and <= now_ms."""
    if now_ms <= prev_ms:
        return []
    first = ((prev_ms // 3_600_000) + 1) * 3_600_000
    out = []
    t = first
    while t <= now_ms:
        if t > prev_ms:
            out.append(int(t))
        t += 3_600_000
    return out
