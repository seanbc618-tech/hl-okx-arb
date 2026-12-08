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
    if !slip.is_finite() || slip + 1e-9 < SLIP_BPS_PER_LEG {
        bail!("slip_bps_per_leg cannot be set below 1");
    }
    if !extra.is_finite() || extra + 1e-9 < EXTRA_BUFFER_BPS {
        bail!("extra_buffer_bps cannot be set below 2");
    }
    let taker_rt = 2.0 * (left.taker_bps + right.taker_bps);
    let slip_buf = 4.0 * slip;
    let all_in = taker_rt + slip_buf;
    let hurdle = all_in + extra;
    if !hurdle.is_finite() {
        bail!("pair cost must be finite");
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::{
        registry::require_not_locked,
        spec::{BITGET, DYDX, GATE, HL, KRAKEN, OKX},
    };

    #[test]
    fn taker_and_slippage_totals_are_symmetric_across_quotes() -> Result<()> {
        for (left, right, taker) in [
            (&OKX, &BITGET, 22.),
            (&HL, &BITGET, 21.),
            (&OKX, &HL, 19.),
            (&KRAKEN, &GATE, 25.),
            (&DYDX, &KRAKEN, 20.),
            (&DYDX, &HL, 19.),
        ] {
            for slip in [1., 4.] {
                let a = pair_cost(left, right, Some(slip), None)?;
                let b = pair_cost(right, left, Some(slip), None)?;
                assert_eq!(a["taker_round_trip_bps"], taker);
                assert_eq!(a["all_in_cost_bps"], taker + 4. * slip);
                assert_eq!(a["entry_hurdle_bps"], taker + 4. * slip + 2.);
                for field in [
                    "taker_round_trip_bps",
                    "slip_buffer_bps",
                    "all_in_cost_bps",
                    "entry_hurdle_bps",
                ] {
                    assert_eq!(a[field], b[field]);
                }
                assert_eq!(a["maker_not_used"], true);
            }
        }
        assert_eq!(
            pair_cost(&OKX, &HL, None, None)?["copied_hl_okx_gates"],
            false
        );
        assert!(require_not_locked("okx", "hl").is_err());
        Ok(())
    }

    #[test]
    fn rejects_invalid_cost_overrides() {
        for bad in [0., f64::NAN, f64::INFINITY] {
            assert!(pair_cost(&OKX, &BITGET, Some(bad), None).is_err());
            assert!(pair_cost(&OKX, &BITGET, None, Some(bad)).is_err());
        }
        assert!(pair_cost(&OKX, &BITGET, Some(f64::MAX), None).is_err());
    }
}
