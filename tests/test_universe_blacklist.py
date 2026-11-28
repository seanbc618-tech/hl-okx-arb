"""Blacklist: full ticker / delimited prefix; no SKHY substring false positives."""
from __future__ import annotations

import json
from pathlib import Path

from paper.config import REPO_ROOT, load_config
from paper.engine.universe import is_banned, is_banned_from_cfg, split_tokens


def test_split_tokens():
    assert split_tokens("xyz:SKHX") == ["XYZ", "SKHX"]
    assert split_tokens("SKHYNIX-USDT-SWAP") == ["SKHYNIX", "USDT", "SWAP"]
    assert split_tokens("BTC-USDT-SWAP") == ["BTC", "USDT", "SWAP"]


def test_banned_forms():
    banned = [
        "SKHY",
        "SKHX",
        "SKHYNIX",
        "SKHYNIX-USDT-SWAP",
        "SKHYNIX-USDC-SWAP",
        "SKHYNIXUSDT",
        "xyz:SKHX",
        "xyz:SKHY",
        "XYZ:SKHYNIX",
        "skhynix-usdt-swap",
    ]
    for s in banned:
        assert is_banned(s), s


def test_no_substring_false_positives():
    # Must not treat SKHY as a raw substring
    safe = [
        "BTC",
        "ETH",
        "SOL",
        "LINK",
        "FOOSKHY",
        "SKHYPER",
        "MASKHYDRA",
        "SKH",
        "HYNIX",
        "BTC-USDT-SWAP",
        "ETH-USDT-SWAP",
    ]
    for s in safe:
        assert not is_banned(s), s


def test_universe_overlap_no_false_positives():
    cfg = load_config()
    uni = json.loads((REPO_ROOT / "research" / "universe_overlap.json").read_text())
    offenders = []
    for s in uni.get("overlap") or []:
        if is_banned_from_cfg(s, cfg) or is_banned_from_cfg(f"{s}-USDT-SWAP", cfg):
            offenders.append(s)
    for s in uni.get("okx_usdt_swap_live") or []:
        # overlap file stores bases; live list is bases too
        if is_banned_from_cfg(s, cfg) or is_banned_from_cfg(f"{s}-USDT-SWAP", cfg):
            offenders.append(("okx", s))
    for s in uni.get("hl_perps") or []:
        if is_banned_from_cfg(s, cfg):
            offenders.append(("hl", s))
    assert offenders == []
