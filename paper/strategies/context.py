"""Build a StrategyContext from live snapshots or from plain fields."""
from __future__ import annotations

from paper.config import symbol_spec
from paper.strategies.types import BookView, FundingView, PositionView, StrategyContext

_HOUR_MS = 3_600_000


def book_for(ctx: StrategyContext, venue: str, coin: str) -> BookView | None:
    for book in ctx.books:
        if book.venue == venue and book.coin == coin:
            return book
    return None


def funding_for(ctx: StrategyContext, coin: str) -> FundingView | None:
    for row in ctx.funding:
        if row.coin == coin:
            return row
    return None


def hedge_position(ctx: StrategyContext, coin: str) -> tuple[str, float, int | None] | None:
    """Return (losh|lhso, size, opened_ms) when both legs are open."""
    okx = [p for p in ctx.positions if p.coin == coin and p.venue == "okx"]
    hl = [p for p in ctx.positions if p.coin == coin and p.venue == "hl"]
    if not okx or not hl:
        return None
    opened = okx[0].opened_ms if okx[0].opened_ms is not None else hl[0].opened_ms
    size = min(float(okx[0].size), float(hl[0].size))
    if okx[0].side == "long" and hl[0].side == "short":
        return "losh", size, opened
    if okx[0].side == "short" and hl[0].side == "long":
        return "lhso", size, opened
    return None


def single_position(ctx: StrategyContext, venue: str, coin: str) -> PositionView | None:
    rows = [p for p in ctx.positions if p.venue == venue and p.coin == coin and p.size > 0]
    return rows[0] if rows else None


def venue_symbol(cfg: dict, coin: str, venue: str) -> str:
    spec = symbol_spec(cfg, coin)
    if venue == "okx":
        return str(spec["okx_inst_id"])
    return str(spec["hl_coin"])


def coins_in(ctx: StrategyContext) -> list[str]:
    seen: list[str] = []
    for src in (ctx.funding, ctx.books, ctx.positions):
        for row in src:
            if row.coin not in seen:
                seen.append(row.coin)
    return seen


def context_from_snapshots(cfg: dict, snaps: dict, positions: dict, equity: float, fx: float | None, now_ms: int) -> StrategyContext:
    """Map the existing paper Snapshot / hedge position dicts into the plugin context."""
    books: list[BookView] = []
    funding: list[FundingView] = []
    views: list[PositionView] = []
    for coin, snap in snaps.items():
        spec = symbol_spec(cfg, coin)
        books.append(
            BookView(
                venue="okx",
                symbol=spec["okx_inst_id"],
                coin=coin,
                bid=snap.okx_bid,
                ask=snap.okx_ask,
                bid_size=snap.okx_book.bids[0].sz_base if snap.okx_book.bids else None,
                ask_size=snap.okx_book.asks[0].sz_base if snap.okx_book.asks else None,
                mark=snap.okx_mark,
                index=snap.okx_index,
                ts_ms=snap.okx_book.ts_ms,
                request_sent_ms=snap.okx_book.request_sent_ms,
                executable=True,
                bids=tuple((lv.px, lv.sz_base) for lv in snap.okx_book.bids),
                asks=tuple((lv.px, lv.sz_base) for lv in snap.okx_book.asks),
            )
        )
        books.append(
            BookView(
                venue="hl",
                symbol=spec["hl_coin"],
                coin=coin,
                bid=snap.hl_bid,
                ask=snap.hl_ask,
                bid_size=snap.hl_book.bids[0].sz_base if snap.hl_book.bids else None,
                ask_size=snap.hl_book.asks[0].sz_base if snap.hl_book.asks else None,
                mark=snap.hl_mark,
                index=snap.hl_oracle,
                ts_ms=snap.hl_book.ts_ms,
                request_sent_ms=snap.hl_book.request_sent_ms,
                executable=True,
                bids=tuple((lv.px, lv.sz_base) for lv in snap.hl_book.bids),
                asks=tuple((lv.px, lv.sz_base) for lv in snap.hl_book.asks),
            )
        )
        next_hour = ((int(now_ms) // _HOUR_MS) + 1) * _HOUR_MS
        funding.append(
            FundingView(
                coin=coin,
                okx_rate=snap.okx_funding_rate,
                okx_interval_hours=snap.okx_interval_hours,
                okx_funding_time_ms=snap.okx_funding_time_ms,
                okx_interval_source="snapshot",
                hl_hourly=snap.hl_funding_hourly,
                hl_funding_time_ms=next_hour,
            )
        )
    for coin, pos in (positions or {}).items():
        if coin not in snaps and coin not in (cfg.get("specs") or {}):
            continue
        try:
            spec = symbol_spec(cfg, coin)
        except KeyError:
            continue
        qty = float(pos.get("qty") or 0.0)
        opened = pos.get("opened_ms")
        opened_i = int(opened) if opened is not None else None
        direction = pos.get("direction")
        if direction == "losh":
            legs = (
                ("okx", spec["okx_inst_id"], "long", pos.get("okx_entry_px")),
                ("hl", spec["hl_coin"], "short", pos.get("hl_entry_px")),
            )
        elif direction == "lhso":
            legs = (
                ("okx", spec["okx_inst_id"], "short", pos.get("okx_entry_px")),
                ("hl", spec["hl_coin"], "long", pos.get("hl_entry_px")),
            )
        else:
            continue
        for venue, symbol, side, px in legs:
            views.append(
                PositionView(
                    venue=venue,
                    symbol=symbol,
                    coin=coin,
                    side=side,
                    size=qty,
                    entry_px=None if px is None else float(px),
                    opened_ms=opened_i,
                    tag=str(direction),
                )
            )
    return StrategyContext(
        now_ms=int(now_ms),
        equity=float(equity),
        positions=views,
        books=books,
        funding=funding,
        fx=fx,
    )
