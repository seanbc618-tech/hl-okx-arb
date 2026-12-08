//! Settlement clocks. One next already-printed settlement per venue.
//! Later slots inside the hold are counted, not scored. A missing rate stays missing.

use crate::timeutil::{median, HOUR_MS};

const COMMON: [f64; 4] = [1.0, 2.0, 4.0, 8.0];

pub fn infer_interval_hours(times_ms: &[i64]) -> (Option<f64>, &'static str) {
    let mut times = times_ms.to_vec();
    times.sort_unstable();
    times.dedup();
    let gaps: Vec<f64> = times
        .windows(2)
        .map(|w| w[1].abs_diff(w[0]) as f64 / HOUR_MS as f64)
        .collect();
    if gaps.len() < 2 {
        return (None, "missing");
    }
    let med = median(&gaps).unwrap_or(0.0);
    let snapped = COMMON
        .into_iter()
        .min_by(|a, b| (a - med).abs().partial_cmp(&(b - med).abs()).unwrap())
        .unwrap();
    if (snapped - med).abs() <= 0.25 {
        return (Some(snapped), "history_gap");
    }
    let rounded = med.round();
    if (1.0..=24.0).contains(&rounded) && (rounded - med).abs() <= 0.05 {
        return (Some(rounded), "history_gap");
    }
    (None, "unrecognized_gap")
}

pub fn resolve_interval(published: Option<f64>, times_ms: &[i64]) -> (Option<f64>, String) {
    let (inferred, src) = infer_interval_hours(times_ms);
    let pub_h = published.filter(|p| p.is_finite() && *p > 0.0);
    if let (Some(pub_h), Some(inferred)) = (pub_h, inferred) {
        if (pub_h - inferred).abs() > 0.25 {
            return (
                None,
                format!(
                    "published_{}_disagrees_with_{}",
                    crate::timeutil::py_g(pub_h),
                    crate::timeutil::py_g(inferred)
                ),
            );
        }
    }
    if let Some(inferred) = inferred {
        if pub_h.is_none() {
            return (Some(inferred), src.into());
        }
        return (
            Some(inferred),
            format!(
                "published_{}_matches_history",
                crate::timeutil::py_g(pub_h.unwrap())
            ),
        );
    }
    if let Some(pub_h) = pub_h {
        return (Some(pub_h), "published_only".into());
    }
    (None, src.into())
}

fn step_ms(interval_h: Option<f64>) -> Option<i64> {
    let h = interval_h?;
    if !h.is_finite() {
        return None;
    }
    let step = (h * HOUR_MS as f64).round() as i64;
    if step > 0 {
        Some(step)
    } else {
        None
    }
}

pub fn next_after(now_ms: i64, last_ms: Option<i64>, interval_h: Option<f64>) -> Option<i64> {
    let step = step_ms(interval_h)?;
    let last = last_ms?;
    if last > now_ms {
        return Some(last);
    }
    let offset = now_ms.abs_diff(last) % step as u64;
    now_ms.checked_add(step - offset as i64)
}

pub fn last_print(events: &[(i64, f64)], now_ms: i64) -> Option<(i64, f64)> {
    let mut last = None;
    for (ts, rate) in events {
        if *ts <= now_ms {
            last = Some((*ts, *rate));
        } else {
            break;
        }
    }
    last
}

pub fn slots_in_hold(
    now_ms: i64,
    hold_ms: i64,
    first_ms: Option<i64>,
    interval_h: Option<f64>,
) -> i64 {
    let Some(mut t) = first_ms else {
        return 0;
    };
    let end = now_ms.saturating_add(hold_ms);
    let Some(step) = step_ms(interval_h) else {
        return if now_ms < t && t <= end { 1 } else { 0 };
    };
    let mut n = 0i64;
    let mut guard = 0;
    while t <= end && guard < 100_000 {
        if t > now_ms {
            n += 1;
        }
        let Some(next) = t.checked_add(step) else {
            break;
        };
        t = next;
        guard += 1;
    }
    n
}

pub fn project_settlement(
    events: &[(i64, f64)],
    now_ms: i64,
    interval_h: Option<f64>,
) -> (Option<f64>, Option<i64>) {
    let Some((ts, rate)) = last_print(events, now_ms) else {
        return (None, None);
    };
    (Some(rate), next_after(now_ms, Some(ts), interval_h))
}

#[derive(Clone, Debug)]
pub struct ProjectedEdge {
    pub direction: String,
    pub best_bps: f64,
    pub edge_long_left_bps: f64,
    pub edge_short_left_bps: f64,
    pub scored_left: bool,
    pub scored_right: bool,
    pub scored_left_payments: i64,
    pub scored_right_payments: i64,
    pub left_slots_in_hold: i64,
    pub right_slots_in_hold: i64,
    pub left_unscored_slots: i64,
    pub right_unscored_slots: i64,
}

pub fn edge_from_projected(
    now_ms: i64,
    hold_ms: i64,
    left_rate: Option<f64>,
    left_next_ms: Option<i64>,
    left_interval_h: Option<f64>,
    right_rate: Option<f64>,
    right_next_ms: Option<i64>,
    right_interval_h: Option<f64>,
) -> ProjectedEdge {
    let end = now_ms.saturating_add(hold_ms);
    let one = |rate: Option<f64>, nxt: Option<i64>| -> (bool, f64) {
        match (rate, nxt) {
            (Some(rate), Some(nxt)) if now_ms < nxt && nxt <= end => (true, rate),
            _ => (false, 0.0),
        }
    };
    let (score_l, pay_l) = one(left_rate, left_next_ms);
    let (score_r, pay_r) = one(right_rate, right_next_ms);
    let long_left = (-pay_l + pay_r) * 10000.0;
    let short_left = (pay_l - pay_r) * 10000.0;
    let (direction, best) = if long_left >= short_left {
        ("long_left", long_left)
    } else {
        ("short_left", short_left)
    };
    let left_slots = slots_in_hold(now_ms, hold_ms, left_next_ms, left_interval_h);
    let right_slots = slots_in_hold(now_ms, hold_ms, right_next_ms, right_interval_h);
    ProjectedEdge {
        direction: direction.into(),
        best_bps: best,
        edge_long_left_bps: long_left,
        edge_short_left_bps: short_left,
        scored_left: score_l,
        scored_right: score_r,
        scored_left_payments: if score_l { 1 } else { 0 },
        scored_right_payments: if score_r { 1 } else { 0 },
        left_slots_in_hold: left_slots,
        right_slots_in_hold: right_slots,
        left_unscored_slots: (left_slots - if score_l { 1 } else { 0 }).max(0),
        right_unscored_slots: (right_slots - if score_r { 1 } else { 0 }).max(0),
    }
}

pub fn hindsight_sum(events: &[(i64, f64)], start_ms: i64, end_ms: i64) -> f64 {
    events
        .iter()
        .filter(|(ts, _)| *ts >= start_ms && *ts <= end_ms)
        .map(|(_, rate)| *rate)
        .sum()
}

pub fn rolling_hindsight_best(left: &[(i64, f64)], right: &[(i64, f64)], window_ms: i64) -> f64 {
    let mut times = Vec::new();
    for (t, _) in left.iter().chain(right.iter()) {
        if !times.contains(t) {
            times.push(*t);
        }
    }
    times.sort_unstable();
    let mut best: f64 = 0.0;
    for ts in times {
        let a = hindsight_sum(left, ts.saturating_sub(window_ms), ts) * 10000.0;
        let b = hindsight_sum(right, ts.saturating_sub(window_ms), ts) * 10000.0;
        best = best.max((b - a).abs());
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_jitter_and_published_fallbacks() {
        for cadence in [1, 4, 8, 6] {
            let step = cadence * HOUR_MS;
            let times = [2 * step - 501, 0, step + 300, 0];
            assert_eq!(
                resolve_interval(None, &times),
                (Some(cadence as f64), "history_gap".into())
            );
            assert_eq!(
                resolve_interval(Some(cadence as f64), &times).0,
                Some(cadence as f64)
            );
        }
        for times in [&[][..], &[0][..], &[0, HOUR_MS][..]] {
            assert_eq!(resolve_interval(None, times), (None, "missing".into()));
            assert_eq!(
                resolve_interval(Some(4.), times),
                (Some(4.), "published_only".into())
            );
        }
        assert_eq!(
            resolve_interval(Some(8.), &[0, HOUR_MS, 2 * HOUR_MS]),
            (None, "published_8_disagrees_with_1".into())
        );
        assert_eq!(
            resolve_interval(None, &[0, 90_000, 180_000]),
            (None, "unrecognized_gap".into())
        );
        assert_eq!(resolve_interval(Some(f64::INFINITY), &[]).0, None);
        assert_eq!(infer_interval_hours(&[i64::MIN, 0, i64::MAX]).0, None);
    }

    #[test]
    fn settlement_window_excludes_now_and_includes_end() {
        let events = [(0, 0.0001), (HOUR_MS, 0.0002), (2 * HOUR_MS, 0.0003)];
        assert_eq!(project_settlement(&events, -1, Some(1.)), (None, None));
        assert_eq!(
            project_settlement(&events, HOUR_MS, Some(1.)),
            (Some(0.0002), Some(2 * HOUR_MS))
        );
        assert_eq!(
            project_settlement(&events, HOUR_MS, None),
            (Some(0.0002), None)
        );
        let edge = edge_from_projected(
            HOUR_MS,
            2 * HOUR_MS,
            Some(0.0002),
            Some(HOUR_MS),
            Some(1.),
            Some(0.0003),
            Some(3 * HOUR_MS),
            None,
        );
        assert!(!edge.scored_left && edge.scored_right);
        assert_eq!((edge.left_slots_in_hold, edge.right_slots_in_hold), (2, 1));
        assert_eq!(edge.scored_right_payments, 1);
        assert_eq!(edge.direction, "long_left");
    }

    #[test]
    fn aligns_long_gaps_and_handles_timestamp_overflow() {
        assert_eq!(
            next_after(120_000 * HOUR_MS + 13, Some(13), Some(1.)),
            Some(120_001 * HOUR_MS + 13)
        );
        assert_eq!(next_after(i64::MAX, Some(i64::MAX - 1), Some(1.)), None);
        assert_eq!(
            slots_in_hold(i64::MAX - 1, HOUR_MS, Some(i64::MAX), Some(1.)),
            1
        );
    }
}
