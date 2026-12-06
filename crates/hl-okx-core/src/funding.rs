//! Settlement-aligned funding math.
//!
//! OKX settles on the public interval (1h, 2h, 4h, or 8h). HL settles every
//! hour. Only the next already-known OKX settlement and the next HL hour are
//! scored. The HL hourly rate is never multiplied by 8. A missing rate stays
//! unscored; it is not replaced with zero inside the edge.

use std::collections::BTreeMap;

use crate::config::Config;
use crate::risk::{round_trip_hurdle_bps, taker_leg_bps};
use crate::timeutil::{mean, median, HOUR_MS};
use anyhow::Result;
use serde_json::Value;

const ALLOWED: [f64; 4] = [1.0, 2.0, 4.0, 8.0];

pub fn snap_okx_interval_hours(hours: Option<f64>) -> Option<f64> {
    let h = hours?;
    if h <= 0.0 {
        return None;
    }
    let best = ALLOWED
        .into_iter()
        .min_by(|a, b| (*a - h).abs().partial_cmp(&(*b - h).abs()).unwrap())
        .unwrap();
    if (best - h).abs() > 0.25 {
        None
    } else {
        Some(best)
    }
}

pub fn infer_okx_interval_hours(funding_times_ms: &[i64]) -> (Option<f64>, &'static str) {
    let mut times = funding_times_ms.to_vec();
    times.sort_unstable();
    let gaps: Vec<f64> = times
        .windows(2)
        .filter_map(|w| {
            if w[1] > w[0] {
                Some((w[1] - w[0]) as f64 / HOUR_MS as f64)
            } else {
                None
            }
        })
        .collect();
    if gaps.is_empty() {
        return (None, "missing");
    }
    let med = median(&gaps).unwrap_or(0.0);
    match snap_okx_interval_hours(Some(med)) {
        Some(snapped) => (Some(snapped), "history_gap"),
        None => (None, "unrecognized_gap"),
    }
}

/// Funding prints can arrive slightly before or after the scheduled hour.
pub(crate) fn covers_window(times: &[i64], hours: Option<f64>, start: i64, end: i64) -> bool {
    const SLOT_JITTER_MS: u64 = 300_000;
    let Some(hours) = hours.filter(|h| h.is_finite() && h.fract() == 0. && (1.0..=24.).contains(h))
    else {
        return false;
    };
    let step = hours as i64;
    let slots: std::collections::BTreeSet<_> = times
        .iter()
        .filter_map(|&t| {
            let slot = (t + HOUR_MS / 2).div_euclid(HOUR_MS);
            (t.abs_diff(slot * HOUR_MS) <= SLOT_JITTER_MS).then_some(slot)
        })
        .collect();
    let Some(&anchor) = slots.first() else {
        return false;
    };
    if start < 0 || end <= start {
        return false;
    }
    let first = start / HOUR_MS + i64::from(start % HOUR_MS != 0);
    let first = first + (anchor - first).rem_euclid(step);
    let end_slot = end / HOUR_MS + i64::from(end % HOUR_MS != 0);
    let mut expected = (first..end_slot).step_by(step as usize).peekable();
    expected.peek().is_some() && expected.all(|slot| slots.contains(&slot))
}

fn slots_after(first_ms: Option<i64>, now_ms: i64, end_ms: i64, step_ms: Option<i64>) -> i64 {
    let Some(mut t) = first_ms else {
        return 0;
    };
    let Some(step) = step_ms.filter(|s| *s > 0) else {
        return if now_ms < t && t <= end_ms { 1 } else { 0 };
    };
    let mut guard = 0;
    while t <= now_ms && guard < 100_000 {
        t += step;
        guard += 1;
    }
    let mut n = 0;
    while t <= end_ms && n < 100_000 {
        n += 1;
        t += step;
    }
    n
}

pub struct KnownEdge {
    pub direction: String,
    pub best_bps: f64,
    pub edge_losh_bps: f64,
    pub edge_lhso_bps: f64,
    pub scored_okx: bool,
    pub scored_hl: bool,
    pub scored_okx_payments: i64,
    pub scored_hl_hours: i64,
    pub okx_slots_in_hold: i64,
    pub hl_slots_in_hold: i64,
    pub okx_unscored_slots: i64,
    pub hl_unscored_hours: i64,
    pub okx_rate: Option<f64>,
    pub hl_hourly: Option<f64>,
    pub okx_interval_hours: Option<f64>,
}

pub fn known_edge_bps(
    now_ms: i64,
    hold_ms: i64,
    okx_rate: Option<f64>,
    okx_next_ms: Option<i64>,
    okx_interval_hours: Option<f64>,
    hl_hourly: Option<f64>,
    hl_next_ms: Option<i64>,
) -> KnownEdge {
    let end = now_ms + hold_ms;
    let step = okx_interval_hours
        .filter(|h| *h > 0.0)
        .map(|h| (h * HOUR_MS as f64).round() as i64);
    let okx_slots = slots_after(okx_next_ms, now_ms, end, step);
    let hl_slots = if hl_next_ms.is_some() {
        slots_after(hl_next_ms, now_ms, end, Some(HOUR_MS))
    } else {
        0
    };
    let score_okx =
        okx_rate.is_some() && okx_next_ms.is_some_and(|t| now_ms < t && t <= now_ms + hold_ms);
    let score_hl =
        hl_hourly.is_some() && hl_next_ms.is_some_and(|t| now_ms < t && t <= now_ms + hold_ms);
    let okx = if score_okx {
        okx_rate.unwrap_or(0.0)
    } else {
        0.0
    };
    let hl = if score_hl {
        hl_hourly.unwrap_or(0.0)
    } else {
        0.0
    };
    let losh = (-okx + hl) * 10000.0;
    let lhso = (okx - hl) * 10000.0;
    let (direction, best) = if losh >= lhso {
        ("losh", losh)
    } else {
        ("lhso", lhso)
    };
    KnownEdge {
        direction: direction.into(),
        best_bps: best,
        edge_losh_bps: losh,
        edge_lhso_bps: lhso,
        scored_okx: score_okx,
        scored_hl: score_hl,
        scored_okx_payments: if score_okx { 1 } else { 0 },
        scored_hl_hours: if score_hl { 1 } else { 0 },
        okx_slots_in_hold: okx_slots,
        hl_slots_in_hold: hl_slots,
        okx_unscored_slots: (okx_slots - if score_okx { 1 } else { 0 }).max(0),
        hl_unscored_hours: (hl_slots - if score_hl { 1 } else { 0 }).max(0),
        okx_rate,
        hl_hourly,
        okx_interval_hours,
    }
}

pub struct CarryDecision {
    pub edge: KnownEdge,
    pub taker_round_trip_bps: f64,
    pub slip_buffer_bps: f64,
    pub hurdle_bps: f64,
    pub enter: bool,
}

pub fn carry_decision(
    edge: KnownEdge,
    cfg: &Config,
    params: Option<&serde_json::Map<String, Value>>,
) -> Result<CarryDecision> {
    let hurdle = round_trip_hurdle_bps(cfg, params)?;
    let (taker, slip) = taker_leg_bps(cfg);
    let best = edge.best_bps;
    let enter = best + 1e-12 >= hurdle && best > 0.0;
    Ok(CarryDecision {
        edge,
        taker_round_trip_bps: taker,
        slip_buffer_bps: slip,
        hurdle_bps: hurdle,
        enter,
    })
}

pub struct ExPost {
    pub okx_settlements: usize,
    pub hl_hours: usize,
    pub okx_signed_bps: f64,
    pub hl_signed_bps: f64,
    pub static_losh_bps: f64,
    pub static_lhso_bps: f64,
    pub best_static_bps: f64,
    pub best_static_direction: &'static str,
    pub span_days: f64,
    pub best_static_bps_per_day: Option<f64>,
}

pub fn ex_post_static(okx: &[(i64, f64)], hl: &[(i64, f64)], start_ms: i64, end_ms: i64) -> ExPost {
    let okx_r: Vec<f64> = okx
        .iter()
        .filter(|(t, _)| *t >= start_ms && *t <= end_ms)
        .map(|(_, r)| *r)
        .collect();
    let hl_r: Vec<f64> = hl
        .iter()
        .filter(|(t, _)| *t >= start_ms && *t <= end_ms)
        .map(|(_, r)| *r)
        .collect();
    let okx_bps = okx_r.iter().sum::<f64>() * 10000.0;
    let hl_bps = hl_r.iter().sum::<f64>() * 10000.0;
    let span_ms = (end_ms - start_ms).max(1) as f64;
    let days = span_ms / 86_400_000.0;
    let losh = -okx_bps + hl_bps;
    let lhso = -losh;
    let (dir, best) = if losh >= lhso {
        ("losh", losh)
    } else {
        ("lhso", lhso)
    };
    ExPost {
        okx_settlements: okx_r.len(),
        hl_hours: hl_r.len(),
        okx_signed_bps: okx_bps,
        hl_signed_bps: hl_bps,
        static_losh_bps: losh,
        static_lhso_bps: lhso,
        best_static_bps: best,
        best_static_direction: dir,
        span_days: days,
        best_static_bps_per_day: if days > 0.0 { Some(best / days) } else { None },
    }
}

pub fn rolling_best(okx: &[(i64, f64)], hl: &[(i64, f64)], window_ms: i64) -> f64 {
    if okx.is_empty() && hl.is_empty() {
        return 0.0;
    }
    let mut times = Vec::new();
    for (t, _) in okx.iter().chain(hl.iter()) {
        if !times.contains(t) {
            times.push(*t);
        }
    }
    times.sort_unstable();
    let mut best: f64 = 0.0;
    for t in times {
        let block = ex_post_static(okx, hl, t - window_ms, t);
        best = best.max(block.best_static_bps);
    }
    best
}

pub fn ex_post_json(block: &ExPost) -> Value {
    serde_json::json!({
        "okx_settlements": block.okx_settlements,
        "hl_hours": block.hl_hours,
        "okx_signed_bps": block.okx_signed_bps,
        "hl_signed_bps": block.hl_signed_bps,
        "okx_abs_bps": block.okx_signed_bps.abs(), // placeholder overwritten by caller if needed
        "static_losh_bps": block.static_losh_bps,
        "static_lhso_bps": block.static_lhso_bps,
        "best_static_bps": block.best_static_bps,
        "best_static_direction": block.best_static_direction,
        "span_days": block.span_days,
        "best_static_bps_per_day": block.best_static_bps_per_day,
        "hl_hourly_times_8_used": false,
        "note": "Ex-post sum of public settlement rates while a hedge is imagined held for the whole window. The favorable direction is known only after the window. This is not a fill and not locked income.",
    })
}

/// Silence unused import if mean is only used by tests of interval gaps.
#[allow(dead_code)]
fn _mean_used(xs: &[f64]) -> Option<f64> {
    mean(xs)
}

pub fn edge_map(edge: &KnownEdge) -> BTreeMap<&'static str, f64> {
    let mut m = BTreeMap::new();
    m.insert("best", edge.best_bps);
    m
}
