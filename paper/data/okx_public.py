"""OKX public REST only. No account/position private endpoints."""
from __future__ import annotations

from typing import Any

from paper.data.httputil import request_json

BASE = "https://www.okx.com"

# Private / account paths must never be called.
_BLOCKED = (
    "/api/v5/account",
    "/api/v5/trade",
    "/api/v5/users",
    "/api/v5/asset",
    "OK-ACCESS",
)


def _get(path: str, params: dict[str, str] | None = None) -> tuple[Any, float]:
    if any(b.lower() in path.lower() for b in ("/account", "/trade", "/users/subaccount", "/asset")):
        raise RuntimeError(f"blocked non-public path {path}")
    q = ""
    if params:
        q = "?" + "&".join(f"{k}={v}" for k, v in params.items())
    return request_json("GET", f"{BASE}{path}{q}")


def ticker(inst_id: str):
    return _get("/api/v5/market/ticker", {"instId": inst_id})


def books(inst_id: str, sz: int = 25):
    return _get("/api/v5/market/books", {"instId": inst_id, "sz": str(sz)})


def mark_price(inst_id: str):
    return _get("/api/v5/public/mark-price", {"instType": "SWAP", "instId": inst_id})


def index_tickers(inst_id_spot: str):
    return _get("/api/v5/market/index-tickers", {"instId": inst_id_spot})


def funding_rate(inst_id: str):
    return _get("/api/v5/public/funding-rate", {"instId": inst_id})


def funding_rate_history(inst_id: str, limit: int = 100, after: str | None = None, before: str | None = None):
    params = {"instId": inst_id, "limit": str(limit)}
    if after:
        params["after"] = after
    if before:
        params["before"] = before
    return _get("/api/v5/public/funding-rate-history", params)


def history_candles(inst_id: str, bar: str = "1H", limit: int = 100, after: str | None = None):
    params = {"instId": inst_id, "bar": bar, "limit": str(limit)}
    if after:
        params["after"] = after
    return _get("/api/v5/market/history-candles", params)


def instruments_swap():
    return _get("/api/v5/public/instruments", {"instType": "SWAP"})


def position_tiers_isolated(uly: str):
    """Public leverage / MMR tiers. This is not a private position query."""
    return _get(
        "/api/v5/public/position-tiers",
        {"instType": "SWAP", "tdMode": "isolated", "uly": uly},
    )


def first(data_obj: dict, default=None):
    rows = (data_obj or {}).get("data") or []
    return rows[0] if rows else default
