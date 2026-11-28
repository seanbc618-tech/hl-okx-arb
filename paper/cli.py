"""Entrypoints: test is via pytest; this module handles paper / accept / backtest / rtt."""
from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path

from paper.config import REPO_ROOT, active_coins, load_config, repo_path
from paper.engine.clock import Clock
from paper.engine.runner import PaperEngine, measure_and_write_rtt
from paper.engine.signals import quote_freshness_ms


def cmd_rtt(cfg) -> int:
    out = Path(cfg["_repo_root"]) / "paper" / "reports" / "api_rtt.json"
    doc = measure_and_write_rtt(cfg, out)
    print(json.dumps({r["name"]: {"min": r["min_ms"], "med": r["median_ms"], "max": r["max_ms"], "ok": r["ok"]} for r in doc["results"]}, indent=2))
    print("wrote", out)
    return 0 if all(r["ok"] for r in doc["results"]) else 2


def cmd_paper(cfg, duration_seconds: int, interval_seconds: float) -> int:
    reports = Path(cfg["_repo_root"]) / "paper" / "reports"
    measure_and_write_rtt(cfg, reports / "api_rtt.json")
    eng = PaperEngine(cfg)
    eng.event(
        "paper_start",
        duration_seconds=duration_seconds,
        interval_seconds=interval_seconds,
        quote_freshness_ms=quote_freshness_ms(cfg),
        second_leg_send_deadline_ms=cfg["risk"]["second_leg_send_deadline_ms"],
        second_leg_fill_deadline_ms=cfg["risk"]["second_leg_fill_deadline_ms"],
        note=(
            "quote freshness ~5s is a network allowance for HL REST RTT "
            "(often 1.6-2s+), not a looser 32/40 bps entry threshold; "
            "one-leg timeouts remain 2s send / 3s fill"
        ),
        wall_clock=True,
    )
    t_end = time.time() + duration_seconds
    coins = active_coins(cfg)
    while time.time() < t_end:
        try:
            eng.poll_live(coins)
        except Exception as e:  # noqa: BLE001
            eng.event("poll_failed", error=str(e))
        time.sleep(max(0.2, interval_seconds))
    eng.event("paper_stop")
    print("paper finished", duration_seconds, "s; state", eng.state_path)
    return 0


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="HL-OKX paper/backtest CLI (public data only)")
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("rtt")
    pp = sub.add_parser("paper")
    pp.add_argument("--duration-seconds", type=int, default=120)
    pp.add_argument("--interval-seconds", type=float, default=15.0)
    sub.add_parser("accept")
    bt = sub.add_parser("backtest-btc")
    bt.add_argument("--days", type=int, default=30)
    args = p.parse_args(argv)
    cfg = load_config()
    if args.cmd == "rtt":
        return cmd_rtt(cfg)
    if args.cmd == "paper":
        return cmd_paper(cfg, args.duration_seconds, args.interval_seconds)
    if args.cmd == "accept":
        from paper.acceptance import run_acceptance
        return run_acceptance(cfg)
    if args.cmd == "backtest-btc":
        from backtest.run import run_btc_backtest
        return run_btc_backtest(cfg, days=args.days)
    return 2


if __name__ == "__main__":
    sys.exit(main())
