"""Cross-venue hurdles, one-settlement funding, and candle fills."""
from __future__ import annotations

from pathlib import Path

import pytest

from paper.config import load_config
from paper.strategies.registry import create_strategy, resolve_strategy_name
from paper.strategies.risk_limits import round_trip_hurdle_bps
from paper.strategies.types import BookView, FundingView, StrategyContext, VenueSettlement
from paper.venues.clock import edge_from_projected, project_settlement
from paper.venues.costs import pair_cost
from paper.venues.cross_sim import _cfg_for, build_pack, simulate
from paper.venues.paths import assert_safe_cache_path, assert_safe_report_path
from paper.venues.registry import get_venue, is_locked_hl_okx

_HOUR = 3_600_000


def _pack(bars, funding=None, intervals=None):
    return {
        "coin": "BTC",
        "left": "okx",
        "right": "bitget",
        "left_symbol": "BTC-USDT-SWAP",
        "right_symbol": "BTCUSDT",
        "bars": bars,
        "funding": funding or {"okx": [], "bitget": []},
        "intervals": intervals or {"okx": 8.0, "bitget": 8.0},
        "interval_sources": {"okx": "test", "bitget": "test"},
        "funding_notes": [],
        "coverage": {
            "matched_bars": len(bars),
            "dropped_missing_fx": 0,
            "start_ms": bars[0]["ts"] if bars else None,
            "end_ms": bars[-1]["ts"] if bars else None,
            "start_bjt": "test",
            "end_bjt": "test",
            "left_candles": len(bars),
            "right_candles": len(bars),
            "left_funding_events": len((funding or {}).get("okx") or []),
            "right_funding_events": len((funding or {}).get("bitget") or []),
        },
    }


def _bar(ts, left, right, vol=1_000_000.0):
    return {
        "ts": ts,
        "left": left,
        "right": right,
        "left_volume_usd": vol,
        "right_volume_usd": vol,
    }


def test_pair_hurdle_is_not_the_locked_hl_okx_gate():
    cfg = load_config()
    assert round_trip_hurdle_bps(cfg, {}) == 27.0
    assert float(cfg["fees"]["major_entry_threshold_bps"]) == 32.0
    assert float(cfg["fees"]["alt_entry_threshold_bps"]) == 40.0
    okx_bitget = pair_cost(get_venue("okx"), get_venue("bitget"))
    assert okx_bitget["entry_hurdle_bps"] == 2 * (5.0 + 6.0) + 4.0 + 2.0
    assert okx_bitget["all_in_cost_bps"] == 26.0
    assert okx_bitget["maker_not_used"] is True
    assert okx_bitget["copied_hl_okx_gates"] is False
    # A pair can land on 32 by arithmetic. The components are not 19+8+5.
    bybit_gate = pair_cost(get_venue("bybit"), get_venue("gate"))
    assert bybit_gate["entry_hurdle_bps"] == 32.0
    assert bybit_gate["formula"].startswith("2*(5.5+7.5)")
    assert bybit_gate["taker_round_trip_bps"] == 26.0
    cfg["fees"]["major_entry_threshold_bps"] = 1
    cfg["fees"]["okx_taker_bps"] = 0.1
    assert pair_cost(get_venue("okx"), get_venue("bitget"))["entry_hurdle_bps"] == 28.0
    with pytest.raises(ValueError):
        pair_cost(get_venue("okx"), get_venue("bitget"), slip_bps_per_leg=0.1)
    assert is_locked_hl_okx("hl", "okx")
    assert resolve_strategy_name(load_config()) == "hl_okx_basis"


def test_one_settlement_is_not_a_24h_sum():
    edge = edge_from_projected(
        now_ms=0,
        hold_ms=24 * _HOUR,
        left_rate=0.001,
        left_next_ms=_HOUR,
        left_interval_h=8,
        right_rate=0.0,
        right_next_ms=_HOUR,
        right_interval_h=8,
    )
    assert edge["best_bps"] == pytest.approx(10.0)
    assert edge["scored_left_payments"] == 1
    assert edge["left_slots_in_hold"] == 3
    assert edge["left_unscored_slots"] == 2
    assert edge["summed_future_settlements"] is False
    outside = edge_from_projected(
        now_ms=0,
        hold_ms=30 * 60 * 1000,
        left_rate=0.05,
        left_next_ms=_HOUR,
        left_interval_h=8,
        right_rate=0.0,
        right_next_ms=_HOUR,
        right_interval_h=8,
    )
    assert outside["best_bps"] == 0
    assert outside["scored_left"] is False


def test_future_print_is_not_the_entry_rate():
    now = 1_700_000_000_000
    events = [(now - _HOUR, 0.0001), (now + 7 * _HOUR, 0.05)]
    rate, nxt = project_settlement(events, now, 8)
    assert rate == pytest.approx(0.0001)
    assert nxt == now + 7 * _HOUR


def test_locked_hl_okx_pair_is_refused():
    cfg = _cfg_for(load_config(), "cross_venue_basis", "BTC", "hl", "okx")
    strat = create_strategy("cross_venue_basis", cfg)
    ctx = StrategyContext(
        now_ms=0,
        equity=10000,
        books=[
            BookView("hl", "BTC", "BTC", 100, 100, executable=False),
            BookView("okx", "BTC-USDT-SWAP", "BTC", 110, 110, executable=False),
        ],
    )
    assert strat.on_bar(ctx) == []
    assert strat.last_diagnostics["reason"] == "locked_hl_okx_pair"
    with pytest.raises(RuntimeError):
        build_pack(load_config(), "BTC", "okx", "hl")


def test_basis_fill_uses_the_next_close_and_can_miss_the_spike():
    cfg = _cfg_for(load_config(), "cross_venue_basis", "BTC", "okx", "bitget")
    t0 = 1_700_000_000_000
    # Spike on one hour, gone on the next. The fill is the next close, so the trade loses the fee.
    bars = [
        _bar(t0, 100, 100),
        _bar(t0 + _HOUR, 102, 100),
        _bar(t0 + 2 * _HOUR, 100, 100),
        _bar(t0 + 3 * _HOUR, 100, 100),
    ]
    report = simulate(cfg, "cross_venue_basis", _pack(bars))
    assert report["performance"]["trades"] == 1
    assert report["performance"]["fills_clearing_all_in_cost"] == 0
    assert report["performance"]["pnl"] < 0

    # The dislocation is still there on the fill hour, then converges.
    stay = [
        _bar(t0, 100, 100),
        _bar(t0 + _HOUR, 102, 100),
        _bar(t0 + 2 * _HOUR, 102, 100),
        _bar(t0 + 3 * _HOUR, 100, 100),
        _bar(t0 + 4 * _HOUR, 100, 100),
    ]
    held = simulate(cfg, "cross_venue_basis", _pack(stay))
    assert held["performance"]["trades"] == 1
    assert held["performance"]["fills_clearing_all_in_cost"] == 1
    assert held["trades"][0]["pnl"] > 0


def test_thin_hour_is_not_a_fill():
    cfg = _cfg_for(load_config(), "cross_venue_basis", "BTC", "okx", "bitget")
    t0 = 1_700_000_000_000
    bars = [
        _bar(t0, 100, 100, vol=1_000_000),
        _bar(t0 + _HOUR, 102, 100, vol=1_000_000),
        _bar(t0 + 2 * _HOUR, 102, 100, vol=50),
    ]
    report = simulate(cfg, "cross_venue_basis", _pack(bars))
    assert report["performance"]["trades"] == 0
    assert any(row["reason"] == "hour_volume_below_notional" for row in report["performance"]["skipped"])


def test_funding_entry_uses_one_known_settlement():
    cfg = _cfg_for(load_config(), "cross_venue_funding", "BTC", "okx", "bitget")
    t0 = 1_700_000_000_000
    bars = [_bar(t0 + i * _HOUR, 100, 100) for i in range(12)]
    funding = {
        "okx": [(t0 - _HOUR, 0.01), (t0 + 7 * _HOUR, 0.01)],
        "bitget": [(t0 - _HOUR, 0.0), (t0 + 7 * _HOUR, 0.0)],
    }
    report = simulate(cfg, "cross_venue_funding", _pack(bars, funding))
    funded = [t for t in report["trades"] if t["funding"] > 50]
    assert len(funded) == 1
    assert funded[0]["clears_all_in_cost"] is True
    # One print is about 100 USD on a 10,000 notional. Three slots would be about 300.
    assert funded[0]["funding"] < 150
    assert report["funding"]["max_known_edge_bps"] == pytest.approx(100.0)

    quiet = {
        "okx": [(t0 - _HOUR, 0.0001), (t0 + 7 * _HOUR, 0.05)],
        "bitget": [(t0 - _HOUR, 0.0), (t0 + 7 * _HOUR, 0.0)],
    }
    early = simulate(cfg, "cross_venue_funding", _pack(bars, quiet))
    opened = [t["opened_ms"] for t in early["trades"]]
    assert all(ts >= t0 + 7 * _HOUR for ts in opened)


def test_unknown_funding_is_not_treated_as_zero():
    cfg = _cfg_for(load_config(), "cross_venue_funding", "BTC", "bybit", "okx")
    # Rebuild a bybit/okx pack by hand. Missing bybit funding must not become a zero rate.
    now = 1_700_000_000_000
    strat = create_strategy("cross_venue_funding", cfg)
    ctx = StrategyContext(
        now_ms=now,
        equity=10000,
        books=[
            BookView("bybit", "BTCUSDT", "BTC", 100, 100, executable=False),
            BookView("okx", "BTC-USDT-SWAP", "BTC", 100, 100, executable=False),
        ],
        funding=[
            FundingView(
                coin="BTC",
                settlements=(
                    VenueSettlement("bybit", None, None, None, "missing"),
                    VenueSettlement("okx", 0.01, now + _HOUR, 8.0, "test"),
                ),
            )
        ],
    )
    assert strat.on_bar(ctx) == []
    assert strat.last_diagnostics["funding_known"] is False


def test_cache_and_report_paths_refuse_locked_names():
    assert_safe_cache_path(Path("backtest/data/xvenue/btc_okx.json"))
    for bad in (
        Path("backtest/data/btc_30d.json"),
        Path("backtest/data/xvenue/btc_30d.json"),
        Path("backtest/data/eth_90d.json"),
        Path("backtest/data/btc_180d.json"),
        Path("backtest/data/btc_30d_refresh.json"),
    ):
        with pytest.raises(RuntimeError):
            assert_safe_cache_path(bad)
    with pytest.raises(RuntimeError):
        assert_safe_report_path(Path("paper/reports/MULTI_PAIR.md"))
    with pytest.raises(RuntimeError):
        assert_safe_report_path(Path("paper/reports/BTC_BACKTEST_30D.md"))
    assert_safe_report_path(Path("paper/reports/CROSS_VENUE_PAIRS.md"))
