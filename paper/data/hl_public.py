"""Hyperliquid public info endpoint. No wallet or user state queries for trading accounts."""
from __future__ import annotations

from typing import Any

from paper.data.httputil import request_json

INFO = "https://api.hyperliquid.xyz/info"

_BLOCKED_TYPES = {
    "clearinghouseState",
    "userFunding",
    "userNonFundingLedgerUpdates",
    "userFills",
    "openOrders",
    "frontendOpenOrders",
    "orderStatus",
    "userRateLimit",
}


def info(payload: dict[str, Any]) -> tuple[Any, float]:
    t = payload.get("type")
    if t in _BLOCKED_TYPES:
        raise RuntimeError(f"blocked non-public or user-scoped info type {t}")
    return request_json("POST", INFO, payload)


def meta_and_ctxs():
    return info({"type": "metaAndAssetCtxs"})


def meta():
    return info({"type": "meta"})


def l2_book(coin: str):
    return info({"type": "l2Book", "coin": coin})


def all_mids():
    return info({"type": "allMids"})


def funding_history(coin: str, start_ms: int, end_ms: int | None = None):
    body: dict[str, Any] = {"type": "fundingHistory", "coin": coin, "startTime": int(start_ms)}
    if end_ms is not None:
        body["endTime"] = int(end_ms)
    return info(body)


def candle_snapshot(coin: str, interval: str, start_ms: int, end_ms: int):
    return info(
        {
            "type": "candleSnapshot",
            "req": {"coin": coin, "interval": interval, "startTime": int(start_ms), "endTime": int(end_ms)},
        }
    )
