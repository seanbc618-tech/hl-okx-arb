"""OKX USDT linear perp vs one OKX USDT-margined dated future.

Public hourly closes only. Both legs are OKX, so the round trip is four OKX
taker fills (20 bps) plus the 8 bps slip buffer. Entry stays at the BTC major
threshold of 32 bps. Hold stays 24h/48h and does not run to expiry.
The inverse BTC-USD contracts are not used.
"""
from __future__ import annotations

import json
from pathlib import Path

from paper.config import entry_threshold_bps
from paper.engine.clock import format_times
from paper.engine.risk import RiskState
from paper.strategies.registry import register
from paper.strategies.risk_limits import per_venue_notional, round_trip_hurdle_bps
from paper.strategies.types import Intent, StrategyContext

OKX_TAKER_BPS = 5.0
EXPIRY_ROUND_TRIP_BPS = OKX_TAKER_BPS * 4.0 + 8.0  # 28 bps; stricter than the 27 bps HL+OKX hurdle


@register
class OkxPerpVsExpiry:
    name = "okx_perp_vs_expiry"
    directional = False
    summary = (
        "OKX USDT perp vs one OKX USD_UM dated future. Entry 32 bps, hold 24h/48h, "
        "four OKX taker legs plus 8 bps slip. Not the HL hedge."
    )

    def __init__(self, cfg: dict) -> None:
        self.cfg = cfg

    def on_start(self, ctx: StrategyContext) -> None:
        return None

    def on_bar(self, ctx: StrategyContext) -> list[Intent]:
        return []

    def on_stop(self, ctx: StrategyContext) -> list[Intent]:
        return []


def _close_map(rows) -> dict[int, float]:
    out = {}
    for r in rows or []:
        if isinstance(r, (list, tuple)) and len(r) >= 5:
            out[int(r[0])] = float(r[4])
    return out


def run_expiry_backtest(cfg: dict, reports_dir: Path | None = None, write: bool = True) -> dict:
    from paper.strategies.sim import _fmt

    root = Path(cfg["_repo_root"])
    path = root / "backtest" / "data" / "btc_okx_perp_expiry_30d.json"
    if not path.exists():
        report = {
            "strategy": "okx_perp_vs_expiry",
            "coin": "BTC",
            "skipped": True,
            "blocker": f"missing {path.name}",
            "performance": {"trades": 0, "pnl": 0.0, "end_equity": float(cfg["capital_usd"]), "max_drawdown_pct": 0.0, "entered": False, "soft_circuit": False, "hard_circuit": False, "hard_reason": "", "fees": 0.0, "funding": 0.0, "price_pnl": 0.0, "pnl_pct_on_capital": 0.0},
            "spread_stats_bps": {"n": 0, "mean": None, "median": None, "min": None, "max": None},
            "conclusion": "Skipped: dated-future cache is not in the repo.",
            "supports_30pct_annualized": False,
            "directional": False,
        }
        return report
    pack = json.loads(path.read_text(encoding="utf-8"))
    perp = _close_map(pack.get("okx_candles"))
    exp = _close_map(pack.get("expiry_candles"))
    bars = []
    for ts in sorted(perp):
        if ts not in exp:
            continue
        op, ep = perp[ts], exp[ts]
        mid = (op + ep) / 2.0
        if not mid:
            continue
        bars.append({"ts": ts, "perp": op, "expiry": ep, "spread_bps": (op - ep) / mid * 10000.0})
    import statistics

    spreads = [b["spread_bps"] for b in bars]
    stats = {
        "n": len(spreads),
        "mean": statistics.mean(spreads) if spreads else None,
        "median": statistics.median(spreads) if spreads else None,
        "min": min(spreads) if spreads else None,
        "max": max(spreads) if spreads else None,
        "max_abs": max((abs(x) for x in spreads), default=None),
        "frac_abs_ge_32": (sum(abs(x) >= 32 for x in spreads) / len(spreads)) if spreads else None,
    }
    thr = entry_threshold_bps(cfg, "BTC")
    capital = float(cfg["capital_usd"])
    risk = RiskState(cfg)
    cash = capital
    peak = capital
    max_dd = 0.0
    pos = None
    trades = []
    leg_ntl = per_venue_notional(cfg) / 2.0
    cost_bps = max(EXPIRY_ROUND_TRIP_BPS, round_trip_hurdle_bps(cfg, None))

    def realized(position, px_perp, px_exp) -> float:
        qty = position["qty"]
        if position["dir"] == "long_perp":
            return (px_perp - position["perp"]) * qty + (position["expiry"] - px_exp) * qty
        return (position["perp"] - px_perp) * qty + (px_exp - position["expiry"]) * qty

    def mark(px_perp, px_exp) -> float:
        nonlocal peak, max_dd
        equity = cash
        if pos:
            equity += realized(pos, px_perp, px_exp)
        if equity > peak:
            peak = equity
        if peak:
            max_dd = max(max_dd, (peak - equity) / peak)
        risk.observe_equity(equity)
        return equity

    def close(position, bar, reason: str) -> None:
        nonlocal cash, pos
        cash += realized(position, bar["perp"], bar["expiry"])
        position["exit"] = bar["spread_bps"]
        position["reason"] = reason
        trades.append(position)
        pos = None

    for b in bars:
        ts, sp = b["ts"], b["spread_bps"]
        equity = mark(b["perp"], b["expiry"])
        if pos and (risk.hard_circuit or equity - capital <= -0.008 * capital):
            close(pos, b, "hard_circuit" if risk.hard_circuit else "mtm_stop")
            continue
        if pos:
            age_h = (ts - pos["opened"]) / 3_600_000.0
            reason = None
            if age_h >= 48:
                reason = "hard_hold_cap"
            elif age_h >= 24:
                reason = "max_hold_cap"
            elif abs(sp) <= 4:
                reason = "converged"
            if reason:
                close(pos, b, reason)
            continue
        if risk.can_open()[0] and abs(sp) >= thr:
            qty = leg_ntl / max(b["perp"], b["expiry"])
            fee = qty * b["perp"] * cost_bps / 10000.0
            cash -= fee
            pos = {
                "opened": ts,
                "dir": "long_perp" if sp < 0 else "short_perp",
                "perp": b["perp"],
                "expiry": b["expiry"],
                "qty": qty,
                "entry": sp,
                "fees": -fee,
                "reason": "",
            }
    if pos and bars:
        close(pos, bars[-1], "eod_flatten")
    end_equity = cash
    pnl = end_equity - capital
    reached = bool(spreads) and (abs(min(spreads)) >= thr or max(spreads) >= thr)
    conclusion = (
        f"BTC OKX perp vs {pack.get('expiry_inst')} hourly mid mean {_fmt(stats['mean'])}, "
        f"median {_fmt(stats['median'])}, min {_fmt(stats['min'])} (negative extreme only), "
        f"max {_fmt(stats['max'])} (positive extreme). "
        f"{'A side reached' if reached else 'Neither side reached'} the {thr:.0f} bps entry. "
        f"Round trip charged at {cost_bps:.0f} bps (four OKX taker legs plus 8 bps slip), not maker fees. "
        f"Hold is 24h/48h, not to expiry. Trades {len(trades)}. Not a 30% annualized claim."
    )
    report = {
        "strategy": "okx_perp_vs_expiry",
        "coin": "BTC",
        "directional": False,
        "skipped": False,
        "not_live_trading": True,
        "window": {
            "start_ms": pack.get("start_ms"),
            "end_ms": pack.get("end_ms"),
            "days": 30,
            "cache": "backtest/data/btc_okx_perp_expiry_30d.json",
            "refreshed": False,
            "window_bjt": pack.get("window_bjt"),
            "expiry_inst": pack.get("expiry_inst"),
            "perp_inst": pack.get("perp_inst"),
        },
        "sample": {"matched_hourly_bars": len(bars), "okx_funding_events": len(pack.get("okx_funding") or []), "hl_funding_events": 0, "okx_interval_hours": None, "okx_interval_source": "expiry_has_no_funding"},
        "costs": {
            "taker_four_leg_bps": 20.0,
            "slip_buffer_bps": 8.0,
            "entry_hurdle_bps": cost_bps,
            "maker_not_used": True,
            "basis_entry_threshold_bps": thr,
            "note": "Both legs are OKX. Inverse BTC-USD futures were not used. One this_month USD_UM contract, not a rolled series.",
        },
        "spread_stats_bps": stats,
        "known_next_settlement": {"max_best_edge_bps": None, "hl_hourly_times_8_used": False, "scored": "no HL leg"},
        "ex_post_funding": {"full_sample": {}, "last_7d": {}, "max_rolling_24h_best_static_bps": None},
        "performance": {
            "end_equity": end_equity,
            "pnl": pnl,
            "pnl_pct_on_capital": pnl / capital * 100.0,
            "fees": sum(t["fees"] for t in trades),
            "funding": 0.0,
            "price_pnl": pnl - sum(t["fees"] for t in trades),
            "max_drawdown_pct": max_dd * 100.0,
            "trades": len(trades),
            "entered": len(trades) > 0,
            "soft_circuit": risk.soft_circuit,
            "hard_circuit": risk.hard_circuit,
            "hard_reason": risk.hard_reason,
        },
        "shared_risk": {
            "capital_usd": capital,
            "leverage": float(cfg["leverage"]),
            "leverage_cap": float(cfg["leverage_cap"]),
            "soft_drawdown_pct": float(cfg["risk"]["soft_drawdown_pct"]),
            "hard_drawdown_pct": float(cfg["risk"]["hard_drawdown_pct"]),
            "daily_loss_pct": float(cfg["risk"]["daily_loss_pct"]),
            "single_trade_loss_pct_of_capital": float(cfg["risk"]["single_trade_loss_pct_of_capital"]),
            "patient_exempt_from_24h_48h": False,
        },
        "conclusion": conclusion,
        "trades": trades,
        "supports_30pct_annualized": False,
        "limitations": [
            "Hourly closes are not executable books.",
            "The dated contract is BTC-USD_UM-261225 only. A 30-day window is not a continuous rolled future.",
            "Inverse BTC-USD futures were excluded because the payoff is not the linear USDT perp.",
            "Hold is 24h/48h, so the backtest does not carry the basis to expiry.",
            format_times(int(pack["start_ms"]))["bjt"] + " to " + format_times(int(pack["end_ms"]))["bjt"] if pack.get("start_ms") else "",
        ],
    }
    if write:
        out_dir = Path(reports_dir) if reports_dir else root / "paper" / "reports"
        out_dir.mkdir(parents=True, exist_ok=True)
        md = [
            "# Backtest `okx_perp_vs_expiry`",
            "",
            "OKX USDT linear perp versus one OKX USD_UM dated future. Not the HL hedge. Not directional grid/MA.",
            "",
            f"- cache `{report['window']['cache']}`",
            f"- instruments {pack.get('perp_inst')} vs {pack.get('expiry_inst')}",
            f"- Beijing window {pack.get('window_bjt')}",
            f"- bars {len(bars)}",
            f"- entry {thr:.0f} bps, round-trip cost {cost_bps:.0f} bps, hold 24h/48h",
            "",
            f"- mean {_fmt(stats['mean'])}, median {_fmt(stats['median'])}, min {_fmt(stats['min'])}, max {_fmt(stats['max'])}",
            "min is the negative extreme only. max is the positive extreme.",
            "",
            f"- trades {len(trades)}, end equity {end_equity:.4f}, pnl {pnl:.4f}, max drawdown {max_dd * 100:.4f}%",
            f"- soft {risk.soft_circuit}, hard {risk.hard_circuit} {risk.hard_reason}",
            "",
            conclusion,
            "",
            "This sample is not a 30% annualized claim.",
            "",
        ]
        (out_dir / "backtest_okx_perp_vs_expiry.md").write_text("\n".join(md), encoding="utf-8")
        (out_dir / "backtest_okx_perp_vs_expiry.json").write_text(json.dumps(report, indent=2, default=str), encoding="utf-8")
        report["_wrote"] = str(out_dir / "backtest_okx_perp_vs_expiry.md")
    return report
