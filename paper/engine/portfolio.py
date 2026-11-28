"""Isolated paper portfolio, coin-equal hedge, USDT/USDC books."""
from __future__ import annotations

from typing import Any

from paper.config import planned_notional, symbol_spec
from paper.engine.margin import buffer_ok, hl_maintenance, okx_mmr_for_contracts


class Portfolio:
    def __init__(self, cfg: dict) -> None:
        self.cfg = cfg
        cap = float(cfg["capital_usd"])
        self.okx_usdt = cap / 2.0
        self.hl_usdc = cap / 2.0
        self.fees = 0.0
        self.funding = 0.0
        self.spread_pnl = 0.0
        # position: one at a time per coin
        self.positions: dict[str, dict[str, Any]] = {}

    def equity(self, usdc_usdt: float = 1.0, snaps: dict | None = None) -> float:
        """Cash wallets plus unrealized spread PnL marked at executable prices."""
        return self.okx_usdt + self.hl_usdc * usdc_usdt + self.unrealized_spread_usdt(snaps, usdc_usdt)

    def to_dict(self) -> dict[str, Any]:
        return {
            "okx_usdt": self.okx_usdt,
            "hl_usdc": self.hl_usdc,
            "fees": self.fees,
            "funding": self.funding,
            "spread_pnl": self.spread_pnl,
            "positions": self.positions,
        }

    def load(self, d: dict[str, Any]) -> None:
        self.okx_usdt = float(d.get("okx_usdt", self.okx_usdt))
        self.hl_usdc = float(d.get("hl_usdc", self.hl_usdc))
        self.fees = float(d.get("fees", 0))
        self.funding = float(d.get("funding", 0))
        self.spread_pnl = float(d.get("spread_pnl", 0))
        self.positions = dict(d.get("positions") or {})

    def charge_fee(self, venue: str, fee: float) -> None:
        self.fees += fee
        if venue == "okx":
            self.okx_usdt -= fee
        else:
            self.hl_usdc -= fee

    def apply_funding(self, venue: str, amount: float) -> None:
        self.funding += amount if venue == "okx" else amount  # marked later in USDT if needed
        # Keep components in native units; equity() converts HL via FX.
        # For the funding column we store a running USD-ish sum using 1.0 unless caller converts.
        if venue == "okx":
            self.okx_usdt += amount
        else:
            self.hl_usdc += amount

    def note_spread(self, amount_usdt: float) -> None:
        self.spread_pnl += amount_usdt

    def round_qty(self, coin: str, qty: float) -> float:
        step = float(symbol_spec(self.cfg, coin)["min_base"])
        if step <= 0:
            return 0.0
        import math
        n = math.floor(qty / step + 1e-12) * step
        # fix float
        return float(round(n / step) * step)

    def unrealized_one_usdt(self, pos: dict, snap, usdc_usdt: float = 1.0) -> float:
        """Mark one hedge at the executable close (taker) prices.

        losh close: sell OKX at bid, buy HL at ask.
        lhso close: buy OKX at ask, sell HL at bid.
        Missing book prices yield 0 for that coin (do not invent a mark).
        """
        if pos.get("okx_entry_px") is None or pos.get("hl_entry_px") is None:
            return 0.0
        qty = float(pos["qty"])
        direction = pos["direction"]
        okx_entry = float(pos["okx_entry_px"])
        hl_entry = float(pos["hl_entry_px"])
        fx = float(usdc_usdt) if usdc_usdt else 1.0
        if direction == "losh":
            if snap.okx_bid is None or snap.hl_ask is None:
                return 0.0
            okx_pnl = (float(snap.okx_bid) - okx_entry) * qty
            hl_pnl = (hl_entry - float(snap.hl_ask)) * qty
        else:
            if snap.okx_ask is None or snap.hl_bid is None:
                return 0.0
            okx_pnl = (okx_entry - float(snap.okx_ask)) * qty
            hl_pnl = (float(snap.hl_bid) - hl_entry) * qty
        return okx_pnl + hl_pnl * fx

    def unrealized_spread_usdt(self, snaps: dict | None, usdc_usdt: float = 1.0) -> float:
        if not snaps or not self.positions:
            return 0.0
        total = 0.0
        for coin, pos in self.positions.items():
            snap = snaps.get(coin)
            if snap is None:
                continue
            total += self.unrealized_one_usdt(pos, snap, usdc_usdt)
        return total

    def trade_mark_pnl(self, coin: str, snap, usdc_usdt: float = 1.0) -> float | None:
        """Unrealized spread plus funding accrued on this trade, minus entry fees.

        Fees/funding already sit in the wallets (so equity sees them). This
        number is the single-trade stop input: <= -0.8% of capital => flatten.
        """
        pos = self.positions.get(coin)
        if not pos or snap is None:
            return None
        unreal = self.unrealized_one_usdt(pos, snap, usdc_usdt)
        fees = float(pos.get("fees") or 0.0)
        funding = float(pos.get("funding") or 0.0)
        return unreal + funding - fees

    def size_from_notional(self, coin: str, mid: float, notional: float | None = None) -> float:
        ntl = notional if notional is not None else planned_notional(self.cfg)
        if mid <= 0:
            return 0.0
        return self.round_qty(coin, ntl / mid)

    def size_for_hedge(
        self,
        coin: str,
        okx_mark: float,
        hl_oracle: float,
        okx_tiers: list[dict],
        hl_tiers: list[dict],
        usdc_usdt: float = 1.0,
    ) -> tuple[float, dict]:
        """Coin-equal size that fits planned notional AND the additive buffer `equity/notional >= 1/L + 3×current MMR` on both venues.

        Uses the more expensive of the two marks as the first guess so a mid
        divergence cannot push one leg's notional above isolated equity / required ratio.
        If the additive buffer still fails at planned size, shrink (never enlarge,
        never raise leverage or capital) until both sides pass or qty hits the lot step.
        """
        px = max(float(okx_mark), float(hl_oracle))
        if px <= 0:
            return 0.0, {"reason": "bad_mark"}
        qty = self.size_from_notional(coin, px)
        info: dict = {}
        for _ in range(12):
            if qty <= 0:
                return 0.0, info or {"reason": "qty_zero"}
            ok, info = self.check_liq_buffer(
                coin, qty, okx_mark, hl_oracle, okx_tiers, hl_tiers, usdc_usdt
            )
            info = dict(info)
            info["qty"] = qty
            if ok:
                return qty, info
            shrink = 1.0
            if not info.get("okx_ok") and info.get("okx_required"):
                max_ntl = self.okx_usdt / float(info["okx_required"]) * 0.999
                cur = qty * okx_mark
                if cur > 0:
                    shrink = min(shrink, max(0.0, max_ntl / cur))
            if not info.get("hl_ok") and info.get("hl_required"):
                max_ntl = self.hl_usdc / float(info["hl_required"]) * 0.999
                cur = qty * hl_oracle
                if cur > 0:
                    shrink = min(shrink, max(0.0, max_ntl / cur))
            if shrink >= 0.999999:
                shrink = 0.99
            nxt = self.round_qty(coin, qty * shrink)
            if nxt >= qty:
                nxt = self.round_qty(coin, qty - float(symbol_spec(self.cfg, coin)["min_base"]))
            if nxt <= 0 or nxt >= qty:
                return 0.0, info
            qty = nxt
        return 0.0, info

    def can_add(self, coin: str) -> tuple[bool, str]:
        if coin in self.positions:
            return False, "already_in_position"
        maxn = int(self.cfg["risk"]["max_concurrent_symbols"])
        if len(self.positions) >= maxn:
            return False, "max_concurrent"
        return True, "ok"

    def check_liq_buffer(
        self,
        coin: str,
        qty: float,
        okx_mark: float,
        hl_oracle: float,
        okx_tiers: list[dict],
        hl_tiers: list[dict],
        usdc_usdt: float = 1.0,
    ) -> tuple[bool, dict]:
        lev = float(self.cfg["leverage"])
        if lev > float(self.cfg["leverage_cap"]):
            return False, {"reason": "leverage_above_cap"}
        multiple = float(self.cfg["risk"]["mmr_buffer_multiple"])
        spec = symbol_spec(self.cfg, coin)
        ct = float(spec["okx_ct_val"])
        contracts = qty / ct if ct else 0.0
        try:
            okx = okx_mmr_for_contracts(okx_tiers, contracts)
            hl = hl_maintenance(qty * hl_oracle, hl_tiers)
        except ValueError as e:
            return False, {"reason": str(e)}
        okx_ntl = qty * okx_mark
        hl_ntl = qty * hl_oracle
        okx_ok, okx_act, okx_req = buffer_ok(self.okx_usdt, okx_ntl, lev, okx["mmr"], multiple)
        hl_ok, hl_act, hl_req = buffer_ok(self.hl_usdc, hl_ntl, lev, hl["effective_mmr"], multiple)
        info = {
            "okx_mmr": okx,
            "hl_maint": hl,
            "okx_actual": okx_act,
            "okx_required": okx_req,
            "hl_actual": hl_act,
            "hl_required": hl_req,
            "okx_ok": okx_ok,
            "hl_ok": hl_ok,
        }
        return okx_ok and hl_ok, info
