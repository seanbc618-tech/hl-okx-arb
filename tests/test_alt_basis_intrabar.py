"""Public 1m/5m availability around the five alt basis hours. No books."""
from __future__ import annotations

import hashlib
import subprocess

from paper.config import REPO_ROOT, load_config
from paper.strategies.alt_basis_intrabar import (
    DATA_NAME,
    _assert_safe_data_path,
    build_document,
    load_pack,
    measure_paired,
    render_markdown,
)
from paper.strategies.registry import resolve_strategy_name

HOURLY_MD_SHA256 = "1a179b991933709a6c79d1ca268522684aff6ea77c2269fc62b36b42ff3404b3"
BTC_BLOB = "3d5039d2f1756be144566344aa6a266811b3f6fa"


def _sha(path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_paired_spread_stops_when_a_venue_is_missing_and_counts_when_both_exist():
    missing = measure_paired([[1, "0", "0", "0", "100"]], [])
    assert missing["measured"] is False
    assert missing["n_past_40"] is None
    assert missing["longest_run_minutes"] is None
    okx = [
        [0, "100", "100", "100", "100"],
        [60_000, "100", "100", "100", "100"],
        [120_000, "100", "100", "100", "100"],
    ]
    hl = [
        {"t": 0, "c": "100.5"},
        {"t": 60_000, "c": "100.5"},
        {"t": 120_000, "c": "100.0"},
    ]
    got = measure_paired(okx, hl)
    assert got["measured"] is True
    assert got["n_paired"] == 3
    assert got["n_past_40"] == 2
    assert got["longest_run_bars"] == 2
    assert got["longest_run_minutes"] == 2.0


def test_writer_refuses_locked_cache_names():
    root = REPO_ROOT / "backtest" / "data"
    for name in ("btc_30d.json", "btc_30d_refresh.json", "near_90d.json", "near_180d.json", "eth_30d.json"):
        try:
            _assert_safe_data_path(root / name)
            raise AssertionError(name)
        except RuntimeError:
            pass


def test_saved_windows_have_okx_grids_and_no_hl_minutes():
    cfg = load_config()
    assert cfg["strategy"] == "hl_okx_basis"
    assert resolve_strategy_name(cfg) == "hl_okx_basis"
    pack = load_pack()
    expect = {
        "NEAR_20260822": (240, 48, 4),
        "NEAR_20261005": (180, 36, 3),
        "OP_20260923": (180, 36, 3),
        "AAVE_20260822": (240, 48, 4),
        "DOGE_20260822": (180, 36, 3),
    }
    assert [row["id"] for row in pack["windows"]] == list(expect)
    for row in pack["windows"]:
        n1, n5, nh = expect[row["id"]]
        assert row["okx"]["1m"]["n"] == n1
        assert row["okx"]["5m"]["n"] == n5
        assert row["okx"]["1m"]["gaps"] == []
        assert row["okx"]["5m"]["gaps"] == []
        assert row["okx"]["1m"]["unconfirmed"] == 0
        assert row["okx"]["5m"]["unconfirmed"] == 0
        assert row["hl"]["1m"]["n_returned"] == 0
        assert row["hl"]["5m"]["n_returned"] == 0
        assert row["hl"]["1m"]["bars"] == []
        assert row["hl"]["5m"]["bars"] == []
        assert row["hl"]["1h"]["n_open_in_window"] == nh
        assert "book" not in row["okx"]["1m"]
    control = pack["hl_recent_control"]["intervals"]
    assert control["1m"]["n"] > 0
    assert control["5m"]["n"] > 0
    doc = build_document(pack)
    assert doc["spread_measured"] is False
    assert doc["not_a_book"] is True
    assert doc["not_live_trading"] is True
    assert doc["funding_hurdle_unchanged_bps"] == 27
    assert doc["entry_gate_unchanged_bps"] == {"majors": 32, "alts": 40}
    for row in doc["windows"]:
        assert row["spread"]["1m"]["measured"] is False
        assert row["spread"]["5m"]["measured"] is False
        assert row["spread"]["1m"]["n_past_40"] is None
        assert row["spread"]["5m"]["n_past_40"] is None
        assert row["hourly_already_reported"]["entry_close_spread_bps"] <= -40
        assert abs(row["hourly_already_reported"]["entry_open_spread_bps"]) < 40
    text = render_markdown(doc)
    assert "unknown, not zero" in text
    assert "not be books" in text
    assert "27 bps" in text
    on_disk = (REPO_ROOT / "paper" / "reports" / "stress_alt_basis_intrabar.md").read_text(encoding="utf-8")
    assert on_disk == text
    hourly = REPO_ROOT / "paper" / "reports" / "stress_alt_basis_close_fills.md"
    assert _sha(hourly) == HOURLY_MD_SHA256
    blob = subprocess.check_output(
        ["git", "hash-object", "backtest/data/btc_30d.json"],
        cwd=REPO_ROOT,
        text=True,
    ).strip()
    assert blob == BTC_BLOB
    assert (REPO_ROOT / "backtest" / "data" / DATA_NAME).is_file()
