from __future__ import annotations

import json

from paper.config import REPO_ROOT, load_config, symbol_spec
from paper.engine.funding import hl_payment_usdc, okx_payment_usdt
from paper.engine.snapshots import interval_hours_from_okx
from paper.engine.universe import same_underlying_ok


def test_snapshot_funding_units_and_specs():
    cfg = load_config()
    live = json.loads((REPO_ROOT / "research" / "per_coin_live.json").read_text())
    by = {c["coin"]: c for c in live["coins"]}
    hist = json.loads((REPO_ROOT / "research" / "hl_funding_unit_check.json").read_text())
    for coin in ("BTC", "ETH", "SOL"):
        assert same_underlying_ok(f"{coin}-USDT-SWAP", coin, coin, cfg)
        spec = symbol_spec(cfg, coin)
        row = by[coin]
        assert spec["okx_inst_id"] == row["okx_instId"]
        assert abs(float(spec["min_base"]) - float(row["okx_instrument"]["minSz"]) * float(row["okx_instrument"]["ctVal"])) < 1e-12
        # HL hourly: 168 points / 60 min in 7d
        uc = hist["per_coin"][coin]
        assert uc["n"] == 168
        assert abs(uc["median_interval_min"] - 60.0) < 1e-6
        hl = float(row["hl_ctx"]["funding"])
        # ETH often 0.0000125 hourly interest
        assert abs(hl) < 0.01  # not an 8h-sized 75 bps typo
        # OKX rate is a period rate ~ few bps
        okx = float(row["okx_funding"]["fundingRate"])
        assert abs(okx) < 0.01


def test_funding_formulas():
    assert okx_payment_usdt(1.0, 10000.0, 0.0001, "long") == -1.0
    assert okx_payment_usdt(1.0, 10000.0, 0.0001, "short") == 1.0
    assert hl_payment_usdc(2.0, 1000.0, 0.0000125, "long") == -2.0 * 1000.0 * 0.0000125
