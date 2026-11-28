"""Shared risk caps. Strategy code cannot loosen or disable these.

Defaults stay: capital 10,000 USD, operating leverage 2x, hard cap 3x,
soft circuit 5%, hard circuit 8%, daily loss 4%, single-trade MTM 0.8%.
A strategy parameter may be tighter. It may not be looser.

``patient_funding_carry`` is the only plugin allowed to use a 30-day
review clock. That exception does not raise leverage or the circuits,
and it is not expressed by editing ``max_hold_hours`` / ``hard_hold_hours``.
"""
from __future__ import annotations

from paper.engine.universe import is_banned_from_cfg
from paper.strategies.types import Intent

LOCKED_LEVERAGE_CAP = 3.0
LOCKED_SOFT_PCT = 5.0
LOCKED_HARD_PCT = 8.0
LOCKED_DAILY_PCT = 4.0
LOCKED_SINGLE_TRADE_PCT = 0.8
LOCKED_MAX_HOLD_H = 24.0
LOCKED_HARD_HOLD_H = 48.0

_FORBIDDEN_PARAM_KEYS = (
    "use_maker",
    "maker_fee_bps",
    "maker_bps",
    "disable_circuit",
    "disable_risk",
    "ignore_caps",
    "bypass_risk",
)


def _too_high(value: float, limit: float) -> bool:
    return float(value) > float(limit) + 1e-9


def assert_shared_caps(cfg: dict) -> None:
    """Raise if config or strategy params would loosen a locked cap."""
    if _too_high(cfg["leverage_cap"], LOCKED_LEVERAGE_CAP):
        raise ValueError("leverage_cap cannot exceed 3")
    if _too_high(cfg["leverage"], cfg["leverage_cap"]) or _too_high(cfg["leverage"], LOCKED_LEVERAGE_CAP):
        raise ValueError("leverage exceeds the 3x hard cap")
    risk = cfg["risk"]
    checks = (
        ("soft_drawdown_pct", LOCKED_SOFT_PCT),
        ("hard_drawdown_pct", LOCKED_HARD_PCT),
        ("daily_loss_pct", LOCKED_DAILY_PCT),
        ("single_trade_loss_pct_of_capital", LOCKED_SINGLE_TRADE_PCT),
        ("max_hold_hours", LOCKED_MAX_HOLD_H),
        ("hard_hold_hours", LOCKED_HARD_HOLD_H),
    )
    for key, limit in checks:
        if _too_high(risk[key], limit):
            raise ValueError(f"risk.{key} cannot be loosened above {limit}")
    if _too_high(risk["soft_drawdown_pct"], risk["hard_drawdown_pct"]):
        raise ValueError("soft circuit cannot sit above the hard circuit")
    params_root = cfg.get("strategy_params") or {}
    if not isinstance(params_root, dict):
        raise ValueError("strategy_params must be a mapping")
    for name, params in params_root.items():
        if params is None:
            continue
        if not isinstance(params, dict):
            raise ValueError(f"strategy_params.{name} must be a mapping")
        for bad in _FORBIDDEN_PARAM_KEYS:
            if bad in params:
                raise ValueError(f"{name} cannot set {bad}")
        if "leverage" in params and _too_high(params["leverage"], LOCKED_LEVERAGE_CAP):
            raise ValueError(f"{name} leverage cannot exceed 3")
        if "max_leverage" in params and _too_high(params["max_leverage"], LOCKED_LEVERAGE_CAP):
            raise ValueError(f"{name} max_leverage cannot exceed 3")
        if "leverage_cap" in params and _too_high(params["leverage_cap"], LOCKED_LEVERAGE_CAP):
            raise ValueError(f"{name} cannot raise leverage_cap")
        for key, limit in checks:
            if key in params and _too_high(params[key], limit):
                raise ValueError(f"{name} cannot loosen {key} above {limit}")
        # The 30-day clock is not a risk-cap override.
        if "review_days" in params and _too_high(params["review_days"], 30):
            raise ValueError(f"{name} review_days cannot exceed 30")


def effective_leverage(cfg: dict, params: dict | None = None) -> float:
    assert_shared_caps(cfg)
    lev = float(cfg["leverage"])
    cap = min(float(cfg["leverage_cap"]), LOCKED_LEVERAGE_CAP)
    if params and params.get("max_leverage") is not None:
        req = float(params["max_leverage"])
        if _too_high(req, cap):
            raise ValueError("strategy max_leverage exceeds the hard cap")
        lev = min(lev, req)
    if _too_high(lev, cap):
        raise ValueError("leverage exceeds the hard cap")
    return lev


def per_venue_notional(cfg: dict, params: dict | None = None) -> float:
    """One isolated wallet (half of capital) times effective leverage."""
    return float(cfg["capital_usd"]) / 2.0 * effective_leverage(cfg, params)


def taker_leg_bps(cfg: dict) -> tuple[float, float]:
    """Four-leg taker sum, then the major slip buffer. Maker is not used."""
    fees = cfg["fees"]
    taker = 2.0 * (float(fees["okx_taker_bps"]) + float(fees["hl_taker_bps"]))
    slip = float(fees["major_slip_buffer_bps"])
    return taker, slip


def round_trip_hurdle_bps(cfg: dict, params: dict | None = None) -> float:
    """Entry cost floor: four taker legs plus the slip buffer.

    A strategy may require more. It may not require less, and it may not
    substitute a maker fee.
    """
    assert_shared_caps(cfg)
    taker, slip = taker_leg_bps(cfg)
    floor = taker + slip
    if params and params.get("min_cover_bps") is not None:
        asked = float(params["min_cover_bps"])
        if asked + 1e-9 < floor:
            raise ValueError("min_cover_bps cannot be set below taker plus slip buffer")
        return asked
    return floor


def single_trade_loss_usd(cfg: dict) -> float:
    return float(cfg["capital_usd"]) * float(cfg["risk"]["single_trade_loss_pct_of_capital"]) / 100.0


def hold_cap_ms(strategy_name: str, cfg: dict) -> int | None:
    """Hard hold backstop. Patient carry is exempt; circuits still apply."""
    if strategy_name == "patient_funding_carry":
        return None
    hard_h = min(float(cfg["risk"]["hard_hold_hours"]), LOCKED_HARD_HOLD_H)
    return int(hard_h * 3_600_000)


def intent_is_banned(cfg: dict, intent: Intent) -> bool:
    return bool(is_banned_from_cfg(intent.symbol, cfg) or is_banned_from_cfg(intent.reason, cfg))
