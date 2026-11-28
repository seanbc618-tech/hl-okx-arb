//! Per-pair taker hurdle. This does not read the locked 32/40 or 27 bps HL+OKX gates.
//!
//! Entry hurdle is `2*(taker_a + taker_b) + 4*slip + extra`.
//! The all-in cost charged on a fill is that hurdle minus the extra 2 bp,
//! which is an entry gate only. Maker rates may be recorded and are not used.

use anyhow::{bail, Result};
use serde_json::{json, Value};

use super::spec::VenueSpec;
use crate::timeutil::py_g;

pub const SLIP_BPS_PER_LEG: f64 = 1.0;
pub const EXTRA_BUFFER_BPS: f64 = 2.0;

pub fn pair_cost(
    left: &VenueSpec,
    right: &VenueSpec,
    slip_bps_per_leg: Option<f64>,
    extra_buffer_bps: Option<f64>,
) -> Result<Value> {
    let slip = slip_bps_per_leg.unwrap_or(SLIP_BPS_PER_LEG);
    let extra = extra_buffer_bps.unwrap_or(EXTRA_BUFFER_BPS);
    if slip + 1e-9 < SLIP_BPS_PER_LEG {
        bail!("slip_bps_per_leg cannot be set below 1");
    }
    if extra + 1e-9 < EXTRA_BUFFER_BPS {
        bail!("extra_buffer_bps cannot be set below 2");
    }
    let taker_rt = 2.0 * (left.taker_bps + right.taker_bps);
    let slip_buf = 4.0 * slip;
    let all_in = taker_rt + slip_buf;
    let hurdle = all_in + extra;
    let formula = format!(
        "2*({}+{})+4*{}+{}={}",
        py_g(left.taker_bps),
        py_g(right.taker_bps),
        py_g(slip),
        py_g(extra),
        crate::timeutil::py_sig4(hurdle)
    );
    Ok(json!({
        "left": left.name,
        "right": right.name,
        "taker_left_bps": left.taker_bps,
        "taker_right_bps": right.taker_bps,
        "maker_left_bps": left.maker_bps,
        "maker_right_bps": right.maker_bps,
        "taker_round_trip_bps": taker_rt,
        "slip_bps_per_leg": slip,
        "slip_buffer_bps": slip_buf,
        "extra_buffer_bps": extra,
        "all_in_cost_bps": all_in,
        "entry_hurdle_bps": hurdle,
        "formula": formula,
        "maker_not_used": true,
        "fee_as_of": left.fee_as_of,
        "fee_source_left": left.fee_source,
        "fee_source_right": right.fee_source,
        "copied_hl_okx_gates": false,
    }))
}
