"""Venue registry. Adding a venue is a spec plus a fetcher, not a new strategy protocol."""
from __future__ import annotations

from paper.venues.spec import BITGET, BYBIT, DYDX, GATE, HL, KRAKEN, OKX, SKIPPED, VenueSpec

_VENUES: dict[str, VenueSpec] = {
    v.name: v for v in (OKX, HL, BITGET, GATE, KRAKEN, DYDX, BYBIT)
}


def get_venue(name: str) -> VenueSpec:
    key = str(name).strip().lower()
    if key not in _VENUES:
        known = ", ".join(sorted(_VENUES))
        raise KeyError(f"unknown venue {name!r}; known: {known}")
    return _VENUES[key]


def list_venues() -> list[VenueSpec]:
    return [_VENUES[name] for name in sorted(_VENUES)]


def skipped_venues() -> list[dict]:
    return [dict(row) for row in SKIPPED]


def is_locked_hl_okx(left: str, right: str) -> bool:
    return {str(left).lower(), str(right).lower()} == {"hl", "okx"}
