"""State and log writers."""
from __future__ import annotations

import csv
import json
from pathlib import Path
from typing import Any

from paper.engine.clock import format_times


def ensure_parent(p: Path) -> None:
    p.parent.mkdir(parents=True, exist_ok=True)


def append_jsonl(path: Path, obj: dict[str, Any]) -> None:
    ensure_parent(path)
    with path.open("a", encoding="utf-8") as f:
        f.write(json.dumps(obj, ensure_ascii=False, default=str) + "\n")


def write_state(path: Path, state: dict[str, Any]) -> None:
    ensure_parent(path)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(state, indent=2, ensure_ascii=False, default=str), encoding="utf-8")
    tmp.replace(path)


def load_state(path: Path) -> dict[str, Any] | None:
    if not path.exists():
        return None
    return json.loads(path.read_text(encoding="utf-8"))


EQUITY_FIELDS = [
    "ts_ms",
    "bjt",
    "pt",
    "utc",
    "equity",
    "fees",
    "funding",
    "spread_pnl",
    "unrealized",
    "okx_usdt",
    "hl_usdc",
    "usdc_usdt",
    "n_positions",
    "soft_circuit",
    "hard_circuit",
]


def append_equity(path: Path, row: dict[str, Any]) -> None:
    ensure_parent(path)
    new = not path.exists()
    with path.open("a", encoding="utf-8", newline="") as f:
        w = csv.DictWriter(f, fieldnames=EQUITY_FIELDS)
        if new:
            w.writeheader()
        w.writerow({k: row.get(k, "") for k in EQUITY_FIELDS})


def append_signal(path: Path, row: dict[str, Any]) -> None:
    ensure_parent(path)
    fields = [
        "ts_ms",
        "bjt",
        "coin",
        "action",
        "reason",
        "exec_losh_bps",
        "exec_lhso_bps",
        "edge_losh_bps",
        "edge_lhso_bps",
        "threshold_bps",
        "details_json",
    ]
    new = not path.exists()
    with path.open("a", encoding="utf-8", newline="") as f:
        w = csv.DictWriter(f, fieldnames=fields)
        if new:
            w.writeheader()
        details = row.pop("details", None)
        row["details_json"] = json.dumps(details, ensure_ascii=False, default=str) if details is not None else ""
        w.writerow({k: row.get(k, "") for k in fields})


def stamp_row(ts_ms: int, extra: dict) -> dict:
    t = format_times(ts_ms)
    out = {"ts_ms": ts_ms, "bjt": t["bjt"], "pt": t["pt"], "utc": t["utc"]}
    out.update(extra)
    return out
