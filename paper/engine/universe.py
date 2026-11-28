"""Symbol mapping and blacklist. Full-ticker / delimiter-bounded prefix only."""
from __future__ import annotations

import re
from typing import Iterable

# Known quote/contract suffixes used to peel compact ids such as SKHYUSDT.
# This is NOT substring matching on SKHY inside unrelated tokens.
_SUFFIXES = ("SWAP", "PERP", "USDT", "USDC", "USD")

_DELIM = re.compile(r"[-:/_]+")

DEFAULT_EXACT = frozenset({"SKHY", "SKHX", "SKHYNIX"})
DEFAULT_PREFIXES = ("SKHYNIX",)


def split_tokens(symbol: str) -> list[str]:
    if symbol is None:
        return []
    raw = str(symbol).strip()
    if not raw:
        return []
    parts = [p for p in _DELIM.split(raw) if p]
    return [p.upper() for p in parts]


def peel_suffixes(token: str) -> str:
    t = token.upper()
    changed = True
    while changed and t:
        changed = False
        for s in _SUFFIXES:
            if t.endswith(s) and len(t) > len(s):
                t = t[: -len(s)]
                changed = True
    return t


def _token_banned(token: str, exact: frozenset[str], prefixes: tuple[str, ...]) -> bool:
    t = token.upper()
    if t in exact:
        return True
    for p in prefixes:
        # prefix only: SKHYNIX, SKHYNIXUSDT, etc. Not a mid-string find.
        if t == p or t.startswith(p):
            return True
    peeled = peel_suffixes(t)
    if peeled != t:
        if peeled in exact:
            return True
        for p in prefixes:
            if peeled == p or peeled.startswith(p):
                return True
    return False


def is_banned(
    symbol: str,
    exact_tokens: Iterable[str] | None = None,
    prefixes: Iterable[str] | None = None,
) -> bool:
    exact = frozenset(t.upper() for t in (exact_tokens if exact_tokens is not None else DEFAULT_EXACT))
    prefs = tuple(p.upper() for p in (prefixes if prefixes is not None else DEFAULT_PREFIXES))
    if symbol is None or str(symbol).strip() == "":
        return False
    compact = re.sub(r"[-:/_]+", "", str(symbol)).upper()
    if _token_banned(compact, exact, prefs):
        return True
    for tok in split_tokens(str(symbol)):
        if _token_banned(tok, exact, prefs):
            return True
    return False


def is_banned_from_cfg(symbol: str, cfg: dict) -> bool:
    bl = cfg.get("blacklist") or {}
    return is_banned(symbol, bl.get("exact_tokens"), bl.get("prefixes"))


def same_underlying_ok(okx_inst_id: str, hl_coin: str, expected_base: str, cfg: dict) -> bool:
    """Require exact BASE match: OKX {BASE}-USDT-SWAP vs HL {BASE}, not banned."""
    if is_banned_from_cfg(okx_inst_id, cfg) or is_banned_from_cfg(hl_coin, cfg):
        return False
    base = expected_base.upper()
    if hl_coin.upper() != base:
        return False
    if okx_inst_id.upper() != f"{base}-USDT-SWAP":
        return False
    return True
