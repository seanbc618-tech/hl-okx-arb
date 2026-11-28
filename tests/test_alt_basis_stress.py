"""Stress checks for the few 90d/180d alt basis closes. No live orders."""
from __future__ import annotations

import json
from pathlib import Path

from paper.config import REPO_ROOT, load_config
from paper.strategies.alt_basis_stress import REPORT_STEM, aligned_bars, overlap_facts, stress_windows
from paper.strategies.alt_basis_stress import _load_pack
from paper.strategies.registry import create_strategy, resolve_strategy_name
from paper.strategies.sim import run_backtest
from paper.strategies.types import BookView, StrategyContext


def _report() -> dict:
    path = REPO_ROOT / "paper" / "reports" / f"{REPORT_STEM}.json"
    return json.loads(path.read_text(encoding="utf-8"))


def _ctx(ts: int, okx: float, hl: float) -> StrategyContext:
    books = [
        BookView("okx", "BTC-USDT-SWAP", "BTC", okx, okx, executable=False),
        BookView("hl", "BTC", "BTC", hl, hl, executable=False),
    ]
    return StrategyContext(now_ms=ts, equity=10000.0, books=books)


def test_confirmed_plugin_needs_two_closes_and_is_not_default():
    cfg = load_config()
    assert cfg["strategy"] == "hl_okx_basis"
    assert resolve_strategy_name(cfg) == "hl_okx_basis"
    now = 1_795_000_000_000
    hl = 60000.0 * (1.0 + 40.0 / 10000.0)
    plugin = create_strategy("confirmed_hl_okx_basis", cfg)
    assert plugin.on_bar(_ctx(now, 60000.0, hl)) == []
    opened = plugin.on_bar(_ctx(now + 3_600_000, 60000.0, hl))
    assert opened and opened[0].reason.startswith("confirmed_hl_okx_basis:")
    # A single quiet bar after a reset does not enter.
    fresh = create_strategy("confirmed_hl_okx_basis", cfg)
    assert fresh.on_bar(_ctx(now, 60000.0, 60010.0)) == []
    assert fresh.on_bar(_ctx(now + 3_600_000, 60000.0, hl)) == []


def test_overlap_bars_are_2160_and_4320():
    cfg = load_config()
    doc = _report()
    for coin in ("NEAR", "OP", "AAVE", "DOGE"):
        for days, expect, span in ((90, 2160, 2159.0), (180, 4320, 4319.0)):
            pack = _load_pack(cfg, coin, days)
            facts = overlap_facts(pack, aligned_bars(pack))
            assert facts["matched_hourly_bars"] == expect
            assert facts["gaps"] == 0
            assert facts["span_hours_last_minus_first"] == span
            assert facts["coverage_overlap_hours_field"] == span
            assert doc["overlap"][coin][str(days)]["matched_hourly_bars"] == expect


def test_recorded_trades_match_published_reports_and_stress_signs():
    cfg = load_config()
    doc = _report()
    fresh, audit = stress_windows(cfg)
    assert len(fresh) == 5
    assert len(doc["trades"]) == 5
    for row, new in zip(doc["trades"], fresh):
        assert row["coin"] == new["coin"]
        assert row["direction"] == "losh"
        assert row["reason"] == "stop_adverse"
        assert row["hold_hours"] in (1.0, 2.0)
        assert row["entry_close_spread_bps"] <= -40
        assert abs(row["entry_open_spread_bps"]) < 40
        assert row["entry_open_past_threshold"] is False
        assert row["signal_open_entry_slip8"]["positive"] is False
        assert abs(row["slip"]["8"]["net"] - new["slip"]["8"]["net"]) < 1e-9
        assert row["published_report_net"] is not None
        assert abs(row["published_report_net"] - row["slip"]["8"]["net"]) < 5e-4
        assert abs(row["published_funding_minus_replay"]) < 1e-6
    # Window membership.
    by = {(t["coin"], t["entry_bjt"]): t for t in doc["trades"]}
    assert by[("AAVE", "2026-08-22 04:00")]["in_90d"] is False
    assert by[("DOGE", "2026-08-22 05:00")]["in_90d"] is False
    assert by[("OP", "2026-09-23 22:00")]["in_90d"] is True
    assert by[("NEAR", "2026-10-05 11:00")]["in_90d"] is True
    assert by[("NEAR", "2026-08-22 05:00")]["in_90d"] is False
    # Wider slip and next-open signs the report states.
    assert by[("NEAR", "2026-08-22 05:00")]["slip"]["16"]["positive"] is False
    assert by[("AAVE", "2026-08-22 04:00")]["slip"]["16"]["positive"] is False
    assert by[("OP", "2026-09-23 22:00")]["next_open_entry_exit_stop_close"]["8"]["positive"] is False
    assert by[("NEAR", "2026-10-05 11:00")]["slip"]["32"]["positive"] is False
    assert by[("DOGE", "2026-08-22 05:00")]["slip"]["32"]["positive"] is False
    assert audit["AAVE"]["report_90_trades"] == 0
    assert audit["DOGE"]["report_90_trades"] == 0
    assert audit["NEAR"]["replay_180"] == 2
    assert audit["OP"]["replay_90"] == 1
    assert doc["data_gap"]["bid_ask_or_l2_present"] is False
    assert "bid" not in doc["data_gap"]["hl_fields"]
    assert "ask" not in doc["data_gap"]["okx_fields_in_order"]


def test_confirmation_backtest_is_one_aave_trade_and_not_a_basis_edge():
    cfg = load_config()
    doc = _report()
    opened = [row for row in doc["confirmation"] if row["trades"]]
    assert opened == [row for row in opened if row["coin"] == "AAVE" and row["days"] == 180]
    assert len(opened) == 1
    trade = opened[0]["signed_trades"][0]
    assert trade["pnl"] > 0
    assert trade["price_clears_fee"] is False
    assert trade["net_if_slip_16"] < 0
    assert opened[0]["max_drawdown_pct"] < 1
    assert opened[0]["soft_circuit"] is False
    assert opened[0]["hard_circuit"] is False
    zeros = [row for row in doc["confirmation"] if row["trades"] == 0]
    assert zeros
    assert all(row["pnl"] == 0 and row["max_drawdown_pct"] == 0 for row in zeros)
    live = run_backtest(cfg, "confirmed_hl_okx_basis", days=180, refresh=False, write=False, coin="AAVE")
    assert live["performance"]["trades"] == 1
    assert abs(live["performance"]["pnl"] - opened[0]["pnl"]) < 5e-4
    assert live["costs"]["entry_hurdle_bps"] == 27
    near = run_backtest(cfg, "confirmed_hl_okx_basis", days=180, refresh=False, write=False, coin="NEAR")
    op = run_backtest(cfg, "confirmed_hl_okx_basis", days=180, refresh=False, write=False, coin="OP")
    doge = run_backtest(cfg, "confirmed_hl_okx_basis", days=90, refresh=False, write=False, coin="DOGE")
    assert near["performance"]["trades"] == 0
    assert op["performance"]["trades"] == 0
    assert doge["performance"]["trades"] == 0


def test_stress_writer_does_not_target_locked_caches():
    from paper.strategies.alt_basis_stress import write_reports

    root = REPO_ROOT / "backtest" / "data"
    before = {path.name: path.stat().st_mtime_ns for path in root.glob("*.json")}
    blob = (root / "btc_30d.json").read_bytes()
    # Regenerating the report is the writer's only output. Caches stay byte-identical.
    md_path, json_path = write_reports()
    assert md_path.name == f"{REPORT_STEM}.md"
    assert json_path.parent.name == "reports"
    after = {path.name: path.stat().st_mtime_ns for path in root.glob("*.json")}
    assert after == before
    assert (root / "btc_30d.json").read_bytes() == blob
    text = md_path.read_text(encoding="utf-8")
    assert "2160" in text and "4320" in text
    assert "bid" in text.lower()
