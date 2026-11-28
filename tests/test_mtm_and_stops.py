from __future__ import annotations

from copy import deepcopy
from pathlib import Path

from paper.acceptance import _default_tiers, _live_fixture_btc, _shift_book
from paper.config import load_config
from paper.engine.clock import Clock
from paper.engine.portfolio import Portfolio
from paper.engine.runner import PaperEngine
from paper.engine.signals import evaluate_entry, quote_freshness_ms


def _stamp(snap, ts=None):
    ts = ts if ts is not None else snap.ts_ms
    snap.ts_ms = ts
    snap.okx_book.ts_ms = ts
    snap.hl_book.ts_ms = ts
    snap.okx_book.request_sent_ms = ts
    snap.hl_book.request_sent_ms = ts
    return snap


def _sync_px(s):
    s.okx_bid, s.okx_ask, s.okx_mid = s.okx_book.bid, s.okx_book.ask, s.okx_book.mid
    s.hl_bid, s.hl_ask, s.hl_mid = s.hl_book.bid, s.hl_book.ask, s.hl_book.mid
    s.okx_index = s.okx_mid
    s.okx_mark = s.okx_mid
    s.hl_oracle = s.hl_mid
    s.hl_mark = s.hl_mid
    return s


def _adverse_losh(snap, dpx: float):
    s = deepcopy(snap)
    s.okx_book = _shift_book(s.okx_book, -dpx)
    s.hl_book = _shift_book(s.hl_book, +dpx)
    return _sync_px(s)


def _eng(cfg, snap, tmp: Path):
    clock = Clock(snap.ts_ms)
    eng = PaperEngine(cfg, clock=clock, log_dir=tmp)
    okx, hl = _default_tiers(cfg)
    eng.last_okx_tiers["BTC"] = okx
    eng.last_hl_tiers["BTC"] = hl
    eng.last_usdc = snap.usdc_usdt_mid or 1.0
    return eng, clock


def _plant_flat_mtm(eng, snap, qty=0.1, fees=0.0):
    eng.portfolio.positions["BTC"] = {
        "direction": "losh",
        "qty": qty,
        "opened_ms": snap.ts_ms,
        "entry_exec_bps": 0.0,
        "okx_entry_px": snap.okx_bid,
        "hl_entry_px": snap.hl_ask,
        "fees": fees,
        "funding": 0.0,
    }


def test_timeouts_unchanged_freshness_is_five_seconds_network_allowance():
    cfg = load_config()
    assert cfg["risk"]["second_leg_send_deadline_ms"] == 2000
    assert cfg["risk"]["second_leg_fill_deadline_ms"] == 3000
    assert quote_freshness_ms(cfg) == 5000
    assert int(cfg["risk"]["book_stale_ms"]) == 5000
    snap = _stamp(_live_fixture_btc(cfg))
    snap.okx_book.ts_ms = snap.ts_ms - 10_000
    snap.hl_book.ts_ms = snap.ts_ms - 10_000
    d = evaluate_entry(snap, cfg, now_ms=snap.ts_ms + 2500)
    assert d.reason not in ("okx_book_stale", "hl_book_stale")
    d2 = evaluate_entry(snap, cfg, now_ms=snap.ts_ms + 6000)
    assert d2.reason in ("okx_book_stale", "hl_book_stale")
    assert "network allowance" in (d2.details.get("quote_freshness_note") or "")


def test_unrealized_included_in_equity():
    cfg = load_config()
    snap = _stamp(_live_fixture_btc(cfg))
    pf = Portfolio(cfg)
    qty = 0.1
    pf.positions["BTC"] = {
        "direction": "losh",
        "qty": qty,
        "okx_entry_px": snap.okx_bid,
        "hl_entry_px": snap.hl_ask,
        "fees": 0.0,
        "funding": 0.0,
    }
    assert abs(pf.unrealized_spread_usdt({"BTC": snap}, 1.0)) < 1e-8
    bad = _stamp(_adverse_losh(snap, 400.0), snap.ts_ms)
    fx = 1.0  # isolate the mark math from the USDC residual
    unreal = pf.unrealized_spread_usdt({"BTC": bad}, fx)
    assert abs(unreal + 80.0) < 1e-6
    eq = pf.equity(fx, {"BTC": bad})
    cash = pf.okx_usdt + pf.hl_usdc * fx
    assert abs(eq - (cash + unreal)) < 1e-8
    assert eq < cash


def test_single_trade_08pct_flattens_both_legs(tmp_path: Path):
    cfg = load_config()
    snap = _stamp(_live_fixture_btc(cfg))
    eng, clock = _eng(cfg, snap, tmp_path)
    _plant_flat_mtm(eng, snap, qty=0.1, fees=0.0)
    # 0.8% of 10_000 = 80; 0.1*(450+450)=90, under daily 4% / soft 5%.
    bad = _stamp(_adverse_losh(snap, 450.0), snap.ts_ms + 1000)
    clock.set(bad.ts_ms)
    eng.step_snapshots({"BTC": bad})
    assert "BTC" not in eng.portfolio.positions
    ev = (tmp_path / "events.jsonl").read_text()
    assert "single_trade_stop" in ev
    assert "single_trade_loss" in ev
    assert not eng.risk.soft_circuit
    assert not eng.risk.hard_circuit


def test_floating_loss_trips_soft_hard_and_daily(tmp_path: Path):
    cfg = load_config()
    snap = _stamp(_live_fixture_btc(cfg))

    # Soft: day-start at ~10k, rally peak to ~11k, then floating give-back to ~10.4k
    # (5.45% from peak, still above day-start - 4% of capital).
    eng, clock = _eng(cfg, snap, tmp_path / "soft")
    clock.set(snap.ts_ms)
    eng.step_snapshots({"BTC": _stamp(deepcopy(snap), snap.ts_ms)})
    eng.portfolio.okx_usdt = 5500
    eng.portfolio.hl_usdc = 5500 / (snap.usdc_usdt_mid or 1.0)
    clock.set(snap.ts_ms + 1000)
    eng.step_snapshots({"BTC": _stamp(deepcopy(snap), clock.now_ms())})
    assert eng.risk.peak_equity >= 10990
    assert not eng.risk.soft_circuit
    _plant_flat_mtm(eng, snap, qty=0.1, fees=0.0)
    soft_snap = _stamp(_adverse_losh(snap, 3000.0), snap.ts_ms + 2000)  # $600
    clock.set(soft_snap.ts_ms)
    eng.step_snapshots({"BTC": soft_snap})
    assert eng.risk.soft_circuit
    assert not eng.risk.hard_circuit
    ok, why = eng.risk.can_open()
    assert not ok and why == "soft_circuit"

    # Hard 8% from peak via floating (11k -> 10k is 9.09%); daily vs ~10k start is ~0.
    eng2, clock2 = _eng(cfg, snap, tmp_path / "hard")
    clock2.set(snap.ts_ms)
    eng2.step_snapshots({"BTC": _stamp(deepcopy(snap), snap.ts_ms)})
    eng2.portfolio.okx_usdt = 5500
    eng2.portfolio.hl_usdc = 5500 / (snap.usdc_usdt_mid or 1.0)
    clock2.set(snap.ts_ms + 1000)
    eng2.step_snapshots({"BTC": _stamp(deepcopy(snap), clock2.now_ms())})
    _plant_flat_mtm(eng2, snap, qty=0.1, fees=0.0)
    hard_snap = _stamp(_adverse_losh(snap, 5000.0), snap.ts_ms + 2000)  # $1000
    clock2.set(hard_snap.ts_ms)
    eng2.step_snapshots({"BTC": hard_snap})
    assert eng2.risk.hard_circuit
    ev = (tmp_path / "hard" / "events.jsonl").read_text()
    assert "hard_circuit" in ev
    assert "BTC" not in eng2.portfolio.positions

    # Daily 4% from day start (10k -> 9590) without 8% peak dd.
    eng3, clock3 = _eng(cfg, snap, tmp_path / "daily")
    clock3.set(snap.ts_ms)
    eng3.step_snapshots({"BTC": _stamp(deepcopy(snap), snap.ts_ms)})
    _plant_flat_mtm(eng3, snap, qty=0.1, fees=0.0)
    daily_snap = _stamp(_adverse_losh(snap, 2050.0), snap.ts_ms + 2000)  # $410
    clock3.set(daily_snap.ts_ms)
    eng3.step_snapshots({"BTC": daily_snap})
    assert eng3.risk.hard_circuit
    ev3 = (tmp_path / "daily" / "events.jsonl").read_text()
    assert "hard_circuit_daily_loss" in ev3
