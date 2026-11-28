from __future__ import annotations

from paper.config import load_config
from paper.engine.books import Book, Level
from paper.engine.execution import ExecutionSim
from paper.engine.signals import Snapshot


def _snap():
    mid = 60000.0
    sz = 10.0
    ob = Book([Level(mid - 0.5, sz)], [Level(mid, sz)], ts_ms=1)
    # make HL rich so losh is natural
    hb = Book([Level(mid + 200, sz)], [Level(mid + 201, sz)], ts_ms=1)
    return Snapshot(
        "BTC", 1, ob.bid, ob.ask, ob.mid, ob.mid, ob.mid, hb.bid, hb.ask, hb.mid, hb.mid, hb.mid,
        ob, hb, 0.0, 10**12, 8, 0.0, 1.0,
    )


def test_hedge_success():
    cfg = load_config()
    sim = ExecutionSim(cfg)
    r = sim.open_hedge(_snap(), "losh", 0.01)
    assert r.ok
    assert r.okx and r.hl and r.okx.ok and r.hl.ok
    assert r.okx.fee > 0 and r.hl.fee > 0


def test_second_leg_fail_flattens():
    cfg = load_config()
    sim = ExecutionSim(cfg, fail_second_leg=True)
    r = sim.open_hedge(_snap(), "losh", 0.01)
    assert not r.ok
    assert r.flattened_first
    assert "flatten" in r.reason or "failed" in r.reason
