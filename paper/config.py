"""Load paper config from YAML. Paths are resolved relative to the repo root."""
from __future__ import annotations

from pathlib import Path
from typing import Any

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_CONFIG = REPO_ROOT / "paper" / "config.yaml"


def load_config(path: str | Path | None = None) -> dict[str, Any]:
    p = Path(path) if path else DEFAULT_CONFIG
    with p.open("r", encoding="utf-8") as f:
        cfg = yaml.safe_load(f)
    if not isinstance(cfg, dict):
        raise ValueError("config must be a mapping")
    cfg["_config_path"] = str(p)
    cfg["_repo_root"] = str(REPO_ROOT)
    return cfg


def repo_path(cfg: dict[str, Any], rel: str) -> Path:
    return Path(cfg["_repo_root"]) / rel


def planned_notional(cfg: dict[str, Any]) -> float:
    cap = float(cfg["capital_usd"])
    lev = float(cfg["leverage"])
    if lev > float(cfg["leverage_cap"]) + 1e-12:
        raise ValueError("configured leverage exceeds hard cap")
    return (cap / 2.0) * lev


def symbol_spec(cfg: dict[str, Any], coin: str) -> dict[str, Any]:
    specs = cfg.get("specs") or {}
    if coin not in specs:
        raise KeyError(f"unknown symbol {coin}")
    return specs[coin]


def is_major(cfg: dict[str, Any], coin: str) -> bool:
    return coin in set(cfg.get("majors") or [])


def entry_threshold_bps(cfg: dict[str, Any], coin: str) -> float:
    fees = cfg["fees"]
    if is_major(cfg, coin):
        return float(fees["major_entry_threshold_bps"])
    return float(fees["alt_entry_threshold_bps"])


def stop_adverse_bps(cfg: dict[str, Any], coin: str) -> float:
    risk = cfg["risk"]
    if is_major(cfg, coin) and coin != "SOL":
        return float(risk["stop_adverse_major_bps"])
    # SOL uses alt stop (20 bps) per PLAN §5.2
    if coin == "SOL":
        return float(risk["stop_adverse_alt_bps"])
    if is_major(cfg, coin):
        return float(risk["stop_adverse_major_bps"])
    return float(risk["stop_adverse_alt_bps"])


def converge_bps(cfg: dict[str, Any], coin: str) -> float:
    risk = cfg["risk"]
    if is_major(cfg, coin) and coin != "SOL":
        return float(risk["take_profit_converge_major_bps"])
    # SOL may use major 4 bps if depth is fine, but PLAN lists 4 majors / 6 secondary.
    # SOL is MVP major for entry threshold 32 (unless depth forbids), TP 4 bps.
    if coin == "SOL":
        return float(risk["take_profit_converge_major_bps"])
    if is_major(cfg, coin):
        return float(risk["take_profit_converge_major_bps"])
    return float(risk["take_profit_converge_alt_bps"])


def active_coins(cfg: dict[str, Any]) -> list[str]:
    coins = list(cfg.get("majors") or [])
    for c in cfg.get("secondaries") or []:
        if c not in coins:
            coins.append(c)
    return coins
