"""Paper loop, replay, heartbeats. No 24h autostart. No live orders."""
from __future__ import annotations

import json
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any
from zoneinfo import ZoneInfo

from paper.config import active_coins, load_config, planned_notional, repo_path, symbol_spec
from paper.data import okx_public
from paper.data.httputil import ping
from paper.engine.clock import Clock, format_times
from paper.engine.execution import ExecutionSim
from paper.engine.funding import crossed_hl_hour, crossed_okx_settlement, hl_payment_usdc, okx_payment_usdt
from paper.engine.logging_io import append_equity, append_jsonl, append_signal, load_state, stamp_row, write_state
from paper.engine.portfolio import Portfolio
from paper.engine.risk import RiskState
from paper.engine.signals import (
    Decision,
    Snapshot,
    evaluate_entry,
    evaluate_exit,
    exec_lhso_bps,
    exec_losh_bps,
    quote_freshness_ms,
)
from paper.engine.snapshots import PublicMarketCache, fetch_live_snapshots, hl_tiers_for_coin
from paper.engine.universe import is_banned_from_cfg
from paper.strategies.registry import create_strategy, resolve_strategy_name

BJT = ZoneInfo("Asia/Shanghai")


class PaperEngine:
    def __init__(
        self,
        cfg: dict | None = None,
        *,
        clock: Clock | None = None,
        exec_sim: ExecutionSim | None = None,
        log_dir: Path | None = None,
        fail_second_leg: bool = False,
    ) -> None:
        self.cfg = cfg or load_config()
        self.clock = clock or Clock()
        self.portfolio = Portfolio(self.cfg)
        self.risk = RiskState(self.cfg)
        self.exec = exec_sim or ExecutionSim(self.cfg, fail_second_leg=fail_second_leg)
        root = Path(self.cfg["_repo_root"])
        paths = self.cfg["paths"]
        base = log_dir if log_dir is not None else root
        # If log_dir is provided, use it as a sandbox for state/logs
        if log_dir is not None:
            self.state_path = log_dir / "state.json"
            self.events_path = log_dir / "events.jsonl"
            self.equity_path = log_dir / "equity.csv"
            self.signals_path = log_dir / "signals.csv"
        else:
            self.state_path = root / paths["state"]
            self.events_path = root / paths["events"]
            self.equity_path = root / paths["equity"]
            self.signals_path = root / paths["signals"]
        self.prev_ms = self.clock.now_ms()
        self.last_okx_tiers: dict[str, list] = {}
        self.last_hl_tiers: dict[str, list] = {}
        self.last_usdc = 1.0
        self.confirm_buf: dict[str, list[Decision]] = {}
        self.market_cache = PublicMarketCache(self.cfg)
        self._last_snaps: dict[str, Snapshot] = {}
        self.strategy_name = resolve_strategy_name(self.cfg)
        self.strategy = create_strategy(self.strategy_name, self.cfg)
        self._strategy_started = False
        self._load()

    def _load(self) -> None:
        st = load_state(self.state_path)
        if not st:
            return
        if st.get("portfolio"):
            self.portfolio.load(st["portfolio"])
        if st.get("risk"):
            self.risk.load(st["risk"])
        self.prev_ms = int(st.get("prev_ms") or self.prev_ms)

    def _persist(self) -> None:
        write_state(
            self.state_path,
            {
                "prev_ms": self.clock.now_ms(),
                "portfolio": self.portfolio.to_dict(),
                "risk": self.risk.to_dict(),
            },
        )

    def event(self, typ: str, **kw: Any) -> None:
        ts = self.clock.now_ms()
        append_jsonl(self.events_path, stamp_row(ts, {"type": typ, **kw}))

    def marked_equity(self, snaps: dict[str, Snapshot] | None = None) -> float:
        snaps = snaps if snaps is not None else self._last_snaps
        return self.portfolio.equity(self.last_usdc, snaps)

    def log_equity(self, snaps: dict[str, Snapshot] | None = None) -> None:
        ts = self.clock.now_ms()
        snaps = snaps if snaps is not None else self._last_snaps
        eq = self.marked_equity(snaps)
        unreal = self.portfolio.unrealized_spread_usdt(snaps, self.last_usdc)
        t = format_times(ts)
        append_equity(
            self.equity_path,
            {
                "ts_ms": ts,
                "bjt": t["bjt"],
                "pt": t["pt"],
                "utc": t["utc"],
                "equity": f"{eq:.8f}",
                "fees": f"{self.portfolio.fees:.8f}",
                "funding": f"{self.portfolio.funding:.8f}",
                "spread_pnl": f"{self.portfolio.spread_pnl:.8f}",
                "unrealized": f"{unreal:.8f}",
                "okx_usdt": f"{self.portfolio.okx_usdt:.8f}",
                "hl_usdc": f"{self.portfolio.hl_usdc:.8f}",
                "usdc_usdt": self.last_usdc,
                "n_positions": len(self.portfolio.positions),
                "soft_circuit": self.risk.soft_circuit,
                "hard_circuit": self.risk.hard_circuit,
            },
        )

    def log_signal(self, coin: str, dec: Decision) -> None:
        ts = self.clock.now_ms()
        t = format_times(ts)
        d = dec.details or {}
        append_signal(
            self.signals_path,
            {
                "ts_ms": ts,
                "bjt": t["bjt"],
                "coin": coin,
                "action": dec.action,
                "reason": dec.reason,
                "exec_losh_bps": d.get("exec_losh_bps"),
                "exec_lhso_bps": d.get("exec_lhso_bps"),
                "edge_losh_bps": d.get("edge_losh_bps"),
                "edge_lhso_bps": d.get("edge_lhso_bps"),
                "threshold_bps": d.get("threshold_bps"),
                "details": d,
            },
        )

    def apply_funding(self, snaps: dict[str, Snapshot]) -> None:
        now = self.clock.now_ms()
        prev = self.prev_ms
        hl_hours = crossed_hl_hour(prev, now)
        for coin, pos in list(self.portfolio.positions.items()):
            snap = snaps.get(coin)
            if not snap:
                continue
            qty = float(pos["qty"])
            # sides
            if pos["direction"] == "losh":
                okx_side, hl_side = "long", "short"
            else:
                okx_side, hl_side = "short", "long"
            if crossed_okx_settlement(prev, now, snap.okx_funding_time_ms) and snap.okx_funding_rate is not None and snap.okx_mark:
                px = snap.okx_mark
                amt = okx_payment_usdt(qty, px, snap.okx_funding_rate, okx_side)
                self.portfolio.apply_funding("okx", amt)
                pos["funding"] = float(pos.get("funding") or 0.0) + amt
                self.event("funding_okx", coin=coin, amount=amt, rate=snap.okx_funding_rate, mark=px)
            for ht in hl_hours:
                rate = snap.hl_funding_hourly or 0.0
                oracle = snap.hl_oracle or snap.hl_mid
                amt = hl_payment_usdc(qty, oracle, rate, hl_side)
                self.portfolio.apply_funding("hl", amt)
                fx = self.last_usdc or 1.0
                pos["funding"] = float(pos.get("funding") or 0.0) + amt * fx
                self.event("funding_hl", coin=coin, amount=amt, rate=rate, oracle=oracle, hour_ms=ht)
        self.prev_ms = now

    def _mark_spread_move(self, snap: Snapshot, pos: dict) -> None:
        # optional intra-hold marking is not realized until close
        return

    def close_position(self, snap: Snapshot, reason: str) -> None:
        pos = self.portfolio.positions.get(snap.coin)
        if not pos:
            return
        qty = float(pos["qty"])
        direction = pos["direction"]
        res = self.exec.close_hedge(snap, direction, qty)
        for ev in res.events:
            self.event("exec", coin=snap.coin, **ev)
        if res.okx and res.okx.ok:
            self.portfolio.charge_fee("okx", res.okx.fee)
        if res.hl and res.hl.ok:
            self.portfolio.charge_fee("hl", res.hl.fee)
        # realized spread: compare entry vs exit prices, coin-equal
        # losh: long okx (entry buy okx, exit sell okx); short hl (entry sell hl, exit buy hl)
        if res.ok and res.okx and res.hl and pos.get("okx_entry_px") and pos.get("hl_entry_px"):
            if direction == "losh":
                okx_pnl = (res.okx.px - pos["okx_entry_px"]) * qty
                hl_pnl = (pos["hl_entry_px"] - res.hl.px) * qty
            else:
                okx_pnl = (pos["okx_entry_px"] - res.okx.px) * qty
                hl_pnl = (res.hl.px - pos["hl_entry_px"]) * qty
            # hl_pnl is in USDC; convert
            fx = self.last_usdc or 1.0
            spread = okx_pnl + hl_pnl * fx
            # cash already changes from... we didn't move cash on open except fees.
            # Model: margin stays, PnL is applied to the respective wallets at close.
            self.portfolio.okx_usdt += okx_pnl
            self.portfolio.hl_usdc += hl_pnl
            self.portfolio.note_spread(spread)
        self.portfolio.positions.pop(snap.coin, None)
        self.event("close", coin=snap.coin, reason=reason, result=res.reason, ok=res.ok)

    def try_open(self, snap: Snapshot, dec: Decision) -> None:
        ok, why = self.risk.can_open()
        if not ok:
            self.event("skip_open", coin=snap.coin, reason=why)
            return
        ok, why = self.portfolio.can_add(snap.coin)
        if not ok:
            self.event("skip_open", coin=snap.coin, reason=why)
            return
        if is_banned_from_cfg(snap.coin, self.cfg):
            self.event("skip_open", coin=snap.coin, reason="blacklist")
            return
        okx_tiers = self.last_okx_tiers.get(snap.coin) or []
        hl_tiers = self.last_hl_tiers.get(snap.coin) or []
        qty, buf_info = self.portfolio.size_for_hedge(
            snap.coin,
            snap.okx_mark or snap.okx_mid,
            snap.hl_oracle or snap.hl_mid,
            okx_tiers,
            hl_tiers,
            self.last_usdc,
        )
        if qty <= 0:
            self.event("skip_open", coin=snap.coin, reason="liq_buffer_or_qty", info=buf_info)
            return
        direction = "losh" if dec.action == "enter_losh" else "lhso"
        res = self.exec.open_hedge(snap, direction, qty)
        for ev in res.events:
            self.event("exec", coin=snap.coin, **ev)
        if not res.ok:
            # fees on any attempted fills / flatten
            if res.okx and res.okx.fee:
                self.portfolio.charge_fee("okx", res.okx.fee)
            if res.hl and res.hl.fee:
                self.portfolio.charge_fee("hl", res.hl.fee)
            self.event("open_aborted", coin=snap.coin, reason=res.reason)
            return
        assert res.okx and res.hl
        self.portfolio.charge_fee("okx", res.okx.fee)
        self.portfolio.charge_fee("hl", res.hl.fee)
        entry_exec = exec_losh_bps(snap) if direction == "losh" else exec_lhso_bps(snap)
        self.portfolio.positions[snap.coin] = {
            "direction": direction,
            "qty": qty,
            "opened_ms": self.clock.now_ms(),
            "entry_exec_bps": entry_exec,
            "okx_entry_px": res.okx.px,
            "hl_entry_px": res.hl.px,
            "fees": float(res.okx.fee or 0.0) + float(res.hl.fee or 0.0),
            "funding": 0.0,
        }
        self.event("open", coin=snap.coin, direction=direction, qty=qty, entry_exec_bps=entry_exec)

    def confirm_and_maybe_open(self, snap: Snapshot, dec: Decision) -> None:
        need = int(self.cfg["risk"]["confirm_snapshots"])
        min_gap = int(self.cfg["risk"]["confirm_min_gap_ms"])
        max_gap = int(self.cfg["risk"]["confirm_max_gap_ms"])
        buf = self.confirm_buf.setdefault(snap.coin, [])
        if dec.action not in ("enter_losh", "enter_lhso"):
            self.confirm_buf[snap.coin] = []
            return
        buf.append(dec)
        # attach ts
        dec.details["_ts"] = snap.ts_ms
        if len(buf) < need:
            self.event("confirm_wait", coin=snap.coin, n=len(buf), action=dec.action)
            return
        prev, cur = buf[-2], buf[-1]
        dt = int(cur.details.get("_ts", 0)) - int(prev.details.get("_ts", 0))
        if dt < min_gap or dt > max_gap or prev.action != cur.action:
            self.confirm_buf[snap.coin] = [cur]
            self.event("confirm_reset", coin=snap.coin, dt=dt, prev=prev.action, cur=cur.action)
            return
        self.confirm_buf[snap.coin] = []
        self.try_open(snap, cur)

    def _observe_marked(self, snaps: dict[str, Snapshot], day_key: str) -> list[str]:
        eq = self.marked_equity(snaps)
        self.risk.roll_day(day_key, eq)
        events = []
        for ev in self.risk.observe_equity(eq):
            self.event(ev, equity=eq, **self.risk.to_dict())
            events.append(ev)
            if ev.startswith("hard_circuit"):
                for coin, snap in list(snaps.items()):
                    if coin in self.portfolio.positions:
                        self.close_position(snap, ev)
        return events

    def close_if_single_trade_stop(self, snaps: dict[str, Snapshot]) -> None:
        cap = float(self.cfg["capital_usd"])
        lim = float(self.cfg["risk"]["single_trade_loss_pct_of_capital"]) / 100.0 * cap
        for coin, snap in list(snaps.items()):
            if coin not in self.portfolio.positions:
                continue
            pnl = self.portfolio.trade_mark_pnl(coin, snap, self.last_usdc)
            if pnl is None:
                continue
            if pnl <= -lim:
                self.event(
                    "single_trade_stop",
                    coin=coin,
                    mark_pnl=pnl,
                    limit=-lim,
                    pct=self.cfg["risk"]["single_trade_loss_pct_of_capital"],
                )
                self.close_position(snap, "single_trade_loss")

    def step_snapshots(self, snaps: dict[str, Snapshot]) -> None:
        now = self.clock.now_ms()
        self._last_snaps = snaps
        if any(s.usdc_usdt_mid for s in snaps.values()):
            self.last_usdc = next(s.usdc_usdt_mid for s in snaps.values() if s.usdc_usdt_mid)
        day_key = datetime.fromtimestamp(now / 1000.0, tz=timezone.utc).astimezone(BJT).strftime("%Y-%m-%d")

        # Cash funding first, then mark-to-market so circuits see floating PnL.
        self.apply_funding(snaps)
        self._observe_marked(snaps, day_key)

        # Single-trade 0.8% MTM stop, then other exits, then entries.
        self.close_if_single_trade_stop(snaps)
        # Re-observe after forced closes so realized PnL updates circuits.
        self._observe_marked(snaps, day_key)

        # hl_okx_basis keeps the locked evaluate_entry / evaluate_exit path.
        # Other plugins speak Intent; the same risk checks still wrap them.
        if self.strategy_name != "hl_okx_basis":
            self._plugin_step(snaps, now)
        else:
            for coin, snap in snaps.items():
                pos = self.portfolio.positions.get(coin)
                if not pos:
                    continue
                dec = evaluate_exit(snap, self.cfg, pos, now)
                self.log_signal(coin, dec)
                if dec.action == "exit":
                    self.close_position(snap, dec.reason)

            for coin, snap in snaps.items():
                if is_banned_from_cfg(coin, self.cfg):
                    dec = Decision("reject", "blacklist", {})
                    self.log_signal(coin, dec)
                    continue
                if coin in self.portfolio.positions:
                    continue
                dec = evaluate_entry(snap, self.cfg, now_ms=now)
                self.log_signal(coin, dec)
                if dec.action in ("enter_losh", "enter_lhso"):
                    self.confirm_and_maybe_open(snap, dec)

        self.log_equity(snaps)
        self._persist()
        eq = self.marked_equity(snaps)
        self.event(
            "heartbeat",
            equity=eq,
            unrealized=self.portfolio.unrealized_spread_usdt(snaps, self.last_usdc),
            n_pos=len(self.portfolio.positions),
            soft=self.risk.soft_circuit,
            hard=self.risk.hard_circuit,
        )

    def _plugin_step(self, snaps: dict[str, Snapshot], now: int) -> None:
        """Apply plugin intents. Hedge pairs reuse the paper fill path. No live orders."""
        from paper.strategies.context import context_from_snapshots

        ctx = context_from_snapshots(
            self.cfg,
            snaps,
            self.portfolio.positions,
            self.marked_equity(snaps),
            self.last_usdc,
            now,
        )
        if not self._strategy_started:
            self.strategy.on_start(ctx)
            self._strategy_started = True
        try:
            intents = list(self.strategy.on_bar(ctx) or [])
        except Exception as exc:  # noqa: BLE001
            self.event("strategy_error", strategy=self.strategy_name, error=str(exc))
            return
        if not intents:
            for coin in snaps:
                self.log_signal(coin, Decision("flat", "no_intent", {"strategy": self.strategy_name}))
            return
        by_coin: dict[str, list] = {}
        for intent in intents:
            if is_banned_from_cfg(intent.symbol, self.cfg):
                self.event("skip_open", reason="blacklist", symbol=intent.symbol, strategy=self.strategy_name)
                continue
            coin = intent.symbol.split("-")[0]
            for name, spec in (self.cfg.get("specs") or {}).items():
                if intent.symbol in (spec.get("okx_inst_id"), spec.get("hl_coin")):
                    coin = name
                    break
            by_coin.setdefault(coin, []).append(intent)
        for coin, batch in by_coin.items():
            snap = snaps.get(coin)
            if snap is None:
                self.event("skip_open", coin=coin, reason="no_snapshot", strategy=self.strategy_name)
                continue
            okx = [i for i in batch if i.venue == "okx"]
            hl = [i for i in batch if i.venue == "hl"]
            if len(okx) == 1 and len(hl) == 1 and okx[0].side != hl[0].side:
                if okx[0].side == "buy" and hl[0].side == "sell":
                    action = "enter_losh"
                elif okx[0].side == "sell" and hl[0].side == "buy":
                    action = "enter_lhso"
                else:
                    self.event("skip_open", coin=coin, reason="bad_hedge_sides", strategy=self.strategy_name)
                    continue
                pos = self.portfolio.positions.get(coin)
                closing = False
                if pos:
                    held = pos.get("direction")
                    closing = (held == "losh" and action == "enter_lhso") or (held == "lhso" and action == "enter_losh")
                if closing:
                    self.log_signal(coin, Decision("exit", okx[0].reason, {"strategy": self.strategy_name}))
                    self.close_position(snap, okx[0].reason)
                    continue
                if pos:
                    continue
                dec = Decision(action, okx[0].reason, {"strategy": self.strategy_name, "size": okx[0].size})
                self.log_signal(coin, dec)
                self.confirm_and_maybe_open(snap, dec)
                continue
            self.event(
                "plugin_intent_not_filled",
                coin=coin,
                strategy=self.strategy_name,
                n=len(batch),
                note="single-venue intents are backtested on candles; the hedge paper loop does not invent a fill",
            )

    def poll_live(self, coins: list[str]) -> dict[str, Snapshot]:
        ts = self.clock.now_ms()
        snaps, debug = fetch_live_snapshots(coins, self.cfg, ts, self.market_cache)
        self.last_okx_tiers = dict(self.market_cache.okx_tiers)
        self.last_hl_tiers = dict(self.market_cache.hl_tiers)
        for ev in (debug.get("errors") or []):
            self.event("snapshot_failed", **ev)
        if debug.get("cache", {}).get("meta", {}).get("refreshed"):
            self.event("hl_meta_refreshed", rtt_ms=debug["cache"]["meta"].get("rtt_ms"))
        if snaps:
            self.step_snapshots(snaps)
        else:
            self.event("poll_empty", errors=debug.get("errors"))
        return snaps

    def refresh_tiers(self, coin: str, hl_meta: dict | None = None) -> None:
        spec = symbol_spec(self.cfg, coin)
        uly = spec["okx_inst_id"].replace("-SWAP", "")
        raw, _ = okx_public.position_tiers_isolated(uly)
        self.last_okx_tiers[coin] = raw.get("data") or []
        if hl_meta:
            tid = hl_meta.get("margin_table_id")
            tables = hl_meta.get("margin_tables")
            max_lev = (hl_meta.get("hl_meta_row") or {}).get("maxLeverage")
            self.last_hl_tiers[coin] = hl_tiers_for_coin(tables, tid, max_lev)


def measure_and_write_rtt(cfg: dict, out_path: Path) -> dict:
    from paper.engine.clock import format_times
    from paper.engine.clock import Clock as C

    now = C().now_ms()
    info = "https://api.hyperliquid.xyz/info"
    results = [
        ping("okx_ticker_btc", "GET", "https://www.okx.com/api/v5/market/ticker?instId=BTC-USDT-SWAP", None, 5),
        ping("okx_books_btc", "GET", "https://www.okx.com/api/v5/market/books?instId=BTC-USDT-SWAP&sz=25", None, 5),
        ping("hl_l2Book_btc", "POST", info, {"type": "l2Book", "coin": "BTC"}, 5),
        ping("hl_allMids", "POST", info, {"type": "allMids"}, 5),
        ping("hl_meta", "POST", info, {"type": "meta"}, 5),
        ping("hl_metaAndAssetCtxs", "POST", info, {"type": "metaAndAssetCtxs"}, 5),
    ]
    doc = {
        "measured": format_times(now),
        "note": (
            "RTT to public APIs. One-leg timeouts remain 2s send / 3s fill and were not changed. "
            "Quote freshness is a separate ~5s network allowance, not a looser entry threshold. "
            "This host's path to HL REST itself is typically ~1.6–2s, including light endpoints."
        ),
        "results": results,
        "zhubot_appendix": {
            "attribution": "主BOT 于 2026-11-28 03:17 北京时间 UTC+8（2026-11-27 11:17 太平洋时间 PST）从同一台电脑测到，各 5 次。不是本轮执行器的实测。",
            "results": [
                {"name": "okx_ticker", "min_ms": 196.5, "median_ms": 202.0, "max_ms": 209.1},
                {"name": "okx_books", "min_ms": 215.1, "median_ms": 251.3, "max_ms": 252.5},
                {"name": "hl_l2Book_btc", "min_ms": 1210.9, "median_ms": 1797.9, "max_ms": 3528.9},
                {"name": "hl_allMids", "min_ms": 1811.0, "median_ms": 1941.8, "max_ms": 2135.2},
                {"name": "hl_meta", "min_ms": 1586.6, "median_ms": 1812.5, "max_ms": 2209.5},
                {"name": "hl_metaAndAssetCtxs", "min_ms": 1581.8, "median_ms": 1849.7, "max_ms": 2138.2},
            ],
        },
    }
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    md = out_path.with_suffix(".md")
    lines = [
        "# 公共 API 往返延迟",
        "",
        f"- 本轮实测时间：{doc['measured']['bjt']} / {doc['measured']['pt']}",
        f"- 说明：{doc['note']}",
        "",
        "## 本轮执行器实测（各 5 次）",
        "",
    ]
    for r in results:
        lines.append(f"### {r['name']}")
        lines.append(f"- URL: `{r['url']}`")
        lines.append(f"- 成功次数: {r['n']}; 错误: {len(r['errors'])}")
        lines.append(f"- min/median/max ms: {r['min_ms']} / {r['median_ms']} / {r['max_ms']}")
        lines.append("")
    lines += [
        "## 附录：主BOT 同机测量（不是本轮执行器实测）",
        "",
        "- 时间：2026-11-28 03:17 北京时间 UTC+8 / 2026-11-27 11:17 太平洋时间 PST",
        "- 来源：主BOT 从同一台电脑测到，各 5 次。下列数字由其复审消息提供，此处只附录，不冒充为本轮现测。",
        "",
        "| 端点 | min / 中位 / max（ms） |",
        "| --- | --- |",
        "| OKX ticker | 196.5 / 202.0 / 209.1 |",
        "| OKX books | 215.1 / 251.3 / 252.5 |",
        "| HL l2Book BTC | 1210.9 / 1797.9 / 3528.9 |",
        "| HL allMids | 1811.0 / 1941.8 / 2135.2 |",
        "| HL meta | 1586.6 / 1812.5 / 2209.5 |",
        "| HL metaAndAssetCtxs | 1581.8 / 1849.7 / 2138.2 |",
        "",
        "## 结论",
        "",
        "不只是 `metaAndAssetCtxs` 这类重端点慢。这条网络到 HL REST 本身（含 `l2Book`、`allMids`、`meta`）就大约 1.6–2 秒，偶发更长。",
        "因此行情新鲜度窗口与一腿 2s/3s 超时必须分开：纸面把数据过期窗放到约 5 秒，是网络安排，**不是**放宽 32/40 bps 进场门槛。一腿超时仍为发送 2 秒 / 成交 3 秒。",
        "",
    ]
    md.write_text("\n".join(lines), encoding="utf-8")
    return doc
