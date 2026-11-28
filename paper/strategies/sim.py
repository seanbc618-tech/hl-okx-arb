"""Hourly public-data backtest host for strategy plugins.

Fills are candle closes, not order-book prints. Hedge round trips reserve
four-leg taker plus the major slip buffer at entry (no maker). Directional
plugins pay taker plus the per-leg minimum slip on each fill. Shared
circuits, leverage, and the 0.8% MTM stop wrap every plugin. The 24h/48h
hold backstop is not applied to ``patient_funding_carry``.
"""
from __future__ import annotations

import json
import statistics
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

from paper.config import entry_threshold_bps
from paper.engine.risk import RiskState
from paper.strategies.funding_math import ex_post_static, infer_okx_interval_hours
from paper.strategies.registry import create_strategy, resolve_strategy_name
from paper.strategies.risk_limits import (
    hold_cap_ms,
    intent_is_banned,
    per_venue_notional,
    round_trip_hurdle_bps,
    single_trade_loss_usd,
    taker_leg_bps,
)
from paper.strategies.types import BookView, FundingView, Intent, PositionView, StrategyContext

BJT = ZoneInfo("Asia/Shanghai")
_HOUR_MS = 3_600_000


@dataclass
class Leg:
    venue: str
    symbol: str
    coin: str
    side: str
    size: float
    entry_px: float
    opened_ms: int
    trade_id: str
    fees: float = 0.0
    funding: float = 0.0
    tag: str = ""


@dataclass
class _Book:
    cash: float
    positions: list[Leg] = field(default_factory=list)
    trades: list[dict] = field(default_factory=list)
    events: list[dict] = field(default_factory=list)
    _seq: int = 0

    def new_id(self) -> str:
        self._seq += 1
        return f"t{self._seq}"


def refresh_pack_path(cfg: dict | None = None) -> Path:
    root = Path(cfg["_repo_root"]) if cfg and cfg.get("_repo_root") else Path(__file__).resolve().parents[2]
    return root / "backtest" / "data" / "btc_30d_refresh.json"


def load_btc_pack(days: int = 30, refresh: bool = False) -> dict:
    from backtest.download import DATA, download_btc

    path = DATA / f"btc_{days}d.json"
    if path.exists() and not refresh:
        pack = json.loads(path.read_text(encoding="utf-8"))
        pack["_cache"] = f"backtest/data/btc_{days}d.json"
        pack["_refreshed"] = False
        return pack
    pack = download_btc(days)
    pack["_refreshed"] = True
    return pack


def _okx_close_map(rows) -> dict[int, float]:
    out = {}
    for r in rows or []:
        out[int(r[0])] = float(r[4])
    return out


def _hl_close_map(rows) -> dict[int, float]:
    out = {}
    if not isinstance(rows, list):
        return out
    for r in rows:
        if isinstance(r, dict):
            ts = int(r.get("t") or r.get("T") or 0)
            c = r.get("c") if r.get("c") is not None else r.get("close")
            if ts and c is not None:
                out[ts] = float(c)
        elif isinstance(r, (list, tuple)) and len(r) >= 5:
            out[int(r[0])] = float(r[4])
    return out


def _nearest(m: dict[int, float], ts: int, tol: int = 120_000) -> float | None:
    if ts in m:
        return m[ts]
    for d in range(1000, tol + 1000, 1000):
        if ts - d in m:
            return m[ts - d]
        if ts + d in m:
            return m[ts + d]
    return None


def _funding_events(pack: dict) -> tuple[list[tuple[int, float]], list[tuple[int, float]]]:
    okx = sorted((int(r["fundingTime"]), float(r["fundingRate"])) for r in pack.get("okx_funding") or [])
    hl_raw = pack.get("hl_funding") or []
    hl = []
    if isinstance(hl_raw, list):
        hl = sorted((int(r["time"]), float(r["fundingRate"])) for r in hl_raw)
    return okx, hl


def build_bars(pack: dict) -> list[dict]:
    okx_px = _okx_close_map(pack.get("okx_candles") or [])
    hl_px = _hl_close_map(pack.get("hl_candles") or [])
    bars = []
    for ts in sorted(okx_px):
        hp = _nearest(hl_px, ts)
        if hp is None:
            continue
        op = okx_px[ts]
        mid = (op + hp) / 2.0
        spread = (op - hp) / mid * 10000.0 if mid else None
        bars.append({"ts": ts, "okx": op, "hl": hp, "mid": mid, "spread_bps": spread})
    return bars


def spread_stats(bars: list[dict]) -> dict:
    spreads = [b["spread_bps"] for b in bars if b.get("spread_bps") is not None]

    def frac(th: float) -> float | None:
        if not spreads:
            return None
        return sum(1 for x in spreads if abs(x) >= th) / len(spreads)

    return {
        "n": len(spreads),
        "mean": statistics.mean(spreads) if spreads else None,
        "median": statistics.median(spreads) if spreads else None,
        "min": min(spreads) if spreads else None,
        "max": max(spreads) if spreads else None,
        "max_abs": max((abs(x) for x in spreads), default=None),
        "frac_abs_ge_10": frac(10),
        "frac_abs_ge_19": frac(19),
        "frac_abs_ge_32": frac(32),
        "frac_abs_ge_40": frac(40),
    }


def _day_key(ts: int) -> str:
    return datetime.fromtimestamp(ts / 1000.0, tz=timezone.utc).astimezone(BJT).strftime("%Y-%m-%d")


def _coin_of(cfg: dict, intent: Intent) -> str:
    for coin, spec in (cfg.get("specs") or {}).items():
        if intent.venue == "okx" and spec.get("okx_inst_id") == intent.symbol:
            return coin
        if intent.venue == "hl" and spec.get("hl_coin") == intent.symbol:
            return coin
    return intent.symbol.split("-")[0]


def _px(prices: dict[tuple[str, str], float], venue: str, coin: str) -> float | None:
    return prices.get((venue, coin))


def _leg_mtm(leg: Leg, px: float) -> float:
    if leg.side == "long":
        return (px - leg.entry_px) * leg.size
    return (leg.entry_px - px) * leg.size


class BacktestHost:
    def __init__(self, cfg: dict, strategy_name: str, coin: str = "BTC") -> None:
        self.cfg = cfg
        self.strategy_name = strategy_name
        self.coin = str(coin or "BTC").upper()
        self.strategy = create_strategy(strategy_name, cfg)
        self.risk = RiskState(cfg)
        self.book = _Book(cash=float(cfg["capital_usd"]))
        self.equity_curve: list[tuple[int, float]] = []
        self.max_dd = 0.0
        self.peak = float(cfg["capital_usd"])
        self.skipped: list[dict] = []
        self.max_known_edge_bps = 0.0
        self.known_edge_samples = 0

    def mark(self, prices: dict[tuple[str, str], float]) -> float:
        unreal = 0.0
        for leg in self.book.positions:
            px = _px(prices, leg.venue, leg.coin)
            if px is None:
                continue
            unreal += _leg_mtm(leg, px)
        return self.book.cash + unreal

    def _note_equity(self, ts: int, prices) -> float:
        eq = self.mark(prices)
        if eq > self.peak:
            self.peak = eq
        if self.peak:
            self.max_dd = max(self.max_dd, (self.peak - eq) / self.peak)
        self.risk.roll_day(_day_key(ts), eq)
        for ev in self.risk.observe_equity(eq):
            self.book.events.append({"ts": ts, "type": ev, "equity": eq, **self.risk.to_dict()})
        self.equity_curve.append((ts, eq))
        return eq

    def _directional_fee(self, venue: str, notional: float) -> float:
        fees = self.cfg["fees"]
        taker = float(fees["okx_taker_bps"] if venue == "okx" else fees["hl_taker_bps"])
        slip = float(fees["min_slip_bps_per_leg"])
        return abs(notional) * (taker + slip) / 10000.0

    def _close_legs(self, legs: list[Leg], prices, ts: int, reason: str, charge_directional_fee: bool) -> None:
        if not legs:
            return
        price_pnl = 0.0
        close_fee = 0.0
        for leg in legs:
            px = _px(prices, leg.venue, leg.coin)
            if px is None:
                continue
            price_pnl += _leg_mtm(leg, px)
            if charge_directional_fee and leg.tag != "hedge":
                close_fee += self._directional_fee(leg.venue, leg.size * px)
        self.book.cash += price_pnl - close_fee
        fees = sum(leg.fees for leg in legs) - close_fee
        funding = sum(leg.funding for leg in legs)
        self.book.trades.append(
            {
                "trade_id": legs[0].trade_id,
                "coin": legs[0].coin,
                "tag": legs[0].tag,
                "opened_ms": min(leg.opened_ms for leg in legs),
                "closed_ms": ts,
                "reason": reason,
                "fees": fees,
                "funding": funding,
                "price_pnl": price_pnl,
                "pnl": fees + funding + price_pnl,
                "venues": sorted({leg.venue for leg in legs}),
            }
        )
        drop = {id(leg) for leg in legs}
        self.book.positions = [p for p in self.book.positions if id(p) not in drop]
        self.book.events.append({"ts": ts, "type": "close", "reason": reason, "pnl": fees + funding + price_pnl})

    def _groups(self) -> dict[str, list[Leg]]:
        groups: dict[str, list[Leg]] = {}
        for leg in self.book.positions:
            groups.setdefault(leg.trade_id, []).append(leg)
        return groups

    def _enforce_stops(self, ts: int, prices) -> None:
        limit = -single_trade_loss_usd(self.cfg)
        for tid, legs in list(self._groups().items()):
            mtm = 0.0
            missing = False
            for leg in legs:
                px = _px(prices, leg.venue, leg.coin)
                if px is None:
                    missing = True
                    break
                mtm += _leg_mtm(leg, px)
            if missing:
                continue
            pnl = mtm + sum(leg.funding for leg in legs) + sum(leg.fees for leg in legs)
            if pnl <= limit:
                self.book.events.append({"ts": ts, "type": "single_trade_stop", "pnl": pnl, "limit": limit})
                self._close_legs(legs, prices, ts, "single_trade_loss", charge_directional_fee=True)
        cap = hold_cap_ms(self.strategy_name, self.cfg)
        if cap is not None:
            for tid, legs in list(self._groups().items()):
                opened = min(leg.opened_ms for leg in legs)
                if ts - opened >= cap:
                    self._close_legs(legs, prices, ts, "hard_hold_cap", charge_directional_fee=True)
        eq = self.mark(prices)
        self.risk.roll_day(_day_key(ts), eq)
        triggered = self.risk.observe_equity(eq)
        for ev in triggered:
            self.book.events.append({"ts": ts, "type": ev, "equity": eq})
        if self.risk.hard_circuit and self.book.positions:
            for legs in list(self._groups().values()):
                self._close_legs(legs, prices, ts, "hard_circuit", charge_directional_fee=True)

    def _notional_cap(self) -> float:
        params = None
        root = self.cfg.get("strategy_params") or {}
        raw = root.get(self.strategy_name)
        if isinstance(raw, dict):
            params = raw
        return per_venue_notional(self.cfg, params)

    def _apply_intents(self, intents: list[Intent], prices, ts: int) -> None:
        grouped: dict[str, list[Intent]] = {}
        for intent in intents:
            if intent.size <= 0:
                continue
            if intent_is_banned(self.cfg, intent):
                self.skipped.append({"ts": ts, "reason": "blacklist", "symbol": intent.symbol})
                continue
            grouped.setdefault(_coin_of(self.cfg, intent), []).append(intent)
        for coin, batch in grouped.items():
            self._apply_coin(coin, batch, prices, ts)

    def _apply_coin(self, coin: str, batch: list[Intent], prices, ts: int) -> None:
        by_venue = {}
        for intent in batch:
            by_venue.setdefault(intent.venue, []).append(intent)
        hedge = "okx" in by_venue and "hl" in by_venue
        if hedge:
            self._apply_hedge(coin, by_venue["okx"][0], by_venue["hl"][0], prices, ts)
            return
        for intent in batch:
            self._apply_single(coin, intent, prices, ts)

    def _exposure(self, venue: str, coin: str) -> float:
        total = 0.0
        for leg in self.book.positions:
            if leg.venue == venue and leg.coin == coin:
                total += abs(leg.size * leg.entry_px)
        return total

    def _apply_hedge(self, coin: str, okx_i: Intent, hl_i: Intent, prices, ts: int) -> None:
        okx_px = _px(prices, "okx", coin)
        hl_px = _px(prices, "hl", coin)
        if okx_px is None or hl_px is None:
            self.skipped.append({"ts": ts, "reason": "missing_price", "coin": coin})
            return
        existing = [p for p in self.book.positions if p.coin == coin and p.tag == "hedge"]
        closing = False
        if existing:
            want = {"okx": okx_i.side, "hl": hl_i.side}
            closing = all(
                (leg.side == "long" and want[leg.venue] == "sell") or (leg.side == "short" and want[leg.venue] == "buy")
                for leg in existing
            )
        if closing:
            self._close_legs(existing, prices, ts, okx_i.reason, charge_directional_fee=False)
            return
        if existing:
            self.skipped.append({"ts": ts, "reason": "already_in_position", "coin": coin})
            return
        ok_open, why = self.risk.can_open()
        if not ok_open:
            self.skipped.append({"ts": ts, "reason": why, "coin": coin})
            return
        size = min(float(okx_i.size), float(hl_i.size))
        cap = self._notional_cap()
        if size * okx_px > cap * 1.02 or size * hl_px > cap * 1.02:
            self.skipped.append({"ts": ts, "reason": "leverage_cap", "coin": coin})
            return
        hurdle = round_trip_hurdle_bps(self.cfg, self._param_dict())
        fee = size * okx_px * hurdle / 10000.0
        self.book.cash -= fee
        tid = self.book.new_id()
        okx_side = "long" if okx_i.side == "buy" else "short"
        hl_side = "long" if hl_i.side == "buy" else "short"
        self.book.positions.append(
            Leg("okx", okx_i.symbol, coin, okx_side, size, okx_px, ts, tid, fees=-fee, tag="hedge")
        )
        self.book.positions.append(Leg("hl", hl_i.symbol, coin, hl_side, size, hl_px, ts, tid, fees=0.0, tag="hedge"))
        self.book.events.append({"ts": ts, "type": "open", "coin": coin, "reason": okx_i.reason, "fee": fee})

    def _apply_single(self, coin: str, intent: Intent, prices, ts: int) -> None:
        px = _px(prices, intent.venue, coin)
        if px is None:
            self.skipped.append({"ts": ts, "reason": "missing_price", "coin": coin})
            return
        same = [p for p in self.book.positions if p.venue == intent.venue and p.coin == coin]
        reducing = [p for p in same if (p.side == "long" and intent.side == "sell") or (p.side == "short" and intent.side == "buy")]
        if reducing:
            self._reduce(reducing, intent, px, prices, ts)
            return
        ok_open, why = self.risk.can_open()
        if not ok_open:
            self.skipped.append({"ts": ts, "reason": why, "coin": coin, "venue": intent.venue})
            return
        cap = self._notional_cap()
        if self._exposure(intent.venue, coin) + intent.size * px > cap * 1.02:
            self.skipped.append({"ts": ts, "reason": "leverage_cap", "coin": coin, "venue": intent.venue})
            return
        fee = self._directional_fee(intent.venue, intent.size * px)
        self.book.cash -= fee
        tid = same[0].trade_id if same else self.book.new_id()
        side = "long" if intent.side == "buy" else "short"
        self.book.positions.append(
            Leg(intent.venue, intent.symbol, coin, side, float(intent.size), px, ts, tid, fees=-fee, tag="directional")
        )
        self.book.events.append({"ts": ts, "type": "open", "coin": coin, "reason": intent.reason, "fee": fee})

    def _reduce(self, legs: list[Leg], intent: Intent, px: float, prices, ts: int) -> None:
        left = float(intent.size)
        for leg in list(legs):
            if left <= 1e-12:
                break
            take = min(leg.size, left)
            part = Leg(**{**leg.__dict__})
            part.size = take
            part.fees = leg.fees * (take / leg.size) if leg.size else 0.0
            part.funding = leg.funding * (take / leg.size) if leg.size else 0.0
            leg.size -= take
            leg.fees -= part.fees
            leg.funding -= part.funding
            left -= take
            self._close_legs([part], prices, ts, intent.reason, charge_directional_fee=True)
            if leg.size <= 1e-12:
                self.book.positions = [p for p in self.book.positions if p is not leg]

    def _param_dict(self) -> dict | None:
        raw = (self.cfg.get("strategy_params") or {}).get(self.strategy_name)
        return raw if isinstance(raw, dict) else None

    def _apply_funding(self, okx_events, hl_events, prev_ms: int, ts: int, prices) -> None:
        for t, rate in okx_events:
            if not (prev_ms < t <= ts):
                continue
            for leg in self.book.positions:
                if leg.venue != "okx":
                    continue
                px = _px(prices, "okx", leg.coin) or leg.entry_px
                amt = leg.size * px * rate
                if leg.side == "long":
                    amt = -amt
                leg.funding += amt
                self.book.cash += amt
        for t, rate in hl_events:
            if not (prev_ms < t <= ts):
                continue
            for leg in self.book.positions:
                if leg.venue != "hl":
                    continue
                px = _px(prices, "hl", leg.coin) or leg.entry_px
                amt = leg.size * px * rate
                if leg.side == "long":
                    amt = -amt
                leg.funding += amt
                self.book.cash += amt

    def _context(self, ts: int, prices, funding_row: dict[str, FundingView]) -> StrategyContext:
        books = []
        for (venue, coin), px in prices.items():
            spec = (self.cfg.get("specs") or {}).get(coin) or {}
            symbol = spec.get("okx_inst_id") if venue == "okx" else spec.get("hl_coin") or coin
            books.append(
                BookView(
                    venue=venue,
                    symbol=str(symbol),
                    coin=coin,
                    bid=px,
                    ask=px,
                    executable=False,
                    ts_ms=ts,
                )
            )
        views = []
        for leg in self.book.positions:
            views.append(
                PositionView(
                    venue=leg.venue,
                    symbol=leg.symbol,
                    coin=leg.coin,
                    side=leg.side,
                    size=leg.size,
                    entry_px=leg.entry_px,
                    opened_ms=leg.opened_ms,
                    tag=leg.tag,
                )
            )
        return StrategyContext(
            now_ms=ts,
            equity=self.mark(prices),
            positions=views,
            books=books,
            funding=list(funding_row.values()),
            fx=None,
        )

    def run(self, bars: list[dict], okx_events, hl_events, interval_h: float | None, interval_source: str) -> None:
        ctx0 = self._context(bars[0]["ts"] if bars else 0, {}, {})
        self.strategy.on_start(ctx0)
        prev = (bars[0]["ts"] - 1) if bars else 0
        last_ctx = ctx0
        for bar in bars:
            ts = int(bar["ts"])
            prices = {}
            if bar.get("okx") is not None:
                prices[("okx", self.coin)] = float(bar["okx"])
            if bar.get("hl") is not None:
                prices[("hl", self.coin)] = float(bar["hl"])
            self._apply_funding(okx_events, hl_events, prev, ts, prices)
            self._enforce_stops(ts, prices)
            if self.risk.hard_circuit:
                self._note_equity(ts, prices)
                prev = ts
                continue
            fund = _funding_view(ts, okx_events, hl_events, interval_h, interval_source, self.coin)
            self._observe_known_edge(ts, fund)
            ctx = self._context(ts, prices, {self.coin: fund})
            last_ctx = ctx
            intents = list(self.strategy.on_bar(ctx) or [])
            self._record_diag()
            self._apply_intents(intents, prices, ts)
            self._enforce_stops(ts, prices)
            self._note_equity(ts, prices)
            prev = ts
        if bars and not self.risk.hard_circuit:
            stop_intents = list(self.strategy.on_stop(last_ctx) or [])
            prices = {}
            last = bars[-1]
            if last.get("okx") is not None:
                prices[("okx", self.coin)] = float(last["okx"])
            if last.get("hl") is not None:
                prices[("hl", self.coin)] = float(last["hl"])
            self._apply_intents(stop_intents, prices, int(last["ts"]))
            self._note_equity(int(last["ts"]), prices)

    def _observe_known_edge(self, ts: int, fund: FundingView) -> None:
        if self.strategy_name not in ("funding_carry", "patient_funding_carry"):
            return
        from paper.strategies.funding_math import known_edge_bps

        hold = self.strategy.hold_ms()
        edge = known_edge_bps(
            now_ms=ts,
            hold_ms=hold,
            okx_rate=fund.okx_rate,
            okx_next_ms=fund.okx_funding_time_ms,
            okx_interval_hours=fund.okx_interval_hours,
            hl_hourly=fund.hl_hourly,
            hl_next_ms=fund.hl_funding_time_ms,
        )
        self.max_known_edge_bps = max(self.max_known_edge_bps, float(edge["best_bps"]))
        self.known_edge_samples += 1

    def _record_diag(self) -> None:
        diag = getattr(self.strategy, "last_diagnostics", None)
        if not isinstance(diag, dict):
            return
        for row in diag.get("coins") or []:
            best = row.get("best_bps")
            if best is not None:
                self.max_known_edge_bps = max(self.max_known_edge_bps, float(best))


def _funding_view(ts: int, okx_events, hl_events, interval_h: float | None, interval_source: str, coin: str = "BTC") -> FundingView:
    last_okx = None
    for t, rate in okx_events:
        if t <= ts:
            last_okx = (t, rate)
        else:
            break
    last_hl = None
    for t, rate in hl_events:
        if t <= ts:
            last_hl = (t, rate)
        else:
            break
    okx_next = None
    okx_rate = None
    if last_okx is not None:
        okx_rate = last_okx[1]
        if interval_h:
            step = int(round(interval_h * _HOUR_MS))
            okx_next = int(last_okx[0])
            guard = 0
            while okx_next <= ts and guard < 10000:
                okx_next += step
                guard += 1
    hl_rate = None if last_hl is None else last_hl[1]
    hl_next = ((ts // _HOUR_MS) + 1) * _HOUR_MS
    return FundingView(
        coin=coin,
        okx_rate=okx_rate,
        okx_interval_hours=interval_h,
        okx_funding_time_ms=okx_next,
        okx_interval_source=interval_source,
        hl_hourly=hl_rate,
        hl_funding_time_ms=hl_next,
    )


def _rolling_best(okx, hl, window_ms: int) -> float:
    if not hl and not okx:
        return 0.0
    times = sorted({t for t, _ in okx} | {t for t, _ in hl})
    best = 0.0
    for t in times:
        block = ex_post_static(okx, hl, t - window_ms, t)
        best = max(best, float(block["best_static_bps"]))
    return best


def _fmt(x, nd=5):
    if x is None:
        return "null"
    if isinstance(x, float):
        return f"{x:.{nd}f}"
    return str(x)


def build_report(cfg: dict, strategy_name: str, pack: dict, host: BacktestHost, bars: list[dict], okx, hl, interval_h, interval_source: str, coin: str = "BTC") -> dict:
    stats = spread_stats(bars)
    end_eq = host.equity_curve[-1][1] if host.equity_curve else float(cfg["capital_usd"])
    capital = float(cfg["capital_usd"])
    pnl = end_eq - capital
    taker, slip = taker_leg_bps(cfg)
    hurdle = round_trip_hurdle_bps(cfg, host._param_dict())
    if okx and hl:
        start = min(okx[0][0], hl[0][0])
        end = max(okx[-1][0], hl[-1][0])
    elif bars:
        start, end = bars[0]["ts"], bars[-1]["ts"]
    else:
        start = end = 0
    full = ex_post_static(okx, hl, start, end)
    last7 = ex_post_static(okx, hl, end - 7 * 86_400_000, end)
    roll24 = _rolling_best(okx, hl, 86_400_000) if strategy_name in ("funding_carry", "patient_funding_carry", "hl_okx_basis", "confirmed_hl_okx_basis") else None
    directional = bool(getattr(host.strategy, "directional", False))
    entered = len(host.book.trades) > 0 or any(ev.get("type") == "open" for ev in host.book.events)
    fees = sum(t["fees"] for t in host.book.trades)
    funding = sum(t["funding"] for t in host.book.trades)
    price = sum(t["price_pnl"] for t in host.book.trades)
    thr = entry_threshold_bps(cfg, coin)
    conclusion = _conclusion(
        strategy_name,
        stats,
        thr,
        hurdle,
        taker,
        host.max_known_edge_bps,
        full,
        last7,
        roll24,
        len(host.book.trades),
        pnl,
        directional,
        coin,
    )
    return {
        "strategy": strategy_name,
        "coin": coin,
        "directional": directional,
        "not_live_trading": True,
        "window": {
            "start_ms": pack.get("start_ms", start),
            "end_ms": pack.get("end_ms", end),
            "days": pack.get("days"),
            "cache": pack.get("_cache"),
            "refreshed": bool(pack.get("_refreshed")),
            "window_bjt": pack.get("window_bjt"),
        },
        "sample": {
            "matched_hourly_bars": len(bars),
            "okx_funding_events": len(okx),
            "hl_funding_events": len(hl),
            "okx_interval_hours": interval_h,
            "okx_interval_source": interval_source,
        },
        "costs": {
            "taker_four_leg_bps": taker,
            "slip_buffer_bps": slip,
            "entry_hurdle_bps": hurdle,
            "maker_not_used": True,
            "basis_entry_threshold_bps": thr,
            "note": (
                "Hedge plugins reserve taker+slip at entry and do not assume maker. "
                "Directional plugins pay taker plus min slip on each candle fill. "
                "Hourly closes are not executable books."
            ),
        },
        "spread_stats_bps": stats,
        "known_next_settlement": {
            "max_best_edge_bps": host.max_known_edge_bps,
            "samples": host.known_edge_samples,
            "hl_hourly_times_8_used": False,
            "scored": "next OKX settlement and next HL hour only",
        },
        "ex_post_funding": {"full_sample": full, "last_7d": last7, "max_rolling_24h_best_static_bps": roll24},
        "performance": {
            "end_equity": end_eq,
            "pnl": pnl,
            "pnl_pct_on_capital": pnl / capital * 100.0 if capital else None,
            "fees": fees,
            "funding": funding,
            "price_pnl": price,
            "max_drawdown_pct": host.max_dd * 100.0,
            "trades": len(host.book.trades),
            "entered": entered,
            "soft_circuit": host.risk.soft_circuit,
            "hard_circuit": host.risk.hard_circuit,
            "hard_reason": host.risk.hard_reason,
        },
        "shared_risk": {
            "capital_usd": capital,
            "leverage": float(cfg["leverage"]),
            "leverage_cap": float(cfg["leverage_cap"]),
            "soft_drawdown_pct": float(cfg["risk"]["soft_drawdown_pct"]),
            "hard_drawdown_pct": float(cfg["risk"]["hard_drawdown_pct"]),
            "daily_loss_pct": float(cfg["risk"]["daily_loss_pct"]),
            "single_trade_loss_pct_of_capital": float(cfg["risk"]["single_trade_loss_pct_of_capital"]),
            "patient_exempt_from_24h_48h": strategy_name == "patient_funding_carry",
        },
        "conclusion": conclusion,
        "trades": host.book.trades,
        "supports_30pct_annualized": False,
    }


def _conclusion(name, stats, thr, hurdle, taker, max_known, full, last7, roll24, n_trades, pnl, directional, coin: str = "BTC") -> str:
    if name == "overlap_carry_screen":
        return (
            f"{coin} screen only; no orders were emitted. "
            f"Hourly mid mean {_fmt(stats['mean'])}, median {_fmt(stats['median'])}, "
            f"min {_fmt(stats['min'])} (negative extreme only), max {_fmt(stats['max'])} (positive extreme). "
            f"Overlap spread gate stays 40 bps. Known next-settlement edge max {_fmt(max_known)} bps versus the 27 bps hurdle. "
            f"Trades {n_trades}. This is not a 30% annualized claim."
        )
    if name == "hl_okx_basis":
        reached = abs(float(stats["min"] or 0)) >= thr or float(stats["max"] or 0) >= thr
        reach = (
            f"At least one side of the hourly mid reached the {thr:.0f} bps entry."
            if reached
            else f"Neither side of the hourly mid reached the {thr:.0f} bps entry."
        )
        locked_note = ""
        if coin == "BTC":
            locked_note = " The minimum is the negative extreme; it is not a two-sided max of about 7.94 bps."
        return (
            f"{coin} hourly mid spread mean {_fmt(stats['mean'])}, median {_fmt(stats['median'])}, "
            f"min {_fmt(stats['min'])} (OKX below HL), max {_fmt(stats['max'])} (OKX above HL). "
            f"{reach}{locked_note} "
            f"Trades {n_trades}. This sample does not support a 30% annualized claim."
        )
    if name == "confirmed_hl_okx_basis":
        return (
            f"{coin} confirmed_hl_okx_basis requires two consecutive hourly closes past the "
            f"{thr:.0f} bps gate, same sign, before a candle entry. "
            f"Stop, 24h/48h hold, and the 27 bps taker-plus-slip reserve are unchanged. "
            f"Hourly closes are not books. Trades {n_trades}, PnL {_fmt(pnl, 4)}. "
            "This is not a 30% annualized claim."
        )
    if name in ("funding_carry", "patient_funding_carry"):
        pace = float(last7.get("best_static_bps_per_day") or 0.0)
        static_bps = float(full.get("best_static_bps") or 0.0)
        if static_bps + 1e-9 < hurdle:
            static_note = f"does not clear the {_fmt(hurdle, 2)} bps all-in hurdle"
        else:
            static_note = "is above the all-in hurdle only as a hindsight sum, and is still not a fill"
        if pace * 30 < taker:
            pace_note = f"30 days at that pace does not repay {taker:.0f} bps of taker."
        else:
            pace_note = (
                f"30 days at that last-7-day pace is {pace * 30:.2f} bps before costs. "
                "That is still hindsight, not a fill, and it does not lower the 27 bps known-settlement hurdle."
            )
        if name == "patient_funding_carry":
            clock = " The 30-day review clock does not lower the entry hurdle."
            clock += " It did not open a trade." if n_trades == 0 else " Early flatten still applies."
        else:
            clock = " Planned hold stays 24h with a 48h hard cap."
        return (
            f"{coin}: no locked HL hourly x 8 income. Max next-settlement edge in sample {_fmt(max_known)} bps "
            f"versus hurdle {_fmt(hurdle, 2)} bps (taker {_fmt(taker, 2)} plus slip buffer). "
            f"Best hindsight 24h static funding {_fmt(roll24)} bps. "
            f"Last 7 days best static net {_fmt(last7.get('best_static_bps'))} bps "
            f"({_fmt(pace)} bps/day); {pace_note} "
            f"Full-window hindsight static {_fmt(full.get('best_static_bps'))} bps before costs "
            f"in direction {full.get('best_static_direction')} {static_note}. "
            f"Trades {n_trades}, strategy PnL {_fmt(pnl, 4)}.{clock} Not a 30% annualized result."
        )
    kind = "Directional, not arbitrage." if directional else ""
    gap = " Hourly closes can gap through the 0.8% single-trade stop." if directional else ""
    return (
        f"{kind} Trades {n_trades}, PnL {_fmt(pnl, 4)}.{gap} "
        "Candle fills, taker costs, shared circuits. This is not a live result and not a 30% annualized claim."
    )


def render_markdown(report: dict) -> str:
    p = report["performance"]
    s = report["spread_stats_bps"]
    c = report["costs"]
    w = report["window"]
    ex = report["ex_post_funding"]
    lines = [
        f"# Backtest `{report['strategy']}`",
        "",
        "Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.",
        "",
    ]
    if report.get("directional"):
        lines += [
            "**Directional strategy.** This is inventory risk on one venue, not a delta-neutral hedge.",
            "",
        ]
    lines += [
        "## Window",
        "",
        f"- coin {report.get('coin', 'BTC')}",
        f"- start_ms {w.get('start_ms')}, end_ms {w.get('end_ms')}, days {w.get('days')}",
        f"- Beijing window {w.get('window_bjt')}",
        f"- cache `{w.get('cache')}` refreshed={w.get('refreshed')}",
        f"- bars {report['sample']['matched_hourly_bars']}, OKX funding {report['sample']['okx_funding_events']}, HL funding {report['sample']['hl_funding_events']}",
        f"- OKX interval hours {report['sample']['okx_interval_hours']} ({report['sample']['okx_interval_source']})",
        "",
        "## Costs and shared risk",
        "",
        f"- Four-leg taker {c['taker_four_leg_bps']} bps, slip buffer {c['slip_buffer_bps']} bps, entry hurdle {c['entry_hurdle_bps']} bps. Maker not used.",
        f"- Basis threshold for BTC remains {c['basis_entry_threshold_bps']} bps.",
        f"- Capital {report['shared_risk']['capital_usd']}, leverage {report['shared_risk']['leverage']}x, hard cap {report['shared_risk']['leverage_cap']}x.",
        f"- Circuits soft {report['shared_risk']['soft_drawdown_pct']}% / hard {report['shared_risk']['hard_drawdown_pct']}% / daily {report['shared_risk']['daily_loss_pct']}%, single-trade MTM {report['shared_risk']['single_trade_loss_pct_of_capital']}%.",
        f"- {c['note']}",
        "",
        "## Hourly mid spread (OKX close minus HL close)",
        "",
        f"- mean {_fmt(s['mean'])}, median {_fmt(s['median'])}, min {_fmt(s['min'])}, max {_fmt(s['max'])}",
        "- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.",
        f"- share of bars with absolute spread at least 10 / 19 / 32 bps: {s['frac_abs_ge_10']} / {s['frac_abs_ge_19']} / {s['frac_abs_ge_32']}",
        "",
        "## Result",
        "",
        f"- trades {p['trades']}, entered {p['entered']}",
        f"- end equity {_fmt(p['end_equity'], 4)}, PnL {_fmt(p['pnl'], 4)} ({_fmt(p['pnl_pct_on_capital'], 4)}% of capital)",
        f"- fees {_fmt(p['fees'], 4)}, funding {_fmt(p['funding'], 4)}, price PnL {_fmt(p['price_pnl'], 4)}",
        f"- max drawdown {_fmt(p['max_drawdown_pct'], 4)}%",
        f"- soft circuit {p['soft_circuit']}, hard circuit {p['hard_circuit']} {p.get('hard_reason') or ''}",
        "",
        "## Funding the data actually contains",
        "",
        (
            f"- Max edge from the next OKX settlement plus the next HL hour only: {_fmt(report['known_next_settlement']['max_best_edge_bps'])} bps. HL hourly x 8 was not used."
            if report["strategy"] in ("funding_carry", "patient_funding_carry")
            else "- This strategy does not enter on the funding-carry test (next OKX settlement plus next HL hour)."
        ),
        f"- Full-sample hindsight static best {_fmt(ex['full_sample']['best_static_bps'])} bps ({ex['full_sample']['best_static_direction']}), {_fmt(ex['full_sample']['best_static_bps_per_day'])} bps/day. Not a fill.",
        f"- Last 7 days hindsight static best {_fmt(ex['last_7d']['best_static_bps'])} bps, {_fmt(ex['last_7d']['best_static_bps_per_day'])} bps/day.",
        f"- Best rolling 24h hindsight static {_fmt(ex['max_rolling_24h_best_static_bps'])} bps.",
        "",
        *_comparison_lines(report.get("comparison")),
        "## What this sample cannot support",
        "",
        report["conclusion"],
        "",
        "It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.",
        "",
    ]
    return "\n".join(lines)


def _comparison_lines(comp: dict | None) -> list[str]:
    if not comp:
        return []
    s = comp["spread_stats_bps"]
    return [
        "## Later public pull (does not replace the locked cache)",
        "",
        comp["note"],
        "",
        f"- cache `{comp['cache']}` start_ms {comp.get('start_ms')} end_ms {comp.get('end_ms')} bars {comp.get('bars')}",
        f"- mean {_fmt(s['mean'])}, median {_fmt(s['median'])}, min {_fmt(s['min'])}, max {_fmt(s['max'])}",
        f"- trades {comp['trades']}, PnL {_fmt(comp['pnl'], 4)}, max drawdown {_fmt(comp['max_drawdown_pct'], 4)}%",
        f"- fees {_fmt(comp['fees'], 4)}, funding {_fmt(comp['funding'], 4)}",
        f"- max next-settlement edge {_fmt(comp['max_known_edge_bps'])} bps",
        "",
    ]


def attach_refresh_comparison(cfg: dict, strategy_name: str, report: dict) -> None:
    """Score a shifted public window beside the locked cache. Never overwrites that cache."""
    path = refresh_pack_path(cfg)
    if not path.exists():
        return
    pack = json.loads(path.read_text(encoding="utf-8"))
    okx, hl = _funding_events(pack)
    interval_h, interval_source = infer_okx_interval_hours([t for t, _ in okx])
    bars = build_bars(pack)
    host = BacktestHost(cfg, strategy_name)
    host.run(bars, okx, hl, interval_h, interval_source)
    end_eq = host.equity_curve[-1][1] if host.equity_curve else float(cfg["capital_usd"])
    capital = float(cfg["capital_usd"])
    report["comparison"] = {
        "cache": "backtest/data/btc_30d_refresh.json",
        "start_ms": pack.get("start_ms"),
        "end_ms": pack.get("end_ms"),
        "bars": len(bars),
        "spread_stats_bps": spread_stats(bars),
        "trades": len(host.book.trades),
        "pnl": end_eq - capital,
        "max_drawdown_pct": host.max_dd * 100.0,
        "fees": sum(t["fees"] for t in host.book.trades),
        "funding": sum(t["funding"] for t in host.book.trades),
        "max_known_edge_bps": host.max_known_edge_bps,
        "note": (
            "This is a later public pull of a shifted 30-day window, not the locked cache. "
            "Keep the locked mean, median, min, and max above. Do not rewrite them from this pull."
        ),
    }


def _cfg_with_coin(cfg: dict, coin: str) -> dict:
    import copy

    out = copy.deepcopy(cfg)
    specs = out.setdefault("specs", {})
    if coin not in specs:
        majors = set(out.get("majors") or [])
        specs[coin] = {
            "okx_inst_id": f"{coin}-USDT-SWAP",
            "hl_coin": coin,
            "okx_ct_val": 1.0,
            "min_base": 1e-8,
            "hl_sz_decimals": 4,
            "bucket": "major" if coin in majors else "alt",
        }
    return out


def load_coin_pack(cfg: dict, coin: str, days: int = 30, refresh: bool = False) -> dict:
    if coin == "BTC":
        if refresh:
            raise RuntimeError("refusing to refresh the locked BTC cache in place; use a separate file")
        pack = load_btc_pack(days=days, refresh=False)
        pack["_cache"] = pack.get("_cache") or f"backtest/data/btc_{days}d.json"
        return pack
    from backtest.download import DATA

    path = DATA / f"{coin.lower()}_{days}d.json"
    if path.name == "btc_30d.json":
        raise RuntimeError("refusing to load a non-BTC request as the locked BTC cache")
    if not path.exists():
        raise FileNotFoundError(f"missing cache {path}; run download_pair({coin!r}) first")
    pack = json.loads(path.read_text(encoding="utf-8"))
    pack["_cache"] = f"backtest/data/{path.name}"
    pack["_refreshed"] = False
    return pack


def run_backtest(cfg: dict, strategy_name: str | None = None, days: int = 30, refresh: bool = False, reports_dir: Path | None = None, write: bool = True, coin: str = "BTC") -> dict:
    coin = str(coin or "BTC").upper()
    name = resolve_strategy_name(cfg, strategy_name)
    if name in ("cross_venue_basis", "cross_venue_funding"):
        from paper.venues.cross_sim import run_cross_backtest

        return run_cross_backtest(cfg, name, coin=coin, write=write, days=days)
    if name == "okx_perp_vs_expiry":
        from paper.strategies.expiry import run_expiry_backtest

        return run_expiry_backtest(cfg, reports_dir=reports_dir, write=write)
    cfg = _cfg_with_coin(cfg, coin)
    pack = load_coin_pack(cfg, coin, days=days, refresh=refresh)
    okx, hl = _funding_events(pack)
    interval_h, interval_source = infer_okx_interval_hours([t for t, _ in okx])
    bars = build_bars(pack)
    host = BacktestHost(cfg, name, coin)
    host.run(bars, okx, hl, interval_h, interval_source)
    report = build_report(cfg, name, pack, host, bars, okx, hl, interval_h, interval_source, coin)
    if coin == "BTC" and days == 30:
        attach_refresh_comparison(cfg, name, report)
    if write:
        out_dir = Path(reports_dir) if reports_dir else Path(cfg["_repo_root"]) / "paper" / "reports"
        out_dir.mkdir(parents=True, exist_ok=True)
        if days == 30 and coin == "BTC":
            stem = f"backtest_{name}"
        elif days == 30:
            stem = f"backtest_{name}_{coin}"
        else:
            stem = f"backtest_{name}_{coin}_{days}d"
        (out_dir / f"{stem}.json").write_text(json.dumps(report, indent=2, ensure_ascii=False, default=str) + "\n", encoding="utf-8")
        (out_dir / f"{stem}.md").write_text(render_markdown(report), encoding="utf-8")
        report["_wrote"] = str(out_dir / f"{stem}.md")
    return report
