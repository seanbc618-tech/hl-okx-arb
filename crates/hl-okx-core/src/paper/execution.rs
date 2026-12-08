use crate::{signals::Snapshot, types::Book, Config};
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub enum Venue {
    #[serde(rename = "okx")]
    Okx,
    #[serde(rename = "hl")]
    Hl,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Fill {
    pub venue: Venue,
    pub buy: bool,
    pub qty: f64,
    pub px: f64,
    pub fee: f64,
}
pub struct Execution {
    pub fills: Vec<Fill>,
    pub hedged: bool,
    pub reason: &'static str,
    pub residual: bool,
}
fn fill(book: &Book, venue: Venue, buy: bool, qty: f64, mid: f64, cfg: &Config) -> Option<Fill> {
    if !(qty > 0. && qty.is_finite()) {
        return None;
    }
    let mut remaining = qty;
    let mut cost = 0.;
    for lv in if buy { &book.asks } else { &book.bids } {
        if !lv.sz_base.is_finite() || lv.sz_base <= 0.0 || !lv.px.is_finite() || lv.px <= 0.0 {
            return None;
        }
        let size = remaining.min(lv.sz_base);
        cost += size * lv.px;
        remaining -= size;
        if remaining <= 0. {
            break;
        }
    }
    if remaining > qty * f64::EPSILON * 4. {
        return None;
    }
    let slip = cfg.fees.min_slip_bps_per_leg / 10000.;
    let px = if buy {
        (cost / qty).max(mid * (1. + slip))
    } else {
        (cost / qty).min(mid * (1. - slip))
    };
    let rate = match venue {
        Venue::Okx => cfg.fees.okx_taker_bps,
        Venue::Hl => cfg.fees.hl_taker_bps,
    };
    Some(Fill {
        venue,
        buy,
        qty,
        px,
        fee: px * qty * rate / 10000.,
    })
}
pub fn execute(
    s: &Snapshot,
    losh: bool,
    qty: f64,
    cfg: &Config,
    send_ms: i64,
    fill_ms: i64,
    fail_second: bool,
) -> Execution {
    let okx = (Venue::Okx, &s.okx_book, losh, s.okx_mid);
    let hl = (Venue::Hl, &s.hl_book, !losh, s.hl_mid);
    let top = |b: &Book, buy: bool| {
        if buy { &b.asks } else { &b.bids }
            .first()
            .map_or(0., |l| l.sz_base * l.px)
    };
    let (first, second) = if top(hl.1, hl.2) <= top(okx.1, okx.2) {
        (hl, okx)
    } else {
        (okx, hl)
    };
    let mut e = Execution {
        fills: Vec::new(),
        hedged: false,
        residual: false,
        reason: "first_leg_failed",
    };
    let Some(f) = fill(first.1, first.0, first.2, qty, first.3, cfg) else {
        return e;
    };
    e.fills.push(f);
    e.reason = if send_ms > cfg.risk.second_leg_send_deadline_ms {
        "second_leg_send_timeout"
    } else if fail_second || fill_ms > cfg.risk.second_leg_fill_deadline_ms {
        "second_leg_failed"
    } else if let Some(f) = fill(second.1, second.0, second.2, qty, second.3, cfg) {
        e.fills.push(f);
        e.hedged = true;
        e.reason = "hedged";
        return e;
    } else {
        "second_leg_unfilled"
    };
    if let Some(flat) = fill(first.1, first.0, !first.2, qty, first.3, cfg) {
        e.fills.push(flat)
    } else {
        e.residual = true
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{paper::acceptance::fixture, types::Level};

    #[test]
    fn walks_depth_and_rejects_insufficient_or_invalid_levels() -> anyhow::Result<()> {
        let cfg = crate::config::load_config(None)?;
        let mut book = fixture(60000, 100., 100.)
            .remove("BTC")
            .unwrap()
            .snap
            .okx_book;
        book.asks = vec![
            Level {
                px: 101.,
                sz_base: 2.,
            },
            Level {
                px: 104.,
                sz_base: 2.,
            },
        ];
        let buy = |book: &Book, qty| fill(book, Venue::Okx, true, qty, 100., &cfg);
        assert_eq!(buy(&book, 2.).unwrap().px, 101.);
        let fill = buy(&book, 3.).unwrap();
        assert_eq!(fill.px, 102.);
        assert_eq!(fill.fee, 306. * cfg.fees.okx_taker_bps / 10000.);
        assert!(buy(&book, 4.01).is_none());
        book.asks[0].sz_base = f64::NAN;
        assert!(buy(&book, 1.).is_none());
        Ok(())
    }

    #[test]
    fn deadlines_and_one_leg_unwind_are_exact() -> anyhow::Result<()> {
        let cfg = crate::config::load_config(None)?;
        let mut s = fixture(60000, 99.5, 100.).remove("BTC").unwrap().snap;
        assert!(execute(&s, true, 1., &cfg, 2000, 3000, false).hedged);
        for (send, fill, reject, reason) in [
            (2001, 3000, false, "second_leg_send_timeout"),
            (2000, 3001, false, "second_leg_failed"),
            (2000, 3000, true, "second_leg_failed"),
        ] {
            let ex = execute(&s, true, 1., &cfg, send, fill, reject);
            assert_eq!(ex.reason, reason);
            assert!(!ex.hedged && !ex.residual);
            assert_eq!(ex.fills.len(), 2);
            assert_eq!(ex.fills[0].venue, ex.fills[1].venue);
            assert_ne!(ex.fills[0].buy, ex.fills[1].buy);
        }
        let first = execute(&s, true, 1., &cfg, 0, 0, true).fills[0].venue;
        match first {
            Venue::Okx => s.okx_book.bids.clear(),
            Venue::Hl => s.hl_book.asks.clear(),
        }
        let ex = execute(&s, true, 1., &cfg, 0, 0, true);
        assert!(ex.residual && !ex.hedged);
        assert_eq!(ex.fills.len(), 1);
        Ok(())
    }
}
