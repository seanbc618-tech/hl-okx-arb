"""Plugin registry, one-click switch, settlement funding, and shared risk caps."""
from __future__ import annotations

import json
from copy import deepcopy
from pathlib import Path

from paper.config import entry_threshold_bps, load_config
from paper.engine.books import Book, Level
from paper.engine.clock import Clock
from paper.engine.runner import PaperEngine
from paper.engine.signals import Snapshot, evaluate_entry
from paper.strategies.funding_math import infer_okx_interval_hours, known_edge_bps, snap_okx_interval_hours
from paper.strategies.registry import create_strategy, list_strategies, resolve_strategy_name
from paper.strategies.risk_limits import assert_shared_caps, hold_cap_ms, intent_is_banned, round_trip_hurdle_bps
from paper.strategies.sim import BacktestHost, run_backtest
from paper.strategies.types import BookView, FundingView, Intent, PositionView, StrategyContext
from paper.cli import main


def _cfg():
    return load_config()


def _ctx(now, *, okx_rate=0.0, hl_rate=0.0, interval=8.0, held=None, okx_px=60000.0, hl_px=60000.0, next_in_ms=3_600_000):
    books = [
        BookView("okx", "BTC-USDT-SWAP", "BTC", okx_px, okx_px, executable=False),
        BookView("hl", "BTC", "BTC", hl_px, hl_px, executable=False),
    ]
    funding = [
        FundingView(
            coin="BTC",
            okx_rate=okx_rate,
            okx_interval_hours=interval,
            okx_funding_time_ms=now + next_in_ms,
            okx_interval_source="test",
            hl_hourly=hl_rate,
            hl_funding_time_ms=now + next_in_ms,
        )
    ]
    positions = []
    if held:
        direction, opened = held
        if direction == "losh":
            positions = [
                PositionView("okx", "BTC-USDT-SWAP", "BTC", "long", 0.1, okx_px, opened, "hedge"),
                PositionView("hl", "BTC", "BTC", "short", 0.1, hl_px, opened, "hedge"),
            ]
        else:
            positions = [
                PositionView("okx", "BTC-USDT-SWAP", "BTC", "short", 0.1, okx_px, opened, "hedge"),
                PositionView("hl", "BTC", "BTC", "long", 0.1, hl_px, opened, "hedge"),
            ]
    return StrategyContext(now_ms=now, equity=10000.0, positions=positions, books=books, funding=funding, fx=1.0)


def test_registry_names_and_default_switch():
    cfg = _cfg()
    assert cfg["strategy"] == "hl_okx_basis"
    names = [row["name"] for row in list_strategies()]
    assert names == [
        "confirmed_hl_okx_basis",
        "cross_venue_basis",
        "cross_venue_funding",
        "funding_carry",
        "grid",
        "hl_okx_basis",
        "ma_trend",
        "okx_perp_vs_expiry",
        "overlap_carry_screen",
        "patient_funding_carry",
    ]
    assert resolve_strategy_name(cfg) == "hl_okx_basis"
    assert resolve_strategy_name(cfg, "funding_carry") == "funding_carry"
    assert resolve_strategy_name(cfg, "patient_funding_carry") == "patient_funding_carry"
    try:
        resolve_strategy_name(cfg, "cross_exchange_basis")
        assert False, "renamed alias must not be required"
    except KeyError:
        pass
    assert main(["list-strategies"]) == 0


def test_shared_caps_reject_looser_values_and_keep_yaml_defaults():
    cfg = _cfg()
    assert float(cfg["capital_usd"]) == 10000
    assert float(cfg["leverage"]) == 2
    assert float(cfg["leverage_cap"]) == 3
    assert float(cfg["risk"]["soft_drawdown_pct"]) == 5
    assert float(cfg["risk"]["hard_drawdown_pct"]) == 8
    assert float(cfg["risk"]["daily_loss_pct"]) == 4
    assert float(cfg["risk"]["single_trade_loss_pct_of_capital"]) == 0.8
    assert float(cfg["fees"]["major_entry_threshold_bps"]) == 32
    assert float(cfg["fees"]["alt_entry_threshold_bps"]) == 40
    assert float(cfg["risk"]["max_hold_hours"]) == 24
    assert float(cfg["risk"]["hard_hold_hours"]) == 48
    assert_shared_caps(cfg)
    for key, value in (
        ("leverage_cap", 4),
        ("leverage", 3.5),
    ):
        bad = deepcopy(cfg)
        bad[key] = value
        try:
            assert_shared_caps(bad)
            assert False, key
        except ValueError:
            pass
    for key, value in (
        ("soft_drawdown_pct", 6),
        ("hard_drawdown_pct", 9),
        ("daily_loss_pct", 5),
        ("single_trade_loss_pct_of_capital", 1),
        ("max_hold_hours", 100),
        ("hard_hold_hours", 72),
    ):
        bad = deepcopy(cfg)
        bad["risk"][key] = value
        try:
            assert_shared_caps(bad)
            assert False, key
        except ValueError:
            pass
    bad = deepcopy(cfg)
    bad["strategy_params"]["funding_carry"]["use_maker"] = True
    try:
        assert_shared_caps(bad)
        assert False, "maker"
    except ValueError:
        pass
    bad = deepcopy(cfg)
    bad["strategy_params"]["patient_funding_carry"]["review_days"] = 90
    try:
        assert_shared_caps(bad)
        assert False, "review"
    except ValueError:
        pass
    bad = deepcopy(cfg)
    bad["strategy_params"]["funding_carry"]["min_cover_bps"] = 1
    try:
        round_trip_hurdle_bps(bad, bad["strategy_params"]["funding_carry"])
        assert False, "hurdle"
    except ValueError:
        pass
    assert round_trip_hurdle_bps(cfg, {}) == 27.0
    tighter = deepcopy(cfg)
    tighter["risk"]["soft_drawdown_pct"] = 3
    tighter["leverage"] = 1
    assert_shared_caps(tighter)
    assert hold_cap_ms("hl_okx_basis", cfg) == 48 * 3_600_000
    assert hold_cap_ms("funding_carry", cfg) == 48 * 3_600_000
    assert hold_cap_ms("patient_funding_carry", cfg) is None


def test_okx_interval_and_one_settlement_scoring():
    assert snap_okx_interval_hours(1) == 1
    assert snap_okx_interval_hours(2) == 2
    assert snap_okx_interval_hours(4) == 4
    assert snap_okx_interval_hours(8) == 8
    assert snap_okx_interval_hours(3) is None
    start = 1_700_000_000_000
    times = [start + i * 4 * 3_600_000 for i in range(6)]
    hours, source = infer_okx_interval_hours(times)
    assert hours == 4 and source == "history_gap"
    edge = known_edge_bps(
        now_ms=0,
        hold_ms=24 * 3_600_000,
        okx_rate=0.0001,
        okx_next_ms=3_600_000,
        okx_interval_hours=4,
        hl_hourly=0.0000125,
        hl_next_ms=3_600_000,
    )
    assert edge["scored_okx_payments"] == 1
    assert edge["scored_hl_hours"] == 1
    assert edge["okx_slots_in_hold"] == 6
    assert edge["okx_unscored_slots"] == 5
    assert edge["hl_slots_in_hold"] == 24
    assert edge["hl_unscored_hours"] == 23
    assert edge["hl_hourly_times_8_used"] is False
    assert edge["best_bps"] < 2.0
    # Outside the hold: not scored, and not multiplied into the edge.
    outside = known_edge_bps(
        now_ms=0,
        hold_ms=30 * 60 * 1000,
        okx_rate=0.01,
        okx_next_ms=3_600_000,
        okx_interval_hours=8,
        hl_hourly=0.01,
        hl_next_ms=3_600_000,
    )
    assert outside["scored_okx_payments"] == 0
    assert outside["scored_hl_hours"] == 0
    assert outside["best_bps"] == 0


def test_basis_threshold_unchanged_and_hold_caps():
    cfg = _cfg()
    strat = create_strategy("hl_okx_basis", cfg)
    now = 1_795_000_000_000
    flat = _ctx(now, okx_px=60000, hl_px=60010)
    assert strat.on_bar(flat) == []
    rich = _ctx(now, okx_px=60000, hl_px=60000 * (1 + 40 / 10000))
    intents = strat.on_bar(rich)
    assert [i.side for i in intents] == ["buy", "sell"]
    assert all(i.type == "market" for i in intents)
    assert "losh" in intents[0].reason
    # 40 bps the other way is still the locked gate, not a new number.
    assert entry_threshold_bps(cfg, "BTC") == 32
    held = _ctx(now, okx_px=60000, hl_px=60000 * (1 + 40 / 10000), held=("losh", now - 25 * 3_600_000))
    strat2 = create_strategy("hl_okx_basis", cfg)
    closed = strat2.on_bar(held)
    assert closed and "max_hold" in closed[0].reason
    # 30-day age is not a special clock for this plugin; 24h already exits.
    assert "review" not in closed[0].reason


def test_executable_basis_matches_evaluate_entry():
    cfg = _cfg()
    ts = 1_795_804_726_205
    mid = 60000.0
    d = mid * 50 / 10000
    ob = Book([Level(mid - 1, 20.0)], [Level(mid, 20.0)], ts_ms=ts, request_sent_ms=ts)
    hb = Book([Level(mid + d, 20.0)], [Level(mid + d + 1, 20.0)], ts_ms=ts, request_sent_ms=ts)
    snap = Snapshot(
        "BTC", ts, ob.bid, ob.ask, ob.mid, ob.mid, ob.mid, hb.bid, hb.ask, hb.mid, hb.mid, hb.mid,
        ob, hb, 0.0, ts + 8 * 3_600_000, 8.0, 0.0, 1.0,
    )
    direct = evaluate_entry(snap, cfg, now_ms=ts)
    assert direct.action == "enter_losh"
    from paper.strategies.context import context_from_snapshots

    ctx = context_from_snapshots(cfg, {"BTC": snap}, {}, 10000.0, 1.0, ts)
    intents = create_strategy("hl_okx_basis", cfg).on_bar(ctx)
    assert len(intents) == 2
    assert intents[0].venue == "okx" and intents[0].side == "buy"
    assert intents[1].venue == "hl" and intents[1].side == "sell"


def test_funding_carry_hold_and_patient_review_clock():
    cfg = _cfg()
    now = 1_800_000_000_000
    carry = create_strategy("funding_carry", cfg)
    # 500 bps on the next OKX settlement clears 27. HL hourly is not scaled.
    opened = carry.on_bar(_ctx(now, okx_rate=0.05, hl_rate=0.0))
    assert opened and "lhso" in opened[0].reason
    assert carry.hurdle_bps == 27
    quiet = create_strategy("funding_carry", cfg)
    assert quiet.on_bar(_ctx(now, okx_rate=0.0001, hl_rate=0.0000125)) == []
    held_carry = create_strategy("funding_carry", cfg)
    assert held_carry.on_bar(_ctx(now, held=("lhso", now - 23 * 3_600_000))) == []
    exited = held_carry.on_bar(_ctx(now + 3_600_000, held=("lhso", now - 23 * 3_600_000)))
    # opened anchor was set on the previous call to now-23h; one more hour crosses 24h.
    assert exited and "max_hold" in exited[0].reason

    patient = create_strategy("patient_funding_carry", cfg)
    assert patient.review_days == 30
    assert patient.on_bar(_ctx(now, held=("lhso", now - 25 * 3_600_000), okx_rate=0.0)) == []
    reviewed = create_strategy("patient_funding_carry", cfg)
    flat = reviewed.on_bar(_ctx(now, held=("lhso", now - 30 * 86_400_000), okx_rate=0.0, hl_rate=0.0))
    assert flat and "review_flat" in flat[0].reason

    stay = create_strategy("patient_funding_carry", cfg)
    stay._opened["BTC"] = now - 30 * 86_400_000
    stay._dir["BTC"] = "lhso"
    stayed = stay.on_bar(_ctx(now, held=("lhso", now - 30 * 86_400_000), okx_rate=0.05, hl_rate=0.0))
    assert stayed == []
    assert stay._opened["BTC"] == now

    flip = create_strategy("patient_funding_carry", cfg)
    flip._opened["BTC"] = now - 30 * 86_400_000
    flipped = flip.on_bar(_ctx(now, held=("losh", now - 30 * 86_400_000), okx_rate=0.05, hl_rate=0.0))
    reasons = [i.reason for i in flipped]
    assert any("flip_close" in r for r in reasons)
    assert any("flip_open" in r for r in reasons)


def test_patient_mtm_stop_flattens_without_waiting_30d():
    cfg = _cfg()
    host = BacktestHost(cfg, "patient_funding_carry")
    t0 = 1_700_000_000_000
    bars = [
        {"ts": t0, "okx": 60000.0, "hl": 60000.0, "mid": 60000.0, "spread_bps": 0.0},
        {"ts": t0 + 3_600_000, "okx": 60000.0, "hl": 50000.0, "mid": 55000.0, "spread_bps": 0.0},
    ]
    host.run(bars, [(t0 - 8 * 3_600_000, 0.05)], [(t0 - 3_600_000, 0.0)], 8.0, "test")
    assert host.book.positions == []
    kinds = [ev.get("type") for ev in host.book.events]
    assert "single_trade_stop" in kinds or any(str(k).startswith("hard_circuit") for k in kinds)


def test_blacklist_and_paper_circuit_blocks_plugin(tmp_path: Path):
    cfg = _cfg()
    banned = Intent("okx", "SKHYNIX-USDT-SWAP", "buy", 1.0, "market", "nope")
    assert intent_is_banned(cfg, banned)
    assert not intent_is_banned(cfg, Intent("okx", "BTC-USDT-SWAP", "buy", 0.01, "market", "ok"))
    cfg["strategy"] = "funding_carry"
    ts = 1_795_804_726_205
    mid = 60000.0
    ob = Book([Level(mid - 1, 20)], [Level(mid, 20)], ts_ms=ts, request_sent_ms=ts)
    hb = Book([Level(mid, 20)], [Level(mid + 1, 20)], ts_ms=ts, request_sent_ms=ts)
    snap = Snapshot(
        "BTC", ts, ob.bid, ob.ask, ob.mid, ob.mid, ob.mid, hb.bid, hb.ask, hb.mid, hb.mid, hb.mid,
        ob, hb, 0.05, ts + 3_600_000, 8.0, 0.0, 1.0,
    )
    clock = Clock(ts)
    eng = PaperEngine(cfg, clock=clock, log_dir=tmp_path)
    eng.risk.hard_circuit = True
    for step in (0, 4000):
        clock.set(ts + step)
        snap.ts_ms = clock.now_ms()
        eng.step_snapshots({"BTC": snap})
    assert "BTC" not in eng.portfolio.positions
    assert eng.strategy_name == "funding_carry"


def test_download_pair_refuses_locked_btc_cache_and_screen_sends_no_orders():
    import pytest
    from backtest.download import download_pair
    from paper.strategies.overlap_screen import OverlapCarryScreen

    with pytest.raises(RuntimeError):
        download_pair("BTC")
    screen = OverlapCarryScreen(_cfg())
    ctx = _ctx(1_700_000_000_000, okx_px=100.0, hl_px=101.0)
    assert screen.on_bar(ctx) == []
    assert screen.on_stop(ctx) == []
    assert screen.last_diagnostics["orders"] is False


def test_cached_btc_backtests_are_honest():
    cfg = _cfg()
    basis = run_backtest(cfg, "hl_okx_basis", write=False)
    stats = basis["spread_stats_bps"]
    assert basis["performance"]["trades"] == 0
    assert basis["performance"]["entered"] is False
    assert stats["min"] < -7.9
    assert stats["max"] < 5.0
    assert stats["max"] > 4.9
    assert stats["mean"] < -1.0
    assert abs(stats["min"]) > stats["max"]
    assert stats["frac_abs_ge_32"] == 0
    assert "negative" in basis["conclusion"] or "min" in basis["conclusion"]
    assert basis["supports_30pct_annualized"] is False

    carry = run_backtest(cfg, "funding_carry", write=False)
    assert carry["performance"]["trades"] == 0
    assert carry["known_next_settlement"]["max_best_edge_bps"] < 27
    assert carry["costs"]["entry_hurdle_bps"] == 27
    assert carry["sample"]["okx_interval_hours"] == 8
    assert carry["known_next_settlement"]["hl_hourly_times_8_used"] is False
    assert carry["ex_post_funding"]["max_rolling_24h_best_static_bps"] < 19
    assert carry["ex_post_funding"]["last_7d"]["best_static_bps_per_day"] < 1

    patient = run_backtest(cfg, "patient_funding_carry", write=False)
    assert patient["performance"]["trades"] == 0
    assert patient["shared_risk"]["patient_exempt_from_24h_48h"] is True
    assert patient["shared_risk"]["leverage"] == 2
    assert patient["shared_risk"]["soft_drawdown_pct"] == 5
    pace = patient["ex_post_funding"]["last_7d"]["best_static_bps_per_day"]
    assert pace * 30 < 19
    assert patient["ex_post_funding"]["full_sample"]["hl_hourly_times_8_used"] is False

    for name in ("grid", "ma_trend"):
        report = run_backtest(cfg, name, write=False)
        assert report["directional"] is True
        assert "trades" in report["performance"]
        assert "max_drawdown_pct" in report["performance"]
        assert report["supports_30pct_annualized"] is False


def test_later_public_pull_does_not_replace_locked_spread():
    from paper.config import REPO_ROOT
    from paper.strategies.sim import build_bars, spread_stats

    locked = json.loads((REPO_ROOT / "backtest" / "data" / "btc_30d.json").read_text(encoding="utf-8"))
    other = json.loads((REPO_ROOT / "backtest" / "data" / "btc_30d_refresh.json").read_text(encoding="utf-8"))
    a = spread_stats(build_bars(locked))
    b = spread_stats(build_bars(other))
    assert f"{a['mean']:.5f}" == "-1.13767"
    assert f"{a['median']:.5f}" == "-1.07024"
    assert f"{a['min']:.5f}" == "-7.94392"
    assert f"{a['max']:.5f}" == "4.94665"
    assert f"{b['mean']:.5f}" != "-1.13767"
    assert f"{b['median']:.5f}" != "-1.07024"
    assert f"{b['min']:.5f}" == "-7.94392"
    assert f"{b['max']:.5f}" == "4.94665"
    basis = run_backtest(_cfg(), "hl_okx_basis", write=False)
    comp = basis["comparison"]["spread_stats_bps"]
    assert basis["performance"]["trades"] == 0
    assert basis["comparison"]["trades"] == 0
    assert f"{comp['mean']:.5f}" == f"{b['mean']:.5f}"
    assert "not the locked cache" in basis["comparison"]["note"]
    assert "Do not rewrite" in basis["comparison"]["note"]
