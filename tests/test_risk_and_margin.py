from __future__ import annotations

import json

from paper.config import REPO_ROOT, load_config, planned_notional
from paper.engine.margin import buffer_ok, hl_maintenance, okx_mmr_for_contracts
from paper.engine.portfolio import Portfolio
from paper.engine.risk import RiskState


def test_soft_sticky_hard_no_autoreset():
    cfg = load_config()
    r = RiskState(cfg)
    # Rally first so a 5% peak-to-trough does not also trip the 4% daily-loss hard circuit.
    r.observe_equity(10000)
    ev = r.observe_equity(11000)
    assert ev == []
    ev = r.observe_equity(10560)  # 4% from peak, under 5% soft, still above day start
    assert not r.soft_circuit and not r.hard_circuit
    ev = r.observe_equity(10400)  # 5.45% from 11000 peak; daily still positive vs 10000 start
    assert r.soft_circuit
    assert "soft_circuit" in ev
    ok, why = r.can_open()
    assert not ok and why == "soft_circuit"
    # new day does not clear
    r.roll_day("2099-01-01", 10400)
    assert r.soft_circuit
    ev = r.observe_equity(10000)  # 9.09% from peak 11000
    assert r.hard_circuit
    ok, why = r.can_open()
    assert not ok and why == "hard_circuit"
    assert not hasattr(r, "reset_hard")
    # soft reset refused when hard is on
    try:
        r.reset_soft_after_review(True)
        assert False, "should refuse"
    except RuntimeError:
        pass


def test_okx_mmr_from_public_fixture_not_constant():
    raw = json.loads((REPO_ROOT / "research" / "okx_position_tiers_isolated.json").read_text())
    tiers = raw["payload"]["BTC-USDT"]["data"]
    t1 = okx_mmr_for_contracts(tiers, 1.0)
    assert t1["mmr"] == float(tiers[0]["mmr"])
    # last tier should be different or at least selected by size
    last_contracts = float(tiers[-1]["minSz"]) + 1
    tlast = okx_mmr_for_contracts(tiers, last_contracts)
    assert tlast["tier"] >= t1["tier"]


def test_hl_mmr_formula_from_docs():
    # 40x -> mmr 1/(80)=1.25%
    tiers = [{"lowerBound": "0.0", "maxLeverage": 40}, {"lowerBound": "150000000.0", "maxLeverage": 20}]
    m = hl_maintenance(10000, tiers)
    assert abs(m["mmr"] - 1.0 / 80.0) < 1e-12
    # Additive: required = 1/2 + 3*0.0125 = 0.5375
    ok, actual, req = buffer_ok(5000, 10000, 2.0, m["effective_mmr"], 3.0)
    assert abs(req - 0.5375) < 1e-12
    assert not ok  # 5000/10000 = 0.5 < 0.5375; must shrink notional, not change the formula
    # After shrinking to 5000/0.5375 ≈ 9302.3, buffer passes
    ntl = 5000 / 0.5375
    ok2, act2, req2 = buffer_ok(5000, ntl, 2.0, m["effective_mmr"], 3.0)
    assert ok2 and abs(req2 - 0.5375) < 1e-12 and abs(act2 - 0.5375) < 1e-9


def test_size_for_hedge_shrinks_to_additive_buffer_without_raising_leverage_or_capital():
    cfg = load_config()
    assert float(cfg["capital_usd"]) == 10000
    assert float(cfg["leverage"]) == 2
    assert float(cfg["leverage_cap"]) == 3
    raw = json.loads((REPO_ROOT / "research" / "okx_position_tiers_isolated.json").read_text())
    okx_tiers = raw["payload"]["BTC-USDT"]["data"]
    meta = json.loads((REPO_ROOT / "research" / "hl_metaAndAssetCtxs_raw.json").read_text())["payload"][0]
    hl_tiers = []
    for item in meta.get("marginTables") or []:
        if isinstance(item, list) and item and int(item[0]) == 56:
            hl_tiers = list((item[1] or {}).get("marginTiers") or [])
    assert hl_tiers
    pf = Portfolio(cfg)
    assert pf.okx_usdt == 5000 and pf.hl_usdc == 5000
    planned = planned_notional(cfg)
    assert planned == 10000
    mark = 60000.0
    # Planned notional must fail the additive buffer at this capital/leverage.
    planned_qty = pf.size_from_notional("BTC", mark, planned)
    ok_full, info_full = pf.check_liq_buffer("BTC", planned_qty, mark, mark, okx_tiers, hl_tiers, 1.0)
    assert not ok_full
    qty, info = pf.size_for_hedge("BTC", mark, mark, okx_tiers, hl_tiers, 1.0)
    assert qty > 0
    assert info["okx_ok"] and info["hl_ok"]
    # Formula is additive, using venue MMR (not a constant baked into buffer_ok).
    hl_mmr = info["hl_maint"]["effective_mmr"]
    okx_mmr = info["okx_mmr"]["mmr"]
    assert abs(info["hl_required"] - (0.5 + 3.0 * hl_mmr)) < 1e-12
    assert abs(info["okx_required"] - (0.5 + 3.0 * okx_mmr)) < 1e-12
    assert qty * mark <= pf.hl_usdc / info["hl_required"] + 1e-6
    assert qty < planned_qty
    # Must not have passed by raising leverage or capital.
    assert float(cfg["leverage"]) == 2
    assert float(cfg["capital_usd"]) == 10000
    assert pf.okx_usdt == 5000 and pf.hl_usdc == 5000
