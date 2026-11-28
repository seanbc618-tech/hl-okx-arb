"""Cache paths for new venues. Locked HL+OKX files are not writable through this helper."""
from __future__ import annotations

from pathlib import Path

LOCKED_NAMES = frozenset({"btc_30d.json", "btc_30d_refresh.json"})
LOCKED_SUFFIXES = ("_30d.json", "_90d.json", "_180d.json")


def assert_safe_cache_path(path: Path) -> None:
    name = Path(path).name
    if name in LOCKED_NAMES or name.endswith(LOCKED_SUFFIXES):
        raise RuntimeError(f"refusing to write locked or legacy cache name {name}")
    if "xvenue" not in Path(path).parts:
        raise RuntimeError(f"venue caches must live under backtest/data/xvenue, not {path}")


def assert_safe_report_path(path: Path) -> None:
    name = Path(path).name
    blocked_prefixes = (
        "MULTI_PAIR",
        "BTC_BACKTEST",
        "backtest_hl_okx",
        "backtest_funding",
        "backtest_grid",
        "backtest_ma_trend",
        "backtest_patient",
        "backtest_overlap",
        "backtest_okx_perp",
    )
    if name.startswith(blocked_prefixes):
        raise RuntimeError(f"refusing to rewrite locked report {name}")
