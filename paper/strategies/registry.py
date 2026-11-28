"""Strategy registry. Names are stable: do not rename hl_okx_basis."""
from __future__ import annotations

from typing import Any

DEFAULT_STRATEGY = "hl_okx_basis"

_REGISTRY: dict[str, type] = {}
_LOADED = False


def register(cls: type) -> type:
    name = getattr(cls, "name", None)
    if not name or not isinstance(name, str):
        raise TypeError("strategy class needs a string name")
    if name in _REGISTRY and _REGISTRY[name] is not cls:
        raise ValueError(f"strategy already registered: {name}")
    _REGISTRY[name] = cls
    return cls


def _ensure() -> None:
    global _LOADED
    if _LOADED:
        return
    _LOADED = True
    # Imports register the classes. Keep the names in this list in sync with the plugins.
    from paper.strategies import carry as _carry  # noqa: F401
    from paper.strategies import confirmed_basis as _confirmed  # noqa: F401
    from paper.strategies import cross_venue as _cross  # noqa: F401
    from paper.strategies import expiry as _expiry  # noqa: F401
    from paper.strategies import grid as _grid  # noqa: F401
    from paper.strategies import hl_okx_basis as _basis  # noqa: F401
    from paper.strategies import ma_trend as _ma  # noqa: F401
    from paper.strategies import overlap_screen as _screen  # noqa: F401


def list_strategies() -> list[dict[str, Any]]:
    _ensure()
    rows = []
    for name in sorted(_REGISTRY):
        cls = _REGISTRY[name]
        rows.append(
            {
                "name": name,
                "summary": getattr(cls, "summary", ""),
                "directional": bool(getattr(cls, "directional", False)),
                "default": name == DEFAULT_STRATEGY,
            }
        )
    return rows


def known_names() -> list[str]:
    return [row["name"] for row in list_strategies()]


def resolve_strategy_name(cfg: dict | None, override: str | None = None) -> str:
    cfg = cfg or {}
    name = (override or cfg.get("strategy") or DEFAULT_STRATEGY).strip()
    _ensure()
    if name not in _REGISTRY:
        raise KeyError(f"unknown strategy {name!r}; known: {', '.join(sorted(_REGISTRY))}")
    return name


def create_strategy(name: str, cfg: dict):
    from paper.strategies.risk_limits import assert_shared_caps

    assert_shared_caps(cfg)
    resolved = resolve_strategy_name(cfg, name)
    return _REGISTRY[resolved](cfg)
