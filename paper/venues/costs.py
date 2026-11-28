"""Per-pair taker hurdle. Does not read the locked 32/40 or 27 bps HL+OKX gates."""
from __future__ import annotations

from paper.venues.spec import VenueSpec

# Stated because these backtests have hourly closes or last trades, not books.
# 1 bp per leg is not the HL+OKX 8 bp major slip buffer.
SLIP_BPS_PER_LEG = 1.0
# Extra gate so a close print is not treated as a fill at the touch.
# This is not the HL+OKX 5 bp extra that produces the 32 bp major gate.
EXTRA_BUFFER_BPS = 2.0


def pair_cost(
    left: VenueSpec,
    right: VenueSpec,
    *,
    slip_bps_per_leg: float | None = None,
    extra_buffer_bps: float | None = None,
) -> dict:
    slip = SLIP_BPS_PER_LEG if slip_bps_per_leg is None else float(slip_bps_per_leg)
    extra = EXTRA_BUFFER_BPS if extra_buffer_bps is None else float(extra_buffer_bps)
    if slip + 1e-9 < SLIP_BPS_PER_LEG:
        raise ValueError("slip_bps_per_leg cannot be set below 1")
    if extra + 1e-9 < EXTRA_BUFFER_BPS:
        raise ValueError("extra_buffer_bps cannot be set below 2")
    taker_rt = 2.0 * (float(left.taker_bps) + float(right.taker_bps))
    slip_buf = 4.0 * slip
    all_in = taker_rt + slip_buf
    hurdle = all_in + extra
    formula = (
        f"2*({left.taker_bps:g}+{right.taker_bps:g})+4*{slip:g}+{extra:g}"
        f"={hurdle:.4g}"
    )
    return {
        "left": left.name,
        "right": right.name,
        "taker_left_bps": float(left.taker_bps),
        "taker_right_bps": float(right.taker_bps),
        "maker_left_bps": left.maker_bps,
        "maker_right_bps": right.maker_bps,
        "taker_round_trip_bps": taker_rt,
        "slip_bps_per_leg": slip,
        "slip_buffer_bps": slip_buf,
        "extra_buffer_bps": extra,
        "all_in_cost_bps": all_in,
        "entry_hurdle_bps": hurdle,
        "formula": formula,
        "maker_not_used": True,
        "fee_as_of": left.fee_as_of,
        "fee_source_left": left.fee_source,
        "fee_source_right": right.fee_source,
        "copied_hl_okx_gates": False,
    }
