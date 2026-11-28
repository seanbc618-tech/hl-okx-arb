"""Run the hedge plugins and the overlap screen on every cached linear pair."""
from __future__ import annotations

import json
from pathlib import Path

ARB = ("hl_okx_basis", "funding_carry", "patient_funding_carry", "overlap_carry_screen")


def cached_coins(cfg: dict) -> list[str]:
    root = Path(cfg["_repo_root"]) / "backtest" / "data"
    coins = ["BTC"]
    for path in sorted(root.glob("*_30d.json")):
        if path.name in ("btc_30d.json", "btc_30d_refresh.json") or "expiry" in path.name or "refresh" in path.name:
            continue
        coin = path.name.split("_")[0].upper()
        if coin not in coins:
            coins.append(coin)
    return coins


def run_universe(cfg: dict, days: int = 30) -> int:
    from paper.strategies.sim import run_backtest

    rows = []
    for coin in cached_coins(cfg):
        for name in ARB:
            report = run_backtest(cfg, name, coin=coin, days=days, write=True, refresh=False)
            perf = report["performance"]
            stats = report.get("spread_stats_bps") or {}
            rows.append(
                {
                    "strategy": name,
                    "coin": coin,
                    "trades": perf["trades"],
                    "end_equity": perf["end_equity"],
                    "pnl": perf["pnl"],
                    "max_drawdown_pct": perf["max_drawdown_pct"],
                    "soft_circuit": perf["soft_circuit"],
                    "hard_circuit": perf["hard_circuit"],
                    "hard_reason": perf.get("hard_reason") or "",
                    "mean": stats.get("mean"),
                    "median": stats.get("median"),
                    "min": stats.get("min"),
                    "max": stats.get("max"),
                    "known_edge_bps": (report.get("known_next_settlement") or {}).get("max_best_edge_bps"),
                    "window_bjt": (report.get("window") or {}).get("window_bjt"),
                    "cache": (report.get("window") or {}).get("cache"),
                    "days": days,
                    "bars": (report.get("sample") or {}).get("matched_hourly_bars"),
                    "hindsight_24h_bps": (report.get("ex_post_funding") or {}).get("max_rolling_24h_best_static_bps"),
                }
            )
            print(name, coin, days, "trades", perf["trades"], "pnl", round(perf["pnl"], 4), "dd", round(perf["max_drawdown_pct"], 4), "min", stats.get("min"), "max", stats.get("max"))
    expiry = run_backtest(cfg, "okx_perp_vs_expiry", write=True)
    ep = expiry["performance"]
    es = expiry.get("spread_stats_bps") or {}
    rows.append(
        {
            "strategy": "okx_perp_vs_expiry",
            "coin": "BTC",
            "trades": ep["trades"],
            "end_equity": ep["end_equity"],
            "pnl": ep["pnl"],
            "max_drawdown_pct": ep["max_drawdown_pct"],
            "soft_circuit": ep["soft_circuit"],
            "hard_circuit": ep["hard_circuit"],
            "hard_reason": ep.get("hard_reason") or "",
            "mean": es.get("mean"),
            "median": es.get("median"),
            "min": es.get("min"),
            "max": es.get("max"),
            "known_edge_bps": None,
            "window_bjt": (expiry.get("window") or {}).get("window_bjt"),
            "cache": (expiry.get("window") or {}).get("cache"),
        }
    )
    suffix = "" if days == 30 else f"_{days}D"
    out = Path(cfg["_repo_root"]) / "paper" / "reports" / f"MULTI_PAIR{suffix}.md"
    lines = [
        f"# Multi-pair public backtests ({days} day caches)",
        "",
        "Locked BTC cache `backtest/data/btc_30d.json` is not overwritten. Its 30-day hl_okx_basis hourly mid stays mean -1.13767, median -1.07024, min -7.94392, max +4.94665 bps, 0 trades. Min is the negative extreme only. Existing `<coin>_30d.json` files are not overwritten.",
        "",
        "Thresholds were not loosened. Majors enter basis at 32 bps. Every other pair enters basis at 40 bps. Funding entry is the next OKX settlement plus the next HL hour versus 27 bps. `overlap_carry_screen` sends no orders; its spread flag is 40 bps.",
        "",
        "| strategy | coin | trades | end equity | pnl | max dd % | soft | hard | mean | median | min | max | known next edge bps |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    def fmt(v):
        if isinstance(v, float):
            return f"{v:.5f}"
        return str(v)

    for row in rows:
        lines.append(
            "| {strategy} | {coin} | {trades} | {end} | {pnl} | {dd} | {soft} | {hard} | {mean} | {median} | {min} | {max} | {edge} |".format(
                strategy=row["strategy"],
                coin=row["coin"],
                trades=row["trades"],
                end=fmt(row["end_equity"]),
                pnl=fmt(row["pnl"]),
                dd=fmt(row["max_drawdown_pct"]),
                soft=row["soft_circuit"],
                hard=row["hard_circuit"],
                mean=fmt(row["mean"]),
                median=fmt(row["median"]),
                min=fmt(row["min"]),
                max=fmt(row["max"]),
                edge=fmt(row["known_edge_bps"]) if row["known_edge_bps"] is not None else "",
            )
        )
    lines += [
        "",
        "Per-pair caches are `backtest/data/<coin>_30d.json`. Each report is `paper/reports/backtest_<strategy>_<COIN>.md` except the original BTC files, which stay `paper/reports/backtest_<strategy>.md`.",
        "",
        "`okx_perp_vs_expiry` uses `backtest/data/btc_okx_perp_expiry_30d.json` (BTC-USDT-SWAP vs BTC-USD_UM-261225). Inverse BTC-USD futures are not in that file. Hold is 24h/48h, not to expiry.",
        "",
        "None of these samples is a 30% annualized claim.",
        "",
    ]
    out.write_text("\n".join(lines), encoding="utf-8")
    (out.with_suffix(".json")).write_text(json.dumps(rows, indent=2), encoding="utf-8")
    print("wrote", out)
    return 0
