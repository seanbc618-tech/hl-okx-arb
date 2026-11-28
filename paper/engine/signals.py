"""Entry/exit signal rules. Thresholds are not loosened."""
from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from paper.config import (
    converge_bps,
    entry_threshold_bps,
    is_major,
    planned_notional,
    stop_adverse_bps,
    symbol_spec,
)
from paper.engine.books import Book, depth_within_bps
from paper.engine.universe import is_banned_from_cfg, same_underlying_ok


@dataclass
class Snapshot:
    coin: str
    ts_ms: int
    okx_bid: float
    okx_ask: float
    okx_mid: float
    okx_index: float | None
    okx_mark: float | None
    hl_bid: float
    hl_ask: float
    hl_mid: float
    hl_oracle: float | None
    hl_mark: float | None
    okx_book: Book
    hl_book: Book
    okx_funding_rate: float | None  # per current interval
    okx_funding_time_ms: int | None
    okx_interval_hours: float | None
    hl_funding_hourly: float | None
    usdc_usdt_mid: float | None
    source: str = "live"


@dataclass
class Decision:
    action: str  # enter_losh, enter_lhso, hold, exit, reject, flat
    reason: str
    details: dict[str, Any] = field(default_factory=dict)



def quote_freshness_ms(cfg: dict) -> int:
    risk = cfg["risk"]
    if risk.get("quote_freshness_ms") is not None:
        return int(risk["quote_freshness_ms"])
    return int(risk["book_stale_ms"])


def book_age_ms(book: Book, now_ms: int) -> int | None:
    """Age vs request-send time when available; else exchange ts.

    Using request_sent_ms avoids treating HL REST RTT (~1.6–2s) as book rot.
    """
    if book is None:
        return None
    if book.request_sent_ms is not None:
        return int(now_ms) - int(book.request_sent_ms)
    if book.ts_ms is not None:
        return int(now_ms) - int(book.ts_ms)
    return None


def bps(num: float, den: float) -> float | None:
    if den is None or den == 0:
        return None
    return (num / den) * 10000.0


def local_premium_okx(s: Snapshot) -> float | None:
    if not s.okx_index:
        return None
    return bps(s.okx_mid - s.okx_index, s.okx_index)


def local_premium_hl(s: Snapshot) -> float | None:
    if not s.hl_oracle:
        return None
    return bps(s.hl_mid - s.hl_oracle, s.hl_oracle)


def local_spread_bps(s: Snapshot) -> float | None:
    a, b = local_premium_okx(s), local_premium_hl(s)
    if a is None or b is None:
        return None
    return a - b


def avg_mid(s: Snapshot) -> float:
    return (s.okx_mid + s.hl_mid) / 2.0


def exec_losh_bps(s: Snapshot) -> float | None:
    """Buy OKX ask, sell HL bid. Positive = you pay a premium to put this on."""
    mid = avg_mid(s)
    return bps(s.okx_ask - s.hl_bid, mid)


def exec_lhso_bps(s: Snapshot) -> float | None:
    """Buy HL ask, sell OKX bid."""
    mid = avg_mid(s)
    return bps(s.hl_ask - s.okx_bid, mid)


def committed_funding_8h_bps(s: Snapshot, direction: str) -> float:
    """Only the next published payments, not an annualized projection.

    OKX: current period rate if we will hold through fundingTime (caller decides).
    HL: only the next one hour (not ×8), converted to an 8h-comparable *only*
    if we also include OKX's full period — PLAN says do not multiply HL hourly
    by 8 as a promise. For the entry gate we add:
      - OKX next settlement rate (if holding across it)
      - HL *one* hourly rate
    So this is a conservative, small add-on, not 8 hours of HL carry.
    """
    okx = s.okx_funding_rate or 0.0
    hl_1h = s.hl_funding_hourly or 0.0
    # direction long_okx_short_hl: -okx + hl_1h
    if direction == "losh":
        net = -okx + hl_1h
    else:
        net = -hl_1h + okx
    return net * 10000.0


def _depth_ok(s: Snapshot, cfg: dict, direction: str, notional: float) -> tuple[bool, dict]:
    mid_o, mid_h = s.okx_mid, s.hl_mid
    # sides we take
    if direction == "losh":
        # buy OKX asks, sell HL bids
        d_okx = depth_within_bps(s.okx_book.asks, mid_o, 2.0, "ask")
        d_hl = depth_within_bps(s.hl_book.bids, mid_h, 2.0, "bid")
    else:
        d_okx = depth_within_bps(s.okx_book.bids, mid_o, 2.0, "bid")
        d_hl = depth_within_bps(s.hl_book.asks, mid_h, 2.0, "ask")
    info = {
        "okx_depth_2bps": d_okx,
        "hl_depth_2bps": d_hl,
        "planned_notional": notional,
    }
    general = float(cfg["risk"]["depth_multiple_general"])
    if min(d_okx, d_hl) < general * notional:
        info["fail"] = "general_depth"
        return False, info
    # SOL special rule (and any spec.enforce_2bps_depth_multiple)
    spec = symbol_spec(cfg, s.coin)
    mult = spec.get("enforce_2bps_depth_multiple")
    if s.coin == "SOL" and not mult:
        mult = float(cfg["risk"]["sol_depth_2bps_multiple"])
    if mult:
        # opposite-side (the side we take) must be >= 3x on BOTH venues
        if min(d_okx, d_hl) < float(mult) * notional:
            info["fail"] = "sol_or_special_2bps_depth"
            return False, info
    return True, info


def evaluate_entry(s: Snapshot, cfg: dict, *, now_ms: int, notional: float | None = None) -> Decision:
    ntl = notional if notional is not None else planned_notional(cfg)
    spec = symbol_spec(cfg, s.coin)
    if is_banned_from_cfg(s.coin, cfg) or is_banned_from_cfg(spec["okx_inst_id"], cfg) or is_banned_from_cfg(spec["hl_coin"], cfg):
        return Decision("reject", "blacklist", {})
    if not same_underlying_ok(spec["okx_inst_id"], spec["hl_coin"], s.coin, cfg):
        return Decision("reject", "underlying_mismatch", {})

    thr = entry_threshold_bps(cfg, s.coin)
    losh = exec_losh_bps(s)
    lhso = exec_lhso_bps(s)
    loc = local_spread_bps(s)
    details = {
        "exec_losh_bps": losh,
        "exec_lhso_bps": lhso,
        "local_spread_bps": loc,
        "threshold_bps": thr,
        "okx_funding_rate": s.okx_funding_rate,
        "hl_funding_hourly": s.hl_funding_hourly,
    }

    # USDC-USDT halt
    if s.usdc_usdt_mid is not None:
        fx = (s.usdc_usdt_mid - 1.0) * 10000.0
        details["usdc_usdt_bps"] = fx
        if abs(fx) > float(cfg["risk"]["usdc_usdt_halt_bps"]):
            return Decision("reject", "usdc_usdt_halt", details)

    # mark vs mid
    if s.okx_mark and s.okx_mid:
        if abs(bps(s.okx_mark - s.okx_mid, s.okx_mid) or 0) > float(cfg["risk"]["mark_mid_diverge_halt_bps"]):
            return Decision("reject", "okx_mark_mid_diverge", details)
    if s.hl_mark and s.hl_mid:
        if abs(bps(s.hl_mark - s.hl_mid, s.hl_mid) or 0) > float(cfg["risk"]["mark_mid_diverge_halt_bps"]):
            return Decision("reject", "hl_mark_mid_diverge", details)

    # funding blackout
    if s.okx_funding_time_ms:
        dt = s.okx_funding_time_ms - now_ms
        if 0 <= dt <= float(cfg["risk"]["okx_funding_blackout_seconds"]) * 1000:
            return Decision("reject", "okx_funding_blackout", details)
    # HL hourly blackout: near next UTC hour
    next_hour = ((now_ms // 3_600_000) + 1) * 3_600_000
    if 0 <= next_hour - now_ms <= float(cfg["risk"]["hl_funding_blackout_seconds"]) * 1000:
        return Decision("reject", "hl_funding_blackout", details)

    # Quote freshness (separate from 2s/3s one-leg timeouts; not a looser entry threshold)
    stale = quote_freshness_ms(cfg)
    details["quote_freshness_ms"] = stale
    details["quote_freshness_note"] = (
        "network allowance for HL/OKX REST RTT, not a looser entry threshold"
    )
    for name, bk in (("okx", s.okx_book), ("hl", s.hl_book)):
        age = book_age_ms(bk, now_ms)
        details[f"{name}_book_age_ms"] = age
        if age is not None and age > stale:
            return Decision("reject", f"{name}_book_stale", details)

    if losh is None or lhso is None:
        return Decision("reject", "missing_exec", details)

    # Candidate directions: locked entry edge is -exec if exec is the premium you pay.
    # If exec_losh is negative, buying OKX / selling HL is immediately favorable.
    cand = []
    edge_losh = -losh + committed_funding_8h_bps(s, "losh")
    edge_lhso = -lhso + committed_funding_8h_bps(s, "lhso")
    details["edge_losh_bps"] = edge_losh
    details["edge_lhso_bps"] = edge_lhso
    details["committed_funding_losh_bps"] = committed_funding_8h_bps(s, "losh")
    details["committed_funding_lhso_bps"] = committed_funding_8h_bps(s, "lhso")

    if edge_losh >= thr:
        cand.append(("enter_losh", edge_losh))
    if edge_lhso >= thr:
        cand.append(("enter_lhso", edge_lhso))
    if not cand:
        return Decision("flat", "below_threshold_stay_flat", details)

    cand.sort(key=lambda x: -x[1])
    action, edge = cand[0]
    direction = "losh" if action == "enter_losh" else "lhso"

    # Local vs exec conflict
    conflict = float(cfg["risk"]["local_exec_conflict_abort_bps"])
    if loc is not None:
        # loc > 0 means OKX richer locally -> prefer short OKX (lhso)
        if loc > 0 and direction == "losh" and abs(loc) > conflict:
            return Decision("reject", "local_exec_conflict", details)
        if loc < 0 and direction == "lhso" and abs(loc) > conflict:
            return Decision("reject", "local_exec_conflict", details)

    ok, dinfo = _depth_ok(s, cfg, direction, ntl)
    details.update(dinfo)
    if not ok:
        return Decision("reject", dinfo.get("fail") or "insufficient_depth", details)

    details["selected_edge_bps"] = edge
    return Decision(action, "threshold_met", details)


def evaluate_exit(s: Snapshot, cfg: dict, position: dict, now_ms: int) -> Decision:
    """position: {direction: losh|lhso, entry_exec_bps, opened_ms, ...}"""
    direction = position["direction"]
    losh = exec_losh_bps(s)
    lhso = exec_lhso_bps(s)
    # current exec for the *holding* direction
    cur = losh if direction == "losh" else lhso
    entry = float(position["entry_exec_bps"])
    details = {
        "direction": direction,
        "entry_exec_bps": entry,
        "current_exec_bps": cur,
        "local_spread_bps": local_spread_bps(s),
    }
    if cur is None:
        return Decision("exit", "missing_exec_abnormal", details)

    # Adverse widening: entry_exec is the exec we paid (may be negative if favorable).
    # Unfavorable move = current exec increases (we would pay more to put it on now,
    # meaning the short leg is no longer rich / long no longer cheap).
    adverse = cur - entry
    stop = stop_adverse_bps(cfg, s.coin)
    details["adverse_bps"] = adverse
    details["stop_bps"] = stop
    if adverse >= stop:
        return Decision("exit", "stop_adverse", details)

    # Convergence: locked edge -exec shrinks toward 0; if current exec is near 0
    # (or positive small), the favorable gap has closed.
    tp = converge_bps(cfg, s.coin)
    if abs(cur) <= tp:
        return Decision("exit", "converged", details)

    # Time caps
    age_h = (now_ms - int(position["opened_ms"])) / 3_600_000.0
    details["hold_hours"] = age_h
    if age_h >= float(cfg["risk"]["hard_hold_hours"]):
        return Decision("exit", "hard_hold_cap", details)
    if age_h >= float(cfg["risk"]["max_hold_hours"]):
        return Decision("exit", "max_hold_cap", details)

    # Funding reversal: only published next payments
    fund = committed_funding_8h_bps(s, direction)
    details["committed_funding_bps"] = fund
    if fund <= -float(cfg["risk"]["funding_reversal_8h_bps"]):
        # only exit on reversal if we don't have a large remaining favorable exec
        if -cur < float(cfg["fees"]["major_entry_threshold_bps"]) / 2:
            return Decision("exit", "funding_reversal", details)

    return Decision("hold", "no_exit_trigger", details)
