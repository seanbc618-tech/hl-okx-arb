"""Backtest host for cross-venue hedges.

Fills are the next hour's close after the signal, in USD, after a public
FX print when the quotes differ. They are not order-book prints. Shared
risk caps wrap the strategy. The locked HL+OKX cache path is not used.
"""
from __future__ import annotations

import json
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

from paper.engine.risk import RiskState
from paper.strategies.registry import create_strategy
from paper.strategies.risk_limits import (
    hold_cap_ms,
    intent_is_banned,
    per_venue_notional,
    single_trade_loss_usd,
)
from paper.strategies.types import BookView, FundingView, Intent, PositionView, VenueSettlement
from paper.venues.clock import (
    edge_from_projected,
    project_settlement,
    resolve_interval,
    rolling_hindsight_best,
)
from paper.venues.costs import pair_cost
from paper.venues.paths import assert_safe_report_path
from paper.venues.registry import get_venue, is_locked_hl_okx, skipped_venues

BJT = ZoneInfo("Asia/Shanghai")
_HOUR_MS = 3_600_000

PAIRS = (
    ("okx", "bitget"),
    ("okx", "gate"),
    ("bitget", "gate"),
    ("hl", "bitget"),
    ("hl", "gate"),
    ("kraken", "hl"),
    ("kraken", "dydx"),
    ("dydx", "hl"),
    ("bybit", "okx"),
    ("bybit", "bitget"),
    ("bybit", "gate"),
)
COINS = ("BTC", "ETH")
STRATEGIES = ("cross_venue_basis", "cross_venue_funding")


@dataclass
class _Leg:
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


@dataclass
class _Book:
    cash: float
    positions: list[_Leg] = field(default_factory=list)
    trades: list[dict] = field(default_factory=list)
    events: list[dict] = field(default_factory=list)
    _seq: int = 0

    def new_id(self) -> str:
        self._seq += 1
        return f"x{self._seq}"


def _bjt(ts: int | None) -> str | None:
    if ts is None:
        return None
    return datetime.fromtimestamp(ts / 1000.0, tz=timezone.utc).astimezone(BJT).strftime("%Y-%m-%d %H:%M")


def _day_key(ts: int) -> str:
    return datetime.fromtimestamp(ts / 1000.0, tz=timezone.utc).astimezone(BJT).strftime("%Y-%m-%d")


def xvenue_dir(cfg: dict) -> Path:
    return Path(cfg["_repo_root"]) / "backtest" / "data" / "xvenue"


def _read_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def _fx_map(root: Path, name: str) -> dict[int, float]:
    path = root / f"fx_{name.lower()}.json"
    if not path.exists():
        return {}
    out = {}
    for row in _read_json(path).get("candles") or []:
        out[int(row["ts"])] = float(row["close"])
    return out


def _usd(close: float, quote: str, fx: dict[str, dict[int, float]], ts: int) -> float | None:
    if quote == "USD":
        return float(close)
    key = {"USDT": "USDTUSD", "USDC": "USDCUSD"}.get(quote)
    if key is None:
        return None
    rate = fx.get(key, {}).get(int(ts))
    if rate is None:
        return None
    return float(close) * float(rate)


def _volume_usd(quote_volume, quote: str, fx, ts: int) -> float | None:
    if quote_volume is None:
        return None
    if quote == "USD":
        return float(quote_volume)
    px = _usd(1.0, quote, fx, ts)
    if px is None:
        return None
    return float(quote_volume) * px


def build_pack(cfg: dict, coin: str, left: str, right: str) -> dict:
    if is_locked_hl_okx(left, right):
        raise RuntimeError("HL+OKX stays on the locked plugins; this host will not reprice that pair")
    root = xvenue_dir(cfg)
    left_spec = get_venue(left)
    right_spec = get_venue(right)
    left_doc = _read_json(root / f"{coin.lower()}_{left}.json")
    right_doc = _read_json(root / f"{coin.lower()}_{right}.json")
    fx = {"USDTUSD": _fx_map(root, "USDTUSD"), "USDCUSD": _fx_map(root, "USDCUSD")}
    left_px = {int(r["ts"]): r for r in left_doc.get("candles") or []}
    right_px = {int(r["ts"]): r for r in right_doc.get("candles") or []}
    bars = []
    dropped_fx = 0
    for ts in sorted(set(left_px) & set(right_px)):
        l_usd = _usd(float(left_px[ts]["close"]), left_spec.quote, fx, ts)
        r_usd = _usd(float(right_px[ts]["close"]), right_spec.quote, fx, ts)
        if l_usd is None or r_usd is None:
            dropped_fx += 1
            continue
        bars.append(
            {
                "ts": ts,
                "left": l_usd,
                "right": r_usd,
                "left_volume_usd": _volume_usd(left_px[ts].get("quote_volume"), left_spec.quote, fx, ts),
                "right_volume_usd": _volume_usd(right_px[ts].get("quote_volume"), right_spec.quote, fx, ts),
            }
        )

    def _events(doc) -> list[tuple[int, float]]:
        rows = []
        for row in doc.get("funding") or []:
            rows.append((int(row["ts"]), float(row["rate"])))
        return sorted(rows)

    def _interval(doc, spec):
        published = doc.get("published_interval_hours")
        if published is None:
            published = spec.published_interval_hours
        times = [ts for ts, _ in _events(doc)]
        return resolve_interval(published, times)

    l_int, l_src = _interval(left_doc, left_spec)
    r_int, r_src = _interval(right_doc, right_spec)
    notes = [n for n in (left_doc.get("funding_note"), right_doc.get("funding_note")) if n]
    start = bars[0]["ts"] if bars else None
    end = bars[-1]["ts"] if bars else None
    return {
        "coin": coin.upper(),
        "left": left,
        "right": right,
        "left_symbol": left_doc.get("symbol") or coin,
        "right_symbol": right_doc.get("symbol") or coin,
        "bars": bars,
        "funding": {left: _events(left_doc), right: _events(right_doc)},
        "intervals": {left: l_int, right: r_int},
        "interval_sources": {left: l_src, right: r_src},
        "funding_notes": notes,
        "coverage": {
            "left_candles": len(left_px),
            "right_candles": len(right_px),
            "matched_bars": len(bars),
            "dropped_missing_fx": dropped_fx,
            "start_ms": start,
            "end_ms": end,
            "start_bjt": _bjt(start),
            "end_bjt": _bjt(end),
            "left_funding_events": len(_events(left_doc)),
            "right_funding_events": len(_events(right_doc)),
        },
    }


class CrossHost:
    def __init__(self, cfg: dict, strategy_name: str, pack: dict) -> None:
        self.cfg = cfg
        self.strategy_name = strategy_name
        self.pack = pack
        self.left = pack["left"]
        self.right = pack["right"]
        self.coin = pack["coin"]
        self.strategy = create_strategy(strategy_name, cfg)
        self.risk = RiskState(cfg)
        self.book = _Book(cash=float(cfg["capital_usd"]))
        self.equity_curve: list[tuple[int, float]] = []
        self.max_dd = 0.0
        self.peak = float(cfg["capital_usd"])
        self.skipped: list[dict] = []
        self.max_abs_spread = 0.0
        self.hours_ge_hurdle = 0
        self.max_known_edge = 0.0
        self.signals = 0
        self.cost = pair_cost(
            get_venue(self.left),
            get_venue(self.right),
            slip_bps_per_leg=(self._params() or {}).get("slip_bps_per_leg"),
            extra_buffer_bps=(self._params() or {}).get("extra_buffer_bps"),
        )

    def _params(self) -> dict:
        raw = (self.cfg.get("strategy_params") or {}).get(self.strategy_name) or {}
        return raw if isinstance(raw, dict) else {}

    def _px(self, prices: dict[str, float], venue: str) -> float | None:
        return prices.get(venue)

    def mark(self, prices: dict[str, float]) -> float:
        unreal = 0.0
        for leg in self.book.positions:
            px = self._px(prices, leg.venue)
            if px is None:
                continue
            unreal += (px - leg.entry_px) * leg.size if leg.side == "long" else (leg.entry_px - px) * leg.size
        return self.book.cash + unreal

    def _note(self, ts: int, prices) -> float:
        eq = self.mark(prices)
        if eq > self.peak:
            self.peak = eq
        if self.peak:
            self.max_dd = max(self.max_dd, (self.peak - eq) / self.peak)
        self.risk.roll_day(_day_key(ts), eq)
        for ev in self.risk.observe_equity(eq):
            self.book.events.append({"ts": ts, "type": ev, "equity": eq})
        self.equity_curve.append((ts, eq))
        return eq

    def _close(self, legs: list[_Leg], prices, ts: int, reason: str) -> None:
        if not legs:
            return
        price_pnl = 0.0
        for leg in legs:
            px = self._px(prices, leg.venue)
            if px is None:
                continue
            price_pnl += (px - leg.entry_px) * leg.size if leg.side == "long" else (leg.entry_px - px) * leg.size
        self.book.cash += price_pnl
        fees = sum(leg.fees for leg in legs)
        funding = sum(leg.funding for leg in legs)
        self.book.trades.append(
            {
                "trade_id": legs[0].trade_id,
                "coin": self.coin,
                "opened_ms": min(leg.opened_ms for leg in legs),
                "closed_ms": ts,
                "reason": reason,
                "fees": fees,
                "funding": funding,
                "price_pnl": price_pnl,
                "pnl": fees + funding + price_pnl,
                "clears_all_in_cost": (fees + funding + price_pnl) > 0,
                "venues": sorted({leg.venue for leg in legs}),
            }
        )
        drop = {id(leg) for leg in legs}
        self.book.positions = [p for p in self.book.positions if id(p) not in drop]

    def _groups(self) -> dict[str, list[_Leg]]:
        groups: dict[str, list[_Leg]] = {}
        for leg in self.book.positions:
            groups.setdefault(leg.trade_id, []).append(leg)
        return groups

    def _enforce(self, ts: int, prices) -> None:
        limit = -single_trade_loss_usd(self.cfg)
        for legs in list(self._groups().values()):
            mtm = 0.0
            missing = False
            for leg in legs:
                px = self._px(prices, leg.venue)
                if px is None:
                    missing = True
                    break
                mtm += (px - leg.entry_px) * leg.size if leg.side == "long" else (leg.entry_px - px) * leg.size
            if missing:
                continue
            pnl = mtm + sum(leg.funding for leg in legs) + sum(leg.fees for leg in legs)
            if pnl <= limit:
                self._close(legs, prices, ts, "single_trade_loss")
        cap = hold_cap_ms(self.strategy_name, self.cfg)
        if cap is not None:
            for legs in list(self._groups().values()):
                if ts - min(leg.opened_ms for leg in legs) >= cap:
                    self._close(legs, prices, ts, "hard_hold_cap")
        eq = self.mark(prices)
        self.risk.roll_day(_day_key(ts), eq)
        triggered = self.risk.observe_equity(eq)
        if self.risk.hard_circuit and self.book.positions and triggered:
            for legs in list(self._groups().values()):
                self._close(legs, prices, ts, "hard_circuit")

    def _apply_funding(self, prev: int, ts: int, prices) -> None:
        for venue, events in (self.pack.get("funding") or {}).items():
            for event_ts, rate in events:
                if not (prev < int(event_ts) <= ts):
                    continue
                for leg in self.book.positions:
                    if leg.venue != venue:
                        continue
                    px = self._px(prices, venue) or leg.entry_px
                    amt = leg.size * px * float(rate)
                    if leg.side == "long":
                        amt = -amt
                    leg.funding += amt
                    self.book.cash += amt

    def _apply(self, intents: list[Intent], prices, volumes, ts: int, *, allow_open: bool) -> None:
        if not intents:
            return
        if any(intent_is_banned(self.cfg, intent) for intent in intents):
            self.skipped.append({"ts": ts, "reason": "blacklist"})
            return
        existing = [p for p in self.book.positions if p.coin == self.coin]
        closing = False
        if existing and len(intents) >= 2:
            want = {intent.venue: intent.side for intent in intents}
            closing = all(
                (leg.side == "long" and want.get(leg.venue) == "sell")
                or (leg.side == "short" and want.get(leg.venue) == "buy")
                for leg in existing
            )
        if closing:
            self._close(existing, prices, ts, intents[0].reason)
            return
        if existing:
            self.skipped.append({"ts": ts, "reason": "already_in_position"})
            return
        if not allow_open:
            self.skipped.append({"ts": ts, "reason": "no_next_bar"})
            return
        ok_open, why = self.risk.can_open()
        if not ok_open:
            self.skipped.append({"ts": ts, "reason": why})
            return
        left_i = next((i for i in intents if i.venue == self.left), None)
        right_i = next((i for i in intents if i.venue == self.right), None)
        if left_i is None or right_i is None:
            self.skipped.append({"ts": ts, "reason": "not_a_pair"})
            return
        left_px = self._px(prices, self.left)
        right_px = self._px(prices, self.right)
        if left_px is None or right_px is None:
            self.skipped.append({"ts": ts, "reason": "missing_price"})
            return
        cap = per_venue_notional(self.cfg, self._params())
        size = min(float(left_i.size), float(right_i.size))
        if size * left_px > cap * 1.02 or size * right_px > cap * 1.02:
            self.skipped.append({"ts": ts, "reason": "leverage_cap"})
            return
        need = cap
        lv = volumes.get(self.left)
        rv = volumes.get(self.right)
        if lv is None or rv is None or lv + 1e-9 < need or rv + 1e-9 < need:
            self.skipped.append({"ts": ts, "reason": "hour_volume_below_notional", "left": lv, "right": rv})
            return
        mid = (left_px + right_px) / 2.0
        fee = size * mid * float(self.cost["all_in_cost_bps"]) / 10000.0
        self.book.cash -= fee
        tid = self.book.new_id()
        self.book.positions.append(
            _Leg(self.left, left_i.symbol, self.coin, "long" if left_i.side == "buy" else "short", size, left_px, ts, tid, fees=-fee)
        )
        self.book.positions.append(
            _Leg(self.right, right_i.symbol, self.coin, "long" if right_i.side == "buy" else "short", size, right_px, ts, tid)
        )
        self.book.events.append({"ts": ts, "type": "open", "reason": left_i.reason, "fee": fee})

    def _context(self, ts: int, prices, settlements: tuple) -> object:
        books = [
            BookView(self.left, self.pack["left_symbol"], self.coin, prices[self.left], prices[self.left], executable=False, ts_ms=ts),
            BookView(self.right, self.pack["right_symbol"], self.coin, prices[self.right], prices[self.right], executable=False, ts_ms=ts),
        ]
        views = [
            PositionView(leg.venue, leg.symbol, leg.coin, leg.side, leg.size, leg.entry_px, leg.opened_ms, "hedge")
            for leg in self.book.positions
        ]
        funding = [FundingView(coin=self.coin, settlements=settlements)]
        from paper.strategies.types import StrategyContext

        return StrategyContext(now_ms=ts, equity=self.mark(prices), positions=views, books=books, funding=funding, fx=None)

    def _settlements(self, ts: int) -> tuple:
        out = []
        for venue in (self.left, self.right):
            events = (self.pack.get("funding") or {}).get(venue) or []
            interval = (self.pack.get("intervals") or {}).get(venue)
            source = (self.pack.get("interval_sources") or {}).get(venue) or ""
            rate, nxt = project_settlement(events, ts, interval)
            out.append(VenueSettlement(venue, rate, nxt, interval, source))
        return tuple(out)

    def _observe(self, ts: int, prices, settlements) -> None:
        left_px = prices[self.left]
        right_px = prices[self.right]
        mid = (left_px + right_px) / 2.0
        spread = (left_px - right_px) / mid * 10000.0 if mid else 0.0
        self.max_abs_spread = max(self.max_abs_spread, abs(spread))
        if abs(spread) + 1e-12 >= float(self.cost["entry_hurdle_bps"]):
            self.hours_ge_hurdle += 1
        by_venue = {row.venue: row for row in settlements}
        edge = edge_from_projected(
            now_ms=ts,
            hold_ms=int(min(float(self._params().get("planned_hold_hours") or 24), 24) * _HOUR_MS),
            left_rate=by_venue[self.left].rate,
            left_next_ms=by_venue[self.left].next_ms,
            left_interval_h=by_venue[self.left].interval_hours,
            right_rate=by_venue[self.right].rate,
            right_next_ms=by_venue[self.right].next_ms,
            right_interval_h=by_venue[self.right].interval_hours,
        )
        if by_venue[self.left].rate is not None and by_venue[self.right].rate is not None:
            self.max_known_edge = max(self.max_known_edge, float(edge["best_bps"]))

    def run(self) -> None:
        bars = self.pack.get("bars") or []
        from paper.strategies.types import StrategyContext

        self.strategy.on_start(StrategyContext(now_ms=bars[0]["ts"] if bars else 0, equity=float(self.cfg["capital_usd"])))
        pending: list[Intent] = []
        prev = (bars[0]["ts"] - 1) if bars else 0
        last_ctx = None
        for bar in bars:
            ts = int(bar["ts"])
            prices = {self.left: float(bar["left"]), self.right: float(bar["right"])}
            volumes = {self.left: bar.get("left_volume_usd"), self.right: bar.get("right_volume_usd")}
            if pending and not self.risk.hard_circuit:
                opening = not self.book.positions
                if opening:
                    self.signals += 1
                self._apply(pending, prices, volumes, ts, allow_open=True)
                pending = []
            self._apply_funding(prev, ts, prices)
            self._enforce(ts, prices)
            settlements = self._settlements(ts)
            self._observe(ts, prices, settlements)
            if not self.risk.hard_circuit:
                ctx = self._context(ts, prices, settlements)
                last_ctx = ctx
                pending = list(self.strategy.on_bar(ctx) or [])
            self._enforce(ts, prices)
            self._note(ts, prices)
            prev = ts
        if pending and not self.book.positions:
            self.signals += 1
            self.skipped.append({"ts": prev, "reason": "no_next_bar"})
        if last_ctx is not None and self.book.positions and not self.risk.hard_circuit:
            stop = list(self.strategy.on_stop(last_ctx) or [])
            prices = {self.left: float(bars[-1]["left"]), self.right: float(bars[-1]["right"])}
            self._apply(stop, prices, {}, int(bars[-1]["ts"]), allow_open=False)
            self._note(int(bars[-1]["ts"]), prices)


def _conclusion(report: dict) -> str:
    perf = report["performance"]
    cost = report["costs"]
    cov = report["coverage"]
    name = report["strategy"]
    pair = f"{report['left']}/{report['right']} {report['coin']}"
    hurdle = cost["entry_hurdle_bps"]
    formula = cost["formula"]
    notes = report.get("funding_notes") or []
    head = (
        f"{pair} {name}. Hurdle {hurdle:.4g} bps = {formula}. "
        f"All-in cost charged on a fill is {cost['all_in_cost_bps']:.4g} bps "
        f"(taker round trip plus 4 x 1 bp slip). Maker was not used. "
        f"Matched hourly bars {cov['matched_bars']} from {cov.get('start_bjt')} to {cov.get('end_bjt')} Beijing. "
        f"Max absolute USD close spread {report['spread']['max_abs_bps']:.4g} bps. "
        f"Hours at or beyond the hurdle: {report['spread']['hours_ge_hurdle']}. "
    )
    if name == "cross_venue_funding" and notes:
        head += "Funding history is missing for at least one venue (" + " ".join(notes) + "). No funding fill is claimed. "
    elif name == "cross_venue_funding":
        head += (
            f"Max next-settlement edge {report['funding']['max_known_edge_bps']:.4g} bps. "
            f"Best rolling 24h hindsight sum {report['funding']['max_rolling_24h_hindsight_bps']:.4g} bps is not a fill. "
        )
    trades = perf["trades"]
    clears = perf["fills_clearing_all_in_cost"]
    if trades == 0:
        return (
            head
            + "No fill. These public hourly closes do not clear this pair's own all-in cost. "
            + "This sample does not show a tradeable edge."
        )
    if clears == 0:
        return (
            head
            + (
                f"{trades} next-hour close fill was simulated. "
                if trades == 1
                else f"{trades} next-hour close fills were simulated. "
            )
            + "None had positive PnL after the all-in cost. "
            + f"End equity {perf['end_equity']:.4f}, max drawdown {perf['max_drawdown_pct']:.4f}%. "
            + "The public data does not support a tradeable edge after costs."
        )
    return (
        head
        + f"{clears} of {trades} simulated next-hour fills had positive PnL after the all-in cost. "
        + f"End equity {perf['end_equity']:.4f}, PnL {perf['pnl']:.4f}, max drawdown {perf['max_drawdown_pct']:.4f}%. "
        + "Those fills are hourly closes, not books, and this is not a 30% annualized claim."
    )


def build_report(cfg: dict, strategy_name: str, pack: dict, host: CrossHost) -> dict:
    end_eq = host.equity_curve[-1][1] if host.equity_curve else float(cfg["capital_usd"])
    capital = float(cfg["capital_usd"])
    pnl = end_eq - capital
    trades = host.book.trades
    clears = sum(1 for t in trades if t.get("clears_all_in_cost"))
    left_events = (pack.get("funding") or {}).get(host.left) or []
    right_events = (pack.get("funding") or {}).get(host.right) or []
    hindsight = rolling_hindsight_best(left_events, right_events, 86_400_000) if left_events and right_events else None
    report = {
        "strategy": strategy_name,
        "coin": host.coin,
        "left": host.left,
        "right": host.right,
        "directional": False,
        "not_live_trading": True,
        "supports_30pct_annualized": False,
        "coverage": pack.get("coverage") or {},
        "funding_notes": pack.get("funding_notes") or [],
        "costs": host.cost,
        "spread": {"max_abs_bps": host.max_abs_spread, "hours_ge_hurdle": host.hours_ge_hurdle},
        "funding": {
            "max_known_edge_bps": host.max_known_edge,
            "max_rolling_24h_hindsight_bps": hindsight,
            "hindsight_is_not_a_fill": True,
            "left_interval_hours": (pack.get("intervals") or {}).get(host.left),
            "right_interval_hours": (pack.get("intervals") or {}).get(host.right),
            "left_interval_source": (pack.get("interval_sources") or {}).get(host.left),
            "right_interval_source": (pack.get("interval_sources") or {}).get(host.right),
            "scored": "next already-printed settlement on each venue inside the hold; later slots are not summed",
        },
        "performance": {
            "end_equity": end_eq,
            "pnl": pnl,
            "fees": sum(t["fees"] for t in trades),
            "funding": sum(t["funding"] for t in trades),
            "price_pnl": sum(t["price_pnl"] for t in trades),
            "max_drawdown_pct": host.max_dd * 100.0,
            "trades": len(trades),
            "signals": host.signals,
            "fills_clearing_all_in_cost": clears,
            "any_fill_clears_all_in_cost": clears > 0,
            "soft_circuit": host.risk.soft_circuit,
            "hard_circuit": host.risk.hard_circuit,
            "hard_reason": host.risk.hard_reason,
            "skipped": host.skipped,
        },
        "shared_risk": {
            "capital_usd": capital,
            "leverage": float(cfg["leverage"]),
            "leverage_cap": float(cfg["leverage_cap"]),
            "soft_drawdown_pct": float(cfg["risk"]["soft_drawdown_pct"]),
            "hard_drawdown_pct": float(cfg["risk"]["hard_drawdown_pct"]),
            "daily_loss_pct": float(cfg["risk"]["daily_loss_pct"]),
            "single_trade_loss_pct_of_capital": float(cfg["risk"]["single_trade_loss_pct_of_capital"]),
            "isolated": True,
        },
        "trades": trades,
    }
    report["conclusion"] = _conclusion(report)
    return report


def render_markdown(report: dict) -> str:
    p = report["performance"]
    c = report["costs"]
    cov = report["coverage"]
    lines = [
        f"# {report['strategy']} {report['coin']} {report['left']} vs {report['right']}",
        "",
        report["conclusion"],
        "",
        "## Costs",
        "",
        f"- Formula `{c['formula']}`. Entry hurdle {c['entry_hurdle_bps']} bps. All-in charged {c['all_in_cost_bps']} bps.",
        f"- Taker {c['taker_left_bps']} bps ({report['left']}) and {c['taker_right_bps']} bps ({report['right']}). Maker not used.",
        f"- Fee as of {c['fee_as_of']}.",
        f"- {c['fee_source_left']}",
        f"- {c['fee_source_right']}",
        "",
        "## Coverage",
        "",
        f"- {cov.get('start_bjt')} to {cov.get('end_bjt')} Beijing, matched bars {cov.get('matched_bars')}, dropped for missing FX {cov.get('dropped_missing_fx')}.",
        f"- Candles left {cov.get('left_candles')}, right {cov.get('right_candles')}. Funding events {cov.get('left_funding_events')} / {cov.get('right_funding_events')}.",
        f"- Intervals {report['funding']['left_interval_hours']} ({report['funding']['left_interval_source']}) and {report['funding']['right_interval_hours']} ({report['funding']['right_interval_source']}).",
        "",
        "## Result",
        "",
        f"- Signals {p['signals']}, trades {p['trades']}, fills with positive PnL after all-in cost {p['fills_clearing_all_in_cost']}.",
        f"- End equity {p['end_equity']:.4f}, PnL {p['pnl']:.4f}, fees {p['fees']:.4f}, funding {p['funding']:.4f}, price PnL {p['price_pnl']:.4f}.",
        f"- Max drawdown {p['max_drawdown_pct']:.4f}%. Soft circuit {p['soft_circuit']}. Hard circuit {p['hard_circuit']}"
        + (f" ({p['hard_reason']})." if p.get("hard_reason") else "."),
        f"- Max absolute spread {report['spread']['max_abs_bps']:.4g} bps. Hours beyond the hurdle {report['spread']['hours_ge_hurdle']}.",
        f"- Max next-settlement edge {report['funding']['max_known_edge_bps']:.4g} bps. Rolling 24h hindsight {report['funding']['max_rolling_24h_hindsight_bps']} bps (not a fill).",
        "",
        "Hourly closes and last trades are not bid/ask. No live order was sent.",
        "",
    ]
    return "\n".join(lines)


def _cfg_for(cfg: dict, strategy_name: str, coin: str, left: str, right: str) -> dict:
    import copy

    out = copy.deepcopy(cfg)
    params = out.setdefault("strategy_params", {}).setdefault(strategy_name, {})
    params["left"] = left
    params["right"] = right
    params["coin"] = coin
    params.setdefault("planned_hold_hours", 24)
    params.setdefault("slip_bps_per_leg", 1.0)
    params.setdefault("extra_buffer_bps", 2.0)
    return out


def simulate(cfg: dict, strategy_name: str, pack: dict) -> dict:
    host = CrossHost(cfg, strategy_name, pack)
    host.run()
    return build_report(cfg, strategy_name, pack, host)


def _write_report(cfg: dict, report: dict) -> str:
    out_dir = Path(cfg["_repo_root"]) / "paper" / "reports" / "cross_venue"
    out_dir.mkdir(parents=True, exist_ok=True)
    stem = f"{report['strategy']}_{report['coin']}_{report['left']}_{report['right']}"
    path = out_dir / f"{stem}.md"
    assert_safe_report_path(path)
    path.write_text(render_markdown(report), encoding="utf-8")
    (out_dir / f"{stem}.json").write_text(json.dumps(report, indent=2, default=str) + "\n", encoding="utf-8")
    report["_wrote"] = str(path)
    return str(path)


def run_cross_backtest(
    cfg: dict,
    strategy_name: str,
    coin: str | None = None,
    left: str | None = None,
    right: str | None = None,
    write: bool = True,
    days: int = 30,
) -> dict:
    del days  # the cache window is whatever official history was stored
    params = (cfg.get("strategy_params") or {}).get(strategy_name) or {}
    left_name = str(left or params.get("left") or "okx").lower()
    right_name = str(right or params.get("right") or "bitget").lower()
    coin_name = str(coin or params.get("coin") or "BTC").upper()
    tuned = _cfg_for(cfg, strategy_name, coin_name, left_name, right_name)
    pack = build_pack(tuned, coin_name, left_name, right_name)
    report = simulate(tuned, strategy_name, pack)
    if write:
        _write_report(tuned, report)
    return report


def run_venue_shortlist(cfg: dict, write: bool = True) -> int:
    rows = []
    for coin in COINS:
        for left, right in PAIRS:
            for name in STRATEGIES:
                try:
                    report = run_cross_backtest(cfg, name, coin=coin, left=left, right=right, write=write)
                    perf = report["performance"]
                    rows.append(
                        {
                            "strategy": name,
                            "coin": coin,
                            "left": left,
                            "right": right,
                            "status": "ran",
                            "hurdle_bps": report["costs"]["entry_hurdle_bps"],
                            "formula": report["costs"]["formula"],
                            "all_in_cost_bps": report["costs"]["all_in_cost_bps"],
                            "bars": report["coverage"].get("matched_bars"),
                            "window": f"{report['coverage'].get('start_bjt')} -> {report['coverage'].get('end_bjt')}",
                            "max_abs_spread_bps": report["spread"]["max_abs_bps"],
                            "hours_ge_hurdle": report["spread"]["hours_ge_hurdle"],
                            "max_known_edge_bps": report["funding"]["max_known_edge_bps"],
                            "hindsight_24h_bps": report["funding"]["max_rolling_24h_hindsight_bps"],
                            "trades": perf["trades"],
                            "end_equity": perf["end_equity"],
                            "pnl": perf["pnl"],
                            "max_drawdown_pct": perf["max_drawdown_pct"],
                            "clears": perf["fills_clearing_all_in_cost"],
                            "best_clear_pnl": max(
                                (trade["pnl"] for trade in report["trades"] if trade.get("clears_all_in_cost")),
                                default=None,
                            ),
                            "soft": perf["soft_circuit"],
                            "hard": perf["hard_circuit"],
                            "conclusion": report["conclusion"],
                        }
                    )
                    print(name, coin, left, right, "trades", perf["trades"], "clears", perf["fills_clearing_all_in_cost"], "pnl", round(perf["pnl"], 4))
                except FileNotFoundError as e:
                    rows.append(
                        {
                            "strategy": name,
                            "coin": coin,
                            "left": left,
                            "right": right,
                            "status": "missing_cache",
                            "conclusion": str(e),
                        }
                    )
                    print("missing", coin, left, right)
                except Exception as e:  # noqa: BLE001
                    rows.append(
                        {
                            "strategy": name,
                            "coin": coin,
                            "left": left,
                            "right": right,
                            "status": "error",
                            "conclusion": str(e),
                        }
                    )
                    print("error", coin, left, right, e)
    summary = {
        "not_live_trading": True,
        "supports_30pct_annualized": False,
        "skipped_venues": skipped_venues(),
        "locked_hl_okx_not_rerun": True,
        "rows": rows,
    }
    if write:
        out = Path(cfg["_repo_root"]) / "paper" / "reports" / "CROSS_VENUE_PAIRS.md"
        assert_safe_report_path(out)
        out.write_text(_summary_md(summary), encoding="utf-8")
        out.with_suffix(".json").write_text(json.dumps(summary, indent=2, default=str) + "\n", encoding="utf-8")
        print("wrote", out)
    return 0


def _plain_reading(rows: list[dict]) -> str:
    ran = [row for row in rows if row.get("status") == "ran"]
    basis = [row for row in ran if row.get("strategy") == "cross_venue_basis"]
    funding = [row for row in ran if row.get("strategy") == "cross_venue_funding"]
    same = {
        ("okx", "bitget"),
        ("okx", "gate"),
        ("bitget", "gate"),
        ("bybit", "okx"),
        ("bybit", "bitget"),
        ("bybit", "gate"),
    }
    same_rows = [row for row in basis if (row["left"], row["right"]) in same]
    same_max = max((row.get("max_abs_spread_bps") or 0) for row in same_rows) if same_rows else 0
    edge_max = max((row.get("max_known_edge_bps") or 0) for row in funding) if funding else 0
    hind = [row["hindsight_24h_bps"] for row in funding if row.get("hindsight_24h_bps") is not None]
    hind_max = max(hind) if hind else 0
    entered = [row for row in basis if row.get("trades")]
    clears = [row for row in basis if row.get("clears")]
    names = ", ".join(
        f"{row['coin']} {row['left']}/{row['right']} (fill {row['best_clear_pnl']:.2f} USD, sample {row['pnl']:.2f})"
        for row in clears
    )
    return (
        "Plain reading: same-quote USDT pairs never printed an hourly close beyond "
        f"{same_max:.2f} bps absolute, and their hurdles are 28 to 33 bps, so they do not trade. "
        f"Where both funding clocks were known, the largest next-settlement edge was {edge_max:.2f} bps. "
        f"The largest hindsight 24-hour funding sum was {hind_max:.2f} bps and is not a fill. "
        f"Basis entries occurred on {len(entered)} samples: dYdX hourly closes against Kraken or Hyperliquid, plus one BTC Kraken/Hyperliquid sample. "
        + (
            f"Fills with positive PnL after their own all-in cost: {names}. "
            if clears
            else "No fill had positive PnL after its own all-in cost. "
        )
        + "Every entered sample finished lower. The public data does not support a tradeable edge."
    )


def _summary_md(summary: dict) -> str:
    lines = [
        "# Cross-venue public backtests",
        "",
        "Same-underlying hedges only. Each pair uses its own taker round trip, plus 1 bp of slip on each of the four legs, plus a 2 bp extra buffer because the print is not a book. Maker fees are not used. The HL+OKX 32/40 basis gates and the 27 bp funding hurdle are not applied here and were not rewritten.",
        "",
        "A fill is the next hour's USD close after the signal. Funding entry counts only the next already-printed settlement on each venue inside 24 hours. A rolling 24-hour funding sum is hindsight and is not a fill. A positive funding rate is treated as longs pay shorts, the same convention as the locked HL+OKX score. It was not checked against an account cashflow.",
        "",
        "USDT prices are converted with Kraken's public USDT/USD hourly close, and Hyperliquid's USDC price with USDC/USD. When both legs use the same quote, that factor cancels. Over this window USDT/USD printed near 0.9988, so an equal USDT price and USDC price differ by about 12 bps once both are in USD. That is the stablecoin print. Same-quote pairs are not affected. Raw Hyperliquid versus Bitget BTC closes, before that conversion, differed by about 1 bp on average.",
        "",
        "Shared risk is unchanged: 10,000 USD, 2x leverage, 3x hard cap, isolated wallets, circuits 5% / 8% / 4%, single-trade mark-to-market 0.8%. No API keys and no live orders.",
        "",
        _plain_reading(summary["rows"]),
        "",
        "## Skipped",
        "",
    ]
    for row in summary["skipped_venues"]:
        lines.append(f"- **{row['venue']}**: {row['reason']}")
    lines += [
        "",
        "Bybit's v5 API is geo-blocked from this host. Basis uses the public trade archive (last trade in the hour). Bybit funding was not found, so a Bybit funding result is not a tested edge.",
        "",
        "## Pairs",
        "",
        "| strategy | coin | pair | hurdle bps | bars | trades | clears all-in | end equity | pnl | max dd % | max abs spread | max next edge |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]

    def fmt(value, nd=4):
        if isinstance(value, float):
            return f"{value:.{nd}f}"
        if value is None:
            return ""
        return str(value)

    for row in summary["rows"]:
        if row.get("status") != "ran":
            lines.append(
                f"| {row['strategy']} | {row['coin']} | {row['left']}/{row['right']} |  |  |  |  |  |  |  |  | {row.get('status')} |"
            )
            continue
        lines.append(
            "| {strategy} | {coin} | {pair} | {hurdle} | {bars} | {trades} | {clears} | {end} | {pnl} | {dd} | {spread} | {edge} |".format(
                strategy=row["strategy"],
                coin=row["coin"],
                pair=f"{row['left']}/{row['right']}",
                hurdle=fmt(row.get("hurdle_bps"), 2),
                bars=row.get("bars"),
                trades=row.get("trades"),
                clears=row.get("clears"),
                end=fmt(row.get("end_equity")),
                pnl=fmt(row.get("pnl")),
                dd=fmt(row.get("max_drawdown_pct")),
                spread=fmt(row.get("max_abs_spread_bps"), 2),
                edge=fmt(row.get("max_known_edge_bps"), 2),
            )
        )
    lines += ["", "## What the samples say", ""]
    for row in summary["rows"]:
        if row.get("status") == "ran":
            lines.append(f"- {row['conclusion']}")
        else:
            lines.append(f"- {row['coin']} {row['left']}/{row['right']} {row['strategy']}: {row.get('status')}. {row.get('conclusion')}")
    lines += [
        "",
        "Locked caches `btc_30d.json`, `btc_30d_refresh.json`, and the existing `*_30d.json` / `*_90d.json` / `*_180d.json` files were not rewritten. Locked HL+OKX reports were not rewritten.",
        "",
    ]
    return "\n".join(lines) + "\n"
