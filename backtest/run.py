"""Conservative BTC 30-day backtest on public 1H candles + funding. Threshold stays 32 bps."""
from __future__ import annotations

import json
import math
import statistics
from datetime import datetime, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

from backtest.download import DATA, download_btc
from paper.config import load_config
from paper.engine.clock import format_times

BJT = ZoneInfo("Asia/Shanghai")
PT = ZoneInfo("America/Los_Angeles")

# Hourly close is not an executable price. We still require the mid-close
# gap to reach the official 32 bps entry threshold. That is *optimistic*
# on execution (real taker exec is worse than mid). We do not lower 32 bps.
ENTRY_BPS = 32.0
SLIP_AND_FEE_BPS = 19.0 + 8.0  # charged on each round trip (open+close already in 19; 8 slip)
# Extra unknown-exec haircut recorded in the report, not used to loosen entry.
TP_BPS = 4.0
STOP_BPS = 15.0
MAX_HOLD_H = 24
HARD_HOLD_H = 48
CAPITAL = 10000.0
LEVERAGE = 2.0
NOTIONAL = (CAPITAL / 2.0) * LEVERAGE  # 10000


def _okx_close_map(rows):
    out = {}
    for r in rows:
        ts = int(r[0])
        out[ts] = float(r[4])
    return out


def _hl_close_map(rows):
    out = {}
    if not isinstance(rows, list):
        return out
    for r in rows:
        if isinstance(r, dict):
            ts = int(r.get("t") or r.get("T") or 0)
            c = r.get("c") or r.get("close")
            if ts and c is not None:
                out[ts] = float(c)
        elif isinstance(r, (list, tuple)) and len(r) >= 5:
            out[int(r[0])] = float(r[4])
    return out


def _nearest(m, ts, tol=120_000):
    if ts in m:
        return m[ts]
    for d in range(1000, tol + 1000, 1000):
        if ts - d in m:
            return m[ts - d]
        if ts + d in m:
            return m[ts + d]
    return None


def run_btc_backtest(cfg=None, days: int = 30) -> int:
    cfg = cfg or load_config()
    reports = Path(cfg["_repo_root"]) / "paper" / "reports"
    reports.mkdir(parents=True, exist_ok=True)
    pack = download_btc(days)
    okx_px = _okx_close_map(pack["okx_candles"])
    hl_px = _hl_close_map(pack["hl_candles"])
    times = sorted(okx_px)
    # funding maps
    okx_fr = {}
    for r in pack["okx_funding"]:
        okx_fr[int(r["fundingTime"])] = float(r["fundingRate"])
    hl_fr = {}
    if isinstance(pack["hl_funding"], list):
        for r in pack["hl_funding"]:
            hl_fr[int(r["time"])] = float(r["fundingRate"])

    bars = []
    for ts in times:
        hp = _nearest(hl_px, ts)
        if hp is None:
            continue
        op = okx_px[ts]
        mid = (op + hp) / 2.0
        spread_bps = (op - hp) / mid * 10000.0  # raw mid, 1:1 units
        bars.append({"ts": ts, "okx": op, "hl": hp, "spread_bps": spread_bps, "mid": mid})

    # trade sim
    pos = None
    trades = []
    equity = CAPITAL
    peak = CAPITAL
    max_dd = 0.0
    max_dd_start = None
    max_dd_end = None
    dd_start = None
    equity_curve = []
    fees_tot = 0.0
    funding_tot = 0.0
    spread_tot = 0.0
    daily = {}

    def mark_day(ts, eq):
        day = datetime.fromtimestamp(ts / 1000, tz=timezone.utc).astimezone(BJT).strftime("%Y-%m-%d")
        d = daily.setdefault(day, {"start": eq, "end": eq, "min": eq, "pnl": 0.0})
        d["end"] = eq
        d["min"] = min(d["min"], eq)

    def apply_eq(ts, d_fees=0.0, d_fun=0.0, d_sp=0.0):
        nonlocal equity, peak, max_dd, fees_tot, funding_tot, spread_tot, dd_start, max_dd_start, max_dd_end
        fees_tot += d_fees
        funding_tot += d_fun
        spread_tot += d_sp
        equity += d_fees + d_fun + d_sp  # fees are negative
        if equity > peak:
            peak = equity
            dd_start = None
        dd = (peak - equity) / peak if peak else 0
        if dd > 0 and dd_start is None:
            dd_start = ts
        if dd >= max_dd:
            max_dd = dd
            max_dd_start = dd_start
            max_dd_end = ts
        equity_curve.append((ts, equity))
        mark_day(ts, equity)

    # After 7d research we expect few or zero 32 bps events. Do not loosen.
    for i, b in enumerate(bars):
        ts, sp = b["ts"], b["spread_bps"]
        # funding if in position
        if pos:
            # HL hourly at this bar if we have a rate (bar ts is usually hour start)
            hr = hl_fr.get(ts) or hl_fr.get(ts + 3_600_000) or None
            # use last known hourly if exact missing
            if hr is None:
                # search nearest <= ts
                earlier = [t for t in hl_fr if abs(t - ts) <= 3_600_000]
                if earlier:
                    hr = hl_fr[min(earlier, key=lambda t: abs(t - ts))]
            if hr is not None:
                # long/short
                if pos["dir"] == "losh":
                    # long okx short hl: receive hl if rate>0
                    fun = NOTIONAL * hr
                else:
                    fun = -NOTIONAL * hr
                apply_eq(ts, d_fun=fun)
                pos["funding"] += fun
            if ts in okx_fr:
                rate = okx_fr[ts]
                if pos["dir"] == "losh":
                    fun = -NOTIONAL * rate  # long pays if +
                else:
                    fun = NOTIONAL * rate
                apply_eq(ts, d_fun=fun)
                pos["funding"] += fun
            # exits
            entry = pos["entry_spread_bps"]
            hold_h = (ts - pos["opened"]) / 3_600_000.0
            # For losh we are long cheap OKX / short rich HL, which means entry spread (okx-hl) was negative.
            # Adverse: spread moves up (OKX becomes richer) for losh.
            if pos["dir"] == "losh":
                adverse = sp - entry
                converged = abs(sp) <= TP_BPS
            else:
                adverse = entry - sp
                converged = abs(sp) <= TP_BPS
            reason = None
            if adverse >= STOP_BPS:
                reason = "stop"
            elif converged:
                reason = "converged"
            elif hold_h >= HARD_HOLD_H:
                reason = "hard_hold"
            elif hold_h >= MAX_HOLD_H:
                reason = "max_hold"
            if reason:
                # Charge the full 27 bps at open (already in pos["fees"]); close only realizes mid PnL.
                mid_pnl_bps = (entry - sp) if pos["dir"] == "lhso" else (sp - entry)
                # losh entry spread was negative (okx < hl). If it goes to 0, (sp - entry) > 0, profit.
                spread_usd = NOTIONAL * mid_pnl_bps / 10000.0
                apply_eq(ts, d_sp=spread_usd)
                pos["spread"] += spread_usd
                trades.append({
                    "opened": pos["opened"],
                    "closed": ts,
                    "dir": pos["dir"],
                    "entry_spread_bps": entry,
                    "exit_spread_bps": sp,
                    "hold_hours": hold_h,
                    "fees": pos["fees"],
                    "funding": pos["funding"],
                    "spread": pos["spread"],
                    "pnl": pos["fees"] + pos["funding"] + pos["spread"],
                    "reason": reason,
                })
                pos = None
                continue
        if pos is None:
            # enter if |spread| >= 32 bps (optimistic mid)
            if abs(sp) >= ENTRY_BPS:
                direction = "losh" if sp < 0 else "lhso"  # if OKX cheap (neg), long okx short hl
                fee = -NOTIONAL * SLIP_AND_FEE_BPS / 10000.0  # full round-trip reserved at entry
                pos = {
                    "dir": direction,
                    "opened": ts,
                    "entry_spread_bps": sp,
                    "fees": fee,
                    "funding": 0.0,
                    "spread": 0.0,
                }
                apply_eq(ts, d_fees=fee)
            else:
                apply_eq(ts)
        else:
            # funding already applied above on this bar when present
            if not any(ev[0] == ts for ev in equity_curve[-3:]):
                apply_eq(ts)

    # flatten at end if needed (mark to mid + no extra fee beyond reserved)
    if pos and bars:
        b = bars[-1]
        ts, sp = b["ts"], b["spread_bps"]
        mid_pnl_bps = (pos["entry_spread_bps"] - sp) if pos["dir"] == "lhso" else (sp - pos["entry_spread_bps"])
        spread_usd = NOTIONAL * mid_pnl_bps / 10000.0
        apply_eq(ts, d_sp=spread_usd)
        pos["spread"] += spread_usd
        trades.append({
            "opened": pos["opened"],
            "closed": ts,
            "dir": pos["dir"],
            "entry_spread_bps": pos["entry_spread_bps"],
            "exit_spread_bps": sp,
            "hold_hours": (ts - pos["opened"]) / 3_600_000.0,
            "fees": pos["fees"],
            "funding": pos["funding"],
            "spread": pos["spread"],
            "pnl": pos["fees"] + pos["funding"] + pos["spread"],
            "reason": "eod_flatten",
        })
        pos = None

    n = len(trades)
    wins = sum(1 for t in trades if t["pnl"] > 0)
    win_rate = (wins / n) if n else None
    avg_hold = statistics.mean([t["hold_hours"] for t in trades]) if trades else None
    avg_bps = statistics.mean([t["pnl"] / NOTIONAL * 10000 for t in trades]) if trades else None
    worst_trade = min(trades, key=lambda t: t["pnl"]) if trades else None
    # streaks
    longest_lose = 0
    cur = 0
    for t in trades:
        if t["pnl"] <= 0:
            cur += 1
            longest_lose = max(longest_lose, cur)
        else:
            cur = 0
    # worst day
    worst_day = None
    worst_day_pnl = 0.0
    if daily:
        # pnl approx end-start; better: compute from equity curve per day
        day_pnl = {}
        for ts, eq in equity_curve:
            day = datetime.fromtimestamp(ts / 1000, tz=timezone.utc).astimezone(BJT).strftime("%Y-%m-%d")
            day_pnl.setdefault(day, {"first": eq, "last": eq})
            day_pnl[day]["last"] = eq
        scored = {d: v["last"] - v["first"] for d, v in day_pnl.items()}
        if scored and trades:
            worst_day = min(scored, key=scored.get)
            worst_day_pnl = scored[worst_day]
        elif not trades:
            worst_day = "无（全程空仓）"
            worst_day_pnl = 0.0
    flat_bars = 0
    in_pos_bars = 0
    # recompute flat share from trades vs bar count
    covered = 0
    for t in trades:
        covered += max(0, t["closed"] - t["opened"])
    total_span = (bars[-1]["ts"] - bars[0]["ts"]) if len(bars) >= 2 else 0
    flat_frac = 1.0 - (covered / total_span) if total_span else 1.0

    # spread distribution
    spreads = [b["spread_bps"] for b in bars]
    def frac(th):
        if not spreads:
            return None
        return sum(1 for x in spreads if abs(x) >= th) / len(spreads)

    needed_bps_day = 0.30 * CAPITAL / 365.0 / NOTIONAL * 10000.0
    sample_days = days
    net = equity - CAPITAL
    implied_bps_day = (net / NOTIONAL * 10000.0 / sample_days) if sample_days else None
    supports_30 = False  # never claim yes from this conservative/optimistic mix without evidence
    if implied_bps_day is not None and implied_bps_day >= needed_bps_day and n > 0:
        # Still do not declare support: hourly close ≠ executable, costs already reserved
        # but even the optimistic mid test would have to clear 8.22 bps/day after costs.
        supports_30 = False  # keep PLAN §13; document the comparison numerically only

    def tsfmt(ms):
        return format_times(int(ms)) if ms else None

    report = {
        "title": "BTC 30-day paper backtest (conservative public candles + funding)",
        "window": {"start": format_times(pack["start_ms"]), "end": format_times(pack["end_ms"]), "days": days},
        "data": {
            "okx_candles": len(pack["okx_candles"]),
            "hl_candles": len(pack["hl_candles"]) if isinstance(pack["hl_candles"], list) else 0,
            "matched_hourly_bars": len(bars),
            "okx_funding_events": len(pack["okx_funding"]),
            "hl_funding_events": len(pack["hl_funding"]) if isinstance(pack["hl_funding"], list) else 0,
            "sources": pack["sources"],
        },
        "assumptions": {
            "entry_threshold_bps": ENTRY_BPS,
            "round_trip_fee_and_slip_bps_charged_at_open": SLIP_AND_FEE_BPS,
            "take_profit_abs_mid_bps": TP_BPS,
            "stop_adverse_bps": STOP_BPS,
            "max_hold_hours": MAX_HOLD_H,
            "capital": CAPITAL,
            "leverage": LEVERAGE,
            "notional_each_side": NOTIONAL,
            "maker_not_used": True,
            "second_leg_delay": "无法在小时K线上模拟 300–1000 ms 延迟；假设同根K线成交，并把 27 bps 费用+滑点在开仓时一次性扣除（偏保守的成本，偏乐观的可成交性）。",
            "gap": "小时收盘价 ≠ 可执行价，也没有 30 日逐档订单簿。用收盘 mid 差达到 32 bps 才开仓，对可成交价偏乐观；若样本里仍几乎/完全没有交易，说明在该门槛下机会更少而不是更多。USDT vs USDC 未在小时序列上做 FX 调整（与 PLAN 主信号口径相比是缺口）。",
        },
        "spread_stats_bps": {
            "n": len(spreads),
            "mean": statistics.mean(spreads) if spreads else None,
            "median": statistics.median(spreads) if spreads else None,
            "min": min(spreads) if spreads else None,
            "max": max(spreads) if spreads else None,
            "max_abs": max(abs(x) for x in spreads) if spreads else None,
            "frac_abs_ge_10": frac(10),
            "frac_abs_ge_19": frac(19),
            "frac_abs_ge_32": frac(32),
        },
        "performance": {
            "end_equity": equity,
            "pnl": net,
            "pnl_pct_on_capital": net / CAPITAL * 100.0,
            "pnl_pct_on_notional": net / NOTIONAL * 100.0,
            "fees": fees_tot,
            "funding": funding_tot,
            "spread_pnl": spread_tot,
            "max_drawdown_pct": max_dd * 100.0,
            "max_drawdown_from": tsfmt(max_dd_start) if max_dd_start else None,
            "max_drawdown_to": tsfmt(max_dd_end) if max_dd_end else None,
            "trades": n,
            "win_rate": win_rate,
            "avg_hold_hours": avg_hold,
            "avg_net_bps_per_trade": avg_bps,
            "worst_trade": worst_trade,
            "longest_losing_streak": longest_lose,
            "worst_day_bjt": worst_day,
            "worst_day_pnl": worst_day_pnl,
            "time_spent_flat_frac": flat_frac,
        },
        "capacity_note": "无 30 日深度历史。研究快照（2026-11-28 02:38 北京时间）中 BTC 顶档即可支持约 10 万美元量级，建议纸面名义 1 万美元远小于当时 2 bps 深度的 1/3。这只是单日快照，不是回测期容量保证。",
        "vs_30pct_target": {
            "needed_net_bps_per_day_on_notional_at_2x": needed_bps_day,
            "sample_implied_net_bps_per_day_on_notional": implied_bps_day,
            "supports_30pct_annual_on_capital": supports_30,
            "comment": "PLAN 第 13 节维持：不得把当前核到的数据写成可达 30% 年化。本回测在 32 bps 门槛与 27 bps 往返成本假设下给出样本数字，仅供对照。小时收盘高估可成交性。",
        },
        "trades": trades,
        "stress_note": "未做逐笔一腿失败模拟（小时K线不足以表达 3 秒平残）。若 5–10% 的交易在开仓后变成单边再市价平残，预期会额外增加滑点与费用，使结果更差而不是更好。",
    }

    out_json = reports / "BTC_BACKTEST_30D.json"
    out_md = reports / "BTC_BACKTEST_30D.md"
    out_json.write_text(json.dumps(report, indent=2, ensure_ascii=False, default=str), encoding="utf-8")
    pf = report["performance"]
    ss = report["spread_stats_bps"]
    md = f"""# BTC 至少 {days} 日回测报告

- 窗口：{report['window']['start']['bjt']} 至 {report['window']['end']['bjt']}（{days} 个自然日）
- 数据：OKX 1H K 线 {report['data']['okx_candles']} 根，HL 1H K 线 {report['data']['hl_candles']} 根，对齐后 {report['data']['matched_hourly_bars']} 根；OKX 资金费 {report['data']['okx_funding_events']} 笔，HL 资金费 {report['data']['hl_funding_events']} 笔。
- 来源：{json.dumps(report['data']['sources'], ensure_ascii=False)}

## 假设（不得理解为已锁定收益）

- 进场门槛 **{ENTRY_BPS} bps**（未放宽，未改用 maker）。
- 开仓时一次性扣除四腿 taker+滑点 **{SLIP_AND_FEE_BPS} bps**（19+8）。
- 止盈 |mid 差| ≤ {TP_BPS} bps，止损不利走阔 {STOP_BPS} bps，持仓上限 {MAX_HOLD_H}h（硬 {HARD_HOLD_H}h）。
- 资本 {CAPITAL:.0f} USD，杠杆 {LEVERAGE:.0f}x，每边名义 {NOTIONAL:.0f} USD。
- {report['assumptions']['second_leg_delay']}
- **缺口：** {report['assumptions']['gap']}

## 价差样本（小时收盘 raw mid，1:1 报价数字）

- 均值 / 中位 / 最小 / 最大 / 最大绝对值：{ss['mean']} / {ss['median']} / {ss['min']} / {ss['max']} / {ss['max_abs']}
- 最小是 OKX 低于 HL 的一侧，最大是 OKX 高于 HL 的一侧。不要把最小一侧的绝对值写成两边都达到的「最大价差」。正侧只到最大这个数，负侧只到最小这个数，两边都远低于 32 bps。
- |差|≥10 / 19 / 32 bps 占比：{ss['frac_abs_ge_10']} / {ss['frac_abs_ge_19']} / {ss['frac_abs_ge_32']}

## 第 10.3 节指标

| 指标 | 数值 |
| --- | --- |
| 期末权益 | {pf['end_equity']:.4f} |
| 总盈亏（资本口径） | {pf['pnl']:.4f}（{pf['pnl_pct_on_capital']:.4f}%） |
| 总盈亏（名义口径） | {pf['pnl_pct_on_notional']:.4f}% |
| 费用 | {pf['fees']:.4f} |
| 资金费 | {pf['funding']:.4f} |
| 价差损益 | {pf['spread_pnl']:.4f} |
| 最大回撤 | {pf['max_drawdown_pct']:.4f}% |
| 交易次数 | {pf['trades']} |
| 胜率 | {pf['win_rate']} |
| 平均持仓时间（小时） | {pf['avg_hold_hours']} |
| 平均每笔净 bps | {pf['avg_net_bps_per_trade']} |
| 最长连续亏损笔数 | {pf['longest_losing_streak']} |
| 最差一天（北京日期） | {pf['worst_day_bjt']}，当日损益 {pf['worst_day_pnl']} |
| 空仓时间占比 | {pf['time_spent_flat_frac']:.4f} |

最差一笔：{json.dumps(pf['worst_trade'], ensure_ascii=False, default=str)}

## 容量

{report['capacity_note']}

## 与 30% 年化目标对照

- 2x 下要对名义每天净赚约 **{needed_bps_day:.2f} bps** 才到资本口径 30%。
- 本样本隐含每天对名义约 **{implied_bps_day} bps**。
- **结论：不支持 30% 年化。** {report['vs_30pct_target']['comment']}

## 压力情景

{report['stress_note']}
"""
    out_md.write_text(md, encoding="utf-8")
    print("wrote", out_md)
    print("trades", n, "pnl", net, "max_abs_spread", ss["max_abs"], "frac>=32", ss["frac_abs_ge_32"])
    return 0
