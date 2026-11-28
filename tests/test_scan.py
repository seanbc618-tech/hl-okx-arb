"""Analysis-only scanner. No network and no orders."""
from __future__ import annotations

from pathlib import Path

from paper.config import load_config
from paper.venues.scan import COIN_SYMBOLS, RATE_CONVENTION, render_markdown, scan_from_quotes, write_scan_report

NOW = 1_700_000_000_000
HOUR = 3_600_000


def _quote(venue, coin, price, quote, *, kind="mark", fresh=True, error=None):
    return {
        "venue": venue,
        "coin": coin,
        "symbol": f"{coin}-{venue}",
        "price": None if error else price,
        "price_kind": None if error else kind,
        "quote_ccy": quote,
        "exchange_ts_ms": NOW,
        "fetched_at_ms": NOW,
        "fresh": fresh and not error,
        "freshness": "stale_exchange_clock" if not fresh else "exchange_clock",
        "age_ms": 0 if fresh else 60_000,
        "error": error,
    }


def _fund(venue, coin, events, published=8.0, error=None, note=""):
    return {
        "venue": venue,
        "coin": coin,
        "events": events,
        "published_interval_hours": published,
        "note": note,
        "error": error,
    }


def _prints(rate, step_h=8):
    step = step_h * HOUR
    return [(NOW - 3 * step, rate), (NOW - 2 * step, rate), (NOW - step, rate)]


def _one(doc, coin, pair):
    rows = [row for row in doc["rows"] if row["coin"] == coin and row["pair"] == pair]
    assert len(rows) == 1
    return rows[0]


def test_scanner_source_has_no_order_path():
    text = (Path(__file__).resolve().parents[1] / "paper" / "venues" / "scan.py").read_text(encoding="utf-8")
    for banned in ("/api/v5/trade", "l2Book", "place_order", "OK-ACCESS", "apiKey", "api_key", "PaperEngine"):
        assert banned not in text
    assert "orders_submitted" in text


def test_pair_hurdle_is_not_copied_from_hl_okx_and_missing_funding_is_not_zero():
    cfg = load_config()
    quotes = {
        ("okx", "BTC"): _quote("okx", "BTC", 100.0, "USDT"),
        ("bitget", "BTC"): _quote("bitget", "BTC", 100.0, "USDT"),
        ("bybit", "BTC"): _quote("bybit", "BTC", 100.0, "USDT"),
    }
    fundings = {
        ("okx", "BTC"): _fund("okx", "BTC", _prints(0.01)),
        ("bitget", "BTC"): _fund("bitget", "BTC", _prints(0.0)),
        ("bybit", "BTC"): _fund("bybit", "BTC", None, published=None, error="bybit_funding_not_scored", note="not scored"),
    }
    doc = scan_from_quotes(cfg, quotes, fundings, {}, now_ms=NOW, coins=["BTC"], symbols=COIN_SYMBOLS)
    assert doc["orders_submitted"] is False
    assert doc["funding_rate_convention"] == RATE_CONVENTION
    assert doc["default_strategy_unchanged"] == "hl_okx_basis"
    okx_bitget = _one(doc, "BTC", "okx/bitget")
    assert okx_bitget["status"] == "scanned"
    assert okx_bitget["basis_hurdle_bps"] == 28.0
    assert okx_bitget["basis_hurdle_formula"].startswith("2*(5+6)+4*1+2")
    assert okx_bitget["copied_hl_okx_gates"] is False
    assert okx_bitget["basis_clears"] is False
    assert okx_bitget["funding_clears"] is True
    assert okx_bitget["next_known_funding_bps"] == 100.0
    assert okx_bitget["plugin_intents_discarded"] > 0
    assert okx_bitget["executable_book"] is False
    bybit = _one(doc, "BTC", "bybit/okx")
    assert bybit["status"] == "scanned"
    assert bybit["basis_hurdle_bps"] == 27.0
    assert bybit["next_known_funding_bps"] is None
    assert bybit["funding_clears"] is None
    assert bybit["left_funding_rate"] is None
    text = render_markdown(doc)
    assert "unknown" in text
    assert "positive funding rate means longs pay shorts" in text


def test_locked_hl_okx_keeps_32_and_27_and_alt_stays_40():
    cfg = load_config()
    fx = {
        "USDT": {"price": 1.0, "price_kind": "last"},
        "USDC": {"price": 1.0, "price_kind": "last"},
    }
    quotes = {
        ("okx", "SOL"): _quote("okx", "SOL", 100.0, "USDT"),
        ("hl", "SOL"): _quote("hl", "SOL", 100.0, "USDC", kind="mark"),
        ("okx", "XRP"): _quote("okx", "XRP", 100.0, "USDT"),
        ("hl", "XRP"): _quote("hl", "XRP", 100.0, "USDC"),
    }
    doc = scan_from_quotes(
        cfg,
        quotes,
        {},
        fx,
        now_ms=NOW,
        coins=["SOL", "XRP"],
        symbols={
            "SOL": {"okx": "SOL-USDT-SWAP", "hl": "SOL"},
            "XRP": {"okx": "XRP-USDT-SWAP", "hl": "XRP"},
        },
    )
    sol = _one(doc, "SOL", "okx/hl")
    assert sol["locked_hl_okx"] is True
    assert sol["basis_hurdle_bps"] == 32.0
    assert sol["funding_hurdle_bps"] == 27.0
    assert sol["hl_okx_basis_invoked"] is False
    assert sol["next_known_funding_bps"] is None
    assert "2*(4.5+5)" not in sol["basis_hurdle_formula"]
    xrp = _one(doc, "XRP", "okx/hl")
    assert xrp["basis_hurdle_bps"] == 40.0
    assert xrp["funding_hurdle_bps"] == 27.0


def test_stale_or_missing_fx_skips_without_dropping_the_other_bucket():
    cfg = load_config()
    quotes = {
        ("okx", "BTC"): _quote("okx", "BTC", 100.0, "USDT"),
        ("bitget", "BTC"): _quote("bitget", "BTC", 103.0, "USDT", fresh=False),
        ("okx", "ETH"): _quote("okx", "ETH", 100.0, "USDT"),
        ("hl", "ETH"): _quote("hl", "ETH", 100.0, "USDC"),
    }
    doc = scan_from_quotes(
        cfg,
        quotes,
        {},
        {},
        now_ms=NOW,
        coins=["BTC", "ETH"],
        symbols={"BTC": {"okx": "BTC-USDT-SWAP", "bitget": "BTCUSDT"}, "ETH": {"okx": "ETH-USDT-SWAP", "hl": "ETH"}},
    )
    btc = _one(doc, "BTC", "okx/bitget")
    assert btc["status"] == "skipped"
    assert btc["skip_reason"] == "stale_quote"
    assert btc["basis_clears"] is None
    eth = _one(doc, "ETH", "okx/hl")
    assert eth["status"] == "skipped"
    assert eth["skip_reason"] == "missing_usdt_fx" or eth["skip_reason"] == "missing_usdc_fx"
    assert doc["counts"]["scanned"] == 0


def test_same_quote_does_not_need_fx_and_a_wide_spread_clears_its_own_hurdle():
    cfg = load_config()
    quotes = {
        ("okx", "BTC"): _quote("okx", "BTC", 100.0, "USDT"),
        ("bitget", "BTC"): _quote("bitget", "BTC", 110.0, "USDT"),
    }
    doc = scan_from_quotes(
        cfg,
        quotes,
        {},
        {},
        now_ms=NOW,
        coins=["BTC"],
        symbols={"BTC": {"okx": "BTC-USDT-SWAP", "bitget": "BTCUSDT"}},
    )
    row = _one(doc, "BTC", "okx/bitget")
    assert row["status"] == "scanned"
    assert row["fx_applied"] is False
    assert row["basis_clears"] is True
    assert row["distance_to_basis_hurdle_bps"] < 0
    assert row["orders_submitted"] is False
    assert row["next_known_funding_bps"] is None


def test_report_writer_stays_out_of_locked_names(tmp_path):
    cfg = load_config()
    cfg["_repo_root"] = str(tmp_path)
    quotes = {
        ("okx", "BTC"): _quote("okx", "BTC", 100.0, "USDT"),
        ("gate", "BTC"): _quote("gate", "BTC", 100.0, "USDT"),
    }
    doc = scan_from_quotes(
        cfg,
        quotes,
        {},
        {},
        now_ms=NOW,
        coins=["BTC"],
        symbols={"BTC": {"okx": "BTC-USDT-SWAP", "gate": "BTC_USDT"}},
    )
    wrote = write_scan_report(cfg, doc)
    md = Path(wrote["markdown"])
    assert md.parent.name == "scan"
    assert md.name.startswith("scan_")
    assert "MULTI_PAIR" not in md.name
    text = md.read_text(encoding="utf-8")
    assert "No order was submitted" in text
    assert "unknown" in text
