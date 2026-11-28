from __future__ import annotations

from paper.config import load_config, planned_notional
from paper.engine.books import Book, Level
from paper.engine.signals import Snapshot, evaluate_entry, exec_losh_bps


def _book(bid, ask, sz=10.0, ts=1_000_000):
    return Book([Level(bid, sz)], [Level(ask, sz)], ts_ms=ts)


def _snap(coin, okx_bid, okx_ask, hl_bid, hl_ask, ts=1_795_804_726_205, sz=10.0):
    ob = _book(okx_bid, okx_ask, sz, ts)
    hb = _book(hl_bid, hl_ask, sz, ts)
    mid_o = (okx_bid + okx_ask) / 2
    mid_h = (hl_bid + hl_ask) / 2
    return Snapshot(
        coin=coin,
        ts_ms=ts,
        okx_bid=okx_bid,
        okx_ask=okx_ask,
        okx_mid=mid_o,
        okx_index=mid_o,
        okx_mark=mid_o,
        hl_bid=hl_bid,
        hl_ask=hl_ask,
        hl_mid=mid_h,
        hl_oracle=mid_h,
        hl_mark=mid_h,
        okx_book=ob,
        hl_book=hb,
        okx_funding_rate=0.0,
        okx_funding_time_ms=ts + 8 * 3600 * 1000,
        okx_interval_hours=8.0,
        hl_funding_hourly=0.0,
        usdc_usdt_mid=1.0002,
    )


def test_below_32_bps_no_entry():
    cfg = load_config()
    # ~5 bps cheap OKX: not enough
    mid = 60000.0
    s = _snap("BTC", mid - 0.5, mid, mid + 15, mid + 15.5, sz=5.0)
    # exec_losh = (okx_ask - hl_bid)/avg = (60000 - 60015)/60000 * 1e4 ≈ -2.5 bps
    dec = evaluate_entry(s, cfg, now_ms=s.ts_ms)
    assert dec.action == "flat"
    assert "below_threshold" in dec.reason


def test_above_32_bps_enters_losh():
    cfg = load_config()
    mid = 60000.0
    # okx_ask = mid, hl_bid = mid + 50bps
    d = mid * 50 / 10000
    s = _snap("BTC", mid - 1, mid, mid + d, mid + d + 1, sz=20.0)
    edge = -exec_losh_bps(s)
    assert edge >= 32
    dec = evaluate_entry(s, cfg, now_ms=s.ts_ms)
    assert dec.action == "enter_losh", (dec.action, dec.reason, dec.details)


def test_sol_depth_rule_rejects_even_with_large_edge():
    cfg = load_config()
    mid = 100.0
    d = mid * 50 / 10000  # 50 bps
    ntl = planned_notional(cfg)
    # depth within 2 bps: one level at touch, notional = mid * sz
    # want notional << 3 * 10000
    tiny = 500.0 / mid  # $500
    s = _snap("SOL", mid - 0.01, mid, mid + d, mid + d + 0.01, sz=tiny)
    dec = evaluate_entry(s, cfg, now_ms=s.ts_ms)
    assert dec.action == "reject"
    assert "depth" in dec.reason
