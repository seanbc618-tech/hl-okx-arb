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
from paper.strategies.registry import list_strategies, resolve_strategy_name


def cmd_rtt(cfg) -> int:
    out = Path(cfg["_repo_root"]) / "paper" / "reports" / "api_rtt.json"
    doc = measure_and_write_rtt(cfg, out)
    print(json.dumps({r["name"]: {"min": r["min_ms"], "med": r["median_ms"], "max": r["max_ms"], "ok": r["ok"]} for r in doc["results"]}, indent=2))
    print("wrote", out)
    return 0 if all(r["ok"] for r in doc["results"]) else 2


def _select_strategy(cfg, name: str | None) -> dict:
    cfg["strategy"] = resolve_strategy_name(cfg, name)
    return cfg


def cmd_scan(cfg) -> int:
    from paper.venues.scan import run_scan

    doc = run_scan(cfg, write=True)
    counts = doc["counts"]
    print(
        "scan",
        doc["clock"]["utc"],
        "beijing",
        doc["clock"]["beijing"],
        "scanned",
        counts["scanned"],
        "skipped",
        counts["skipped"],
        "basis_clears",
        counts["basis_clears"],
        "funding_clears",
        counts["funding_clears"],
        "orders_submitted",
        doc["orders_submitted"],
    )
    wrote = doc.get("wrote") or {}
    if wrote:
        print("wrote", wrote.get("markdown"))
        print("wrote", wrote.get("json"))
    return 0


def cmd_list_strategies() -> int:
    for row in list_strategies():
        flag = " default" if row["default"] else ""
        kind = " directional" if row["directional"] else ""
        print(f"{row['name']}{flag}{kind}")
        if row["summary"]:
            print(f"  {row['summary']}")
    return 0


def cmd_backtest(cfg, days: int, refresh: bool, coin: str = "BTC") -> int:
    from paper.strategies.sim import run_backtest

    report = run_backtest(cfg, strategy_name=cfg.get("strategy"), days=days, refresh=refresh, write=True, coin=coin or "BTC")
    perf = report["performance"]
    print(
        "strategy",
        report["strategy"],
        "trades",
        perf["trades"],
        "pnl",
        perf["pnl"],
        "max_dd_pct",
        perf["max_drawdown_pct"],
        "entered",
        perf["entered"],
    )
    print(report["conclusion"])
    if report.get("_wrote"):
        print("wrote", report["_wrote"])
    return 0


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
        strategy=cfg.get("strategy") or "hl_okx_basis",
        note=(
            "quote freshness ~5s is a network allowance for HL REST RTT "
            "(often 1.6-2s+), not a looser 32/40 bps entry threshold; "
            "one-leg timeouts remain 2s send / 3s fill; "
            "paper/backtest only, no live orders"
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
    sub.add_parser("list-strategies")
    sub.add_parser("scan", help="analysis-only public scan; no orders and no keys")
    pp = sub.add_parser("paper")
    pp.add_argument("--duration-seconds", type=int, default=120)
    pp.add_argument("--interval-seconds", type=float, default=15.0)
    pp.add_argument("--strategy", default=None, help="override config strategy")
    sub.add_parser("accept")
    bt = sub.add_parser("backtest-btc")
    bt.add_argument("--days", type=int, default=30)
    bt.add_argument("--strategy", default=None, help="if set, run that plugin instead of the legacy writer")
    nb = sub.add_parser("backtest")
    nb.add_argument("--strategy", default=None, help="plugin name; overrides paper/config.yaml strategy")
    nb.add_argument("--days", type=int, default=30)
    nb.add_argument("--coin", default="BTC", help="linear perp cache, e.g. ETH. Does not rewrite btc_30d.json")
    nb.add_argument("--refresh", action="store_true", help="re-download public BTC candles; default reuses the cache")
    nb.add_argument("--left", default=None, help="cross-venue plugin only, e.g. okx")
    nb.add_argument("--right", default=None, help="cross-venue plugin only, e.g. bitget")
    ub = sub.add_parser("backtest-universe")
    sub.add_parser("backtest-venues")
    ub.add_argument("--days", type=int, default=30)
    sub.add_parser("stress-alt-basis")
    intra = sub.add_parser("stress-alt-intrabar")
    intra.add_argument("--fetch", action="store_true", help="re-query public 1m/5m candles into the new cache file")
    args = p.parse_args(argv)
    if args.cmd == "list-strategies":
        return cmd_list_strategies()
    if args.cmd == "scan":
        return cmd_scan(load_config())
    cfg = load_config()
    chosen = getattr(args, "strategy", None)
    if chosen or args.cmd in ("paper", "backtest"):
        cfg = _select_strategy(cfg, chosen)
    if args.cmd == "rtt":
        return cmd_rtt(cfg)
    if args.cmd == "paper":
        return cmd_paper(cfg, args.duration_seconds, args.interval_seconds)
    if args.cmd == "accept":
        from paper.acceptance import run_acceptance
        return run_acceptance(cfg)
    if args.cmd == "backtest":
        if str(cfg.get("strategy") or "").startswith("cross_venue"):
            params = cfg.setdefault("strategy_params", {}).setdefault(cfg["strategy"], {})
            if getattr(args, "left", None):
                params["left"] = args.left
            if getattr(args, "right", None):
                params["right"] = args.right
            if getattr(args, "coin", None):
                params["coin"] = args.coin
        return cmd_backtest(cfg, days=args.days, refresh=args.refresh, coin=getattr(args, "coin", "BTC") or "BTC")
    if args.cmd == "backtest-venues":
        from paper.venues.cross_sim import run_venue_shortlist

        return run_venue_shortlist(cfg)
    if args.cmd == "backtest-universe":
        from paper.strategies.universe_run import run_universe

        return run_universe(cfg, days=getattr(args, "days", 30) or 30)
    if args.cmd == "stress-alt-basis":
        from paper.strategies.alt_basis_stress import main as stress_main

        return stress_main()
    if args.cmd == "stress-alt-intrabar":
        from paper.strategies.alt_basis_intrabar import main as intrabar_main

        return intrabar_main(["--fetch"] if getattr(args, "fetch", False) else [])
    if args.cmd == "backtest-btc":
        if chosen:
            return cmd_backtest(cfg, days=args.days, refresh=False)
        from backtest.run import run_btc_backtest
        return run_btc_backtest(cfg, days=args.days)
    return 2


if __name__ == "__main__":
    sys.exit(main())
