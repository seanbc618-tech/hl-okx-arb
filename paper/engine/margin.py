"""Maintenance margin from public venue data. No hardcoded MMR constants."""
from __future__ import annotations

from decimal import Decimal
from typing import Any


def d(x) -> Decimal:
    return Decimal(str(x))


def okx_mmr_for_notional(tiers: list[dict[str, Any]], notional_usd: float, contract_base: float, mark: float) -> dict:
    """Select isolated MMR/IMR from public position-tiers.

    OKX maxSz/minSz are in contracts. contracts ≈ notional / (ctVal * mark) but
    callers should pass contracts directly when known.
    """
    if not tiers:
        raise ValueError("missing OKX position tiers; refuse to open")
    # Sort by tier
    rows = sorted(tiers, key=lambda r: int(r.get("tier") or 0))
    # If we only have notional, convert using mark and first row later; use contracts if provided via notional/mark/ctVal
    return rows  # type: ignore


def okx_mmr_for_contracts(tiers: list[dict[str, Any]], contracts: float) -> dict[str, float]:
    if not tiers:
        raise ValueError("missing OKX position tiers; refuse to open")
    rows = sorted(tiers, key=lambda r: float(r.get("minSz") or 0))
    chosen = None
    for r in rows:
        mn = float(r.get("minSz") or 0)
        mx = r.get("maxSz")
        mxv = float(mx) if mx not in (None, "") else float("inf")
        if contracts + 1e-12 >= mn and contracts <= mxv + 1e-12:
            chosen = r
            break
    if chosen is None:
        # above last tier
        chosen = rows[-1]
    mmr = float(chosen["mmr"])
    imr = float(chosen.get("imr") or 0)
    return {
        "mmr": mmr,
        "imr": imr,
        "tier": int(chosen.get("tier") or 0),
        "max_lever": float(chosen.get("maxLever") or 0),
        "min_sz": float(chosen.get("minSz") or 0),
        "max_sz": float(chosen.get("maxSz") or 0),
    }


def hl_maintenance(notional: float, tiers: list[dict[str, Any]]) -> dict[str, float]:
    """Official formula: mmr(tier)=IMR_at_max_lev/2=1/(2L); continuous deduction.

    Source: https://hyperliquid.gitbook.io/hyperliquid-docs/trading/margin-tiers
    """
    if not tiers:
        raise ValueError("missing HL margin tiers; refuse to open")
    parsed = []
    for t in tiers:
        parsed.append((float(t["lowerBound"]), int(t["maxLeverage"])))
    parsed.sort(key=lambda x: x[0])
    # pick tier n such that lowerBound_n <= notional < lowerBound_{n+1}
    idx = 0
    for i, (lb, _L) in enumerate(parsed):
        if notional + 1e-12 >= lb:
            idx = i
    # compute deduction and mmr up to idx
    ded = 0.0
    mmrs = [1.0 / (2.0 * L) for _lb, L in parsed]
    for n in range(1, idx + 1):
        lb_n = parsed[n][0]
        ded += lb_n * (mmrs[n] - mmrs[n - 1])
    mmr = mmrs[idx]
    maint = notional * mmr - ded
    effective = (maint / notional) if notional > 0 else mmr
    return {
        "mmr": mmr,
        "maintenance_deduction": ded,
        "maintenance_margin": maint,
        "effective_mmr": effective,
        "tier_index": idx,
        "max_leverage_at_tier": parsed[idx][1],
    }


def buffer_ok(equity: float, notional: float, leverage: float, mmr: float, multiple: float = 3.0) -> tuple[bool, float, float]:
    """Additive liquidation buffer from PLAN §7.1:

        equity / notional >= 1/leverage + multiple * current_MMR

    MMR must be the venue's current maintenance rate for this size, never a
    hardcoded constant. A 50/50 split of default $10k at 2x cannot fund the
    *planned* notional under this rule; callers must shrink size (via
    ``size_for_hedge``) rather than raise leverage or capital.
    """
    if notional <= 0:
        return True, 0.0, 0.0
    required = (1.0 / leverage) + multiple * mmr
    actual = equity / notional
    return actual + 1e-15 >= required, actual, required
