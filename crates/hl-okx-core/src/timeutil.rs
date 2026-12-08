//! Beijing is a fixed UTC+8 offset. Pacific uses the IANA zone so a scan clock
//! follows the same daylight-saving rule as the Python `zoneinfo` clock.

use chrono::{FixedOffset, TimeZone, Utc};
use chrono_tz::America::Los_Angeles;
use chrono_tz::Asia::Shanghai;

pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 86_400_000;

pub fn bjt() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("utc+8")
}

pub fn day_key(ts_ms: i64) -> String {
    bjt()
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".into())
}

pub fn bjt_minute(ts_ms: i64) -> String {
    bjt()
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

pub fn bjt_full(ts_ms: i64) -> String {
    bjt()
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S 北京时间 UTC+8").to_string())
        .unwrap_or_default()
}

pub fn clocks(now_ms: i64) -> serde_json::Value {
    let utc = Utc.timestamp_millis_opt(now_ms).single();
    let (utc_s, bj_s, pt_s) = if let Some(utc) = utc {
        let bj = utc.with_timezone(&Shanghai);
        let pt = utc.with_timezone(&Los_Angeles);
        (
            utc.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            bj.format("%Y-%m-%d %H:%M:%S").to_string(),
            pt.format("%Y-%m-%d %H:%M:%S").to_string(),
        )
    } else {
        (String::new(), String::new(), String::new())
    };
    serde_json::json!({
        "utc": utc_s,
        "beijing": bj_s,
        "pacific": pt_s,
        "unix_ms": now_ms,
    })
}

pub fn scan_stamp(now_ms: i64) -> String {
    Utc.timestamp_millis_opt(now_ms)
        .single()
        .map(|dt| dt.format("%Y%m%dT%H%M%SZ").to_string())
        .unwrap_or_else(|| format!("{now_ms}"))
}

/// Python 3 `round` half-to-even, then scaled back.
pub fn py_round(value: f64, nd: i32) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let factor = 10f64.powi(nd);
    round_half_even(value * factor) / factor
}

pub fn py_round_i64(value: f64) -> i64 {
    py_round(value, 0) as i64
}

fn round_half_even(x: f64) -> f64 {
    let sign = if x.is_sign_negative() { -1.0 } else { 1.0 };
    let ax = x.abs();
    let floor = ax.floor();
    let frac = ax - floor;
    let mag = if (frac - 0.5).abs() <= 1e-9 {
        if (floor as i64).rem_euclid(2) == 0 {
            floor
        } else {
            floor + 1.0
        }
    } else if frac > 0.5 {
        floor + 1.0
    } else {
        floor
    };
    sign * mag
}

pub fn mean(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        None
    } else {
        Some(xs.iter().sum::<f64>() / xs.len() as f64)
    }
}

/// Python `statistics.median`: average the two middle values when the count is even.
pub fn median(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut s = xs.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = s.len();
    if n % 2 == 1 {
        Some(s[n / 2])
    } else {
        Some((s[n / 2 - 1] + s[n / 2]) / 2.0)
    }
}

/// Python `format(x, "g")` for the fee numbers this program prints.
pub fn py_g(x: f64) -> String {
    if (x - x.round()).abs() < 1e-9 && x.abs() < 1e15 {
        return format!("{}", x.round() as i64);
    }
    let mut s = format!("{x:.10}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    s
}

/// Python `format(x, ".4g")` for hurdles and spreads in conclusions.
pub fn py_sig4(x: f64) -> String {
    if !x.is_finite() {
        return "null".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    let neg = x.is_sign_negative();
    let ax = x.abs();
    let exp = ax.log10().floor() as i32;
    let scale = 10f64.powi(3 - exp);
    let mut rounded = (ax * scale).round() / scale;
    // Re-check the exponent after rounding (9.999 -> 10).
    let exp2 = rounded.log10().floor() as i32;
    if exp2 != exp {
        let scale2 = 10f64.powi(3 - exp2);
        rounded = (ax * scale2).round() / scale2;
    }
    let body = if (rounded - rounded.round()).abs() < 1e-9 && rounded.abs() >= 1.0 {
        format!("{}", rounded.round() as i64)
    } else {
        let mut s = format!("{rounded:.10}");
        if s.contains('.') {
            while s.ends_with('0') {
                s.pop();
            }
            if s.ends_with('.') {
                s.pop();
            }
        }
        s
    };
    if neg {
        format!("-{body}")
    } else {
        body
    }
}

pub fn fmt_nd(x: Option<f64>, nd: usize) -> String {
    match x {
        None => "null".into(),
        Some(v) => format!("{v:.prec$}", prec = nd),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_even_matches_python_examples() {
        assert_eq!(py_round(1.5, 0), 2.0);
        assert_eq!(py_round(2.5, 0), 2.0);
        assert_eq!(py_round(-1.5, 0), -2.0);
        assert_eq!(py_round(-2.5, 0), -2.0);
        assert_eq!(py_round(1.25, 1), 1.2);
        assert_eq!(py_round(1.35, 1), 1.4);
    }

    #[test]
    fn g_format_strips_trailing_zeros() {
        assert_eq!(py_g(5.0), "5");
        assert_eq!(py_g(5.5), "5.5");
        assert_eq!(py_g(4.5), "4.5");
        assert_eq!(py_sig4(28.0), "28");
        assert_eq!(py_sig4(1.38), "1.38");
    }
    #[test]
    fn clocks_handle_pacific_dst_and_beijing_rollover() {
        let stamp = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .timestamp_millis()
        };
        for (utc, expected_utc, beijing, pacific) in [
            (
                "2026-01-01T00:00:00Z",
                "2026-01-01 00:00:00 UTC",
                "2026-01-01 08:00:00",
                "2025-12-31 16:00:00",
            ),
            (
                "2026-07-01T00:00:00Z",
                "2026-07-01 00:00:00 UTC",
                "2026-07-01 08:00:00",
                "2026-06-30 17:00:00",
            ),
        ] {
            let times = clocks(stamp(utc));
            assert_eq!(times["utc"], expected_utc);
            assert_eq!(times["beijing"], beijing);
            assert_eq!(times["pacific"], pacific);
            assert_eq!(times["unix_ms"], stamp(utc));
        }
        let utc_midnight = stamp("2026-07-01T00:00:00Z");
        assert_eq!(clocks(utc_midnight - 1)["utc"], "2026-06-30 23:59:59 UTC");
        assert_eq!(clocks(utc_midnight)["utc"], "2026-07-01 00:00:00 UTC");
        assert_eq!(day_key(utc_midnight - 1), day_key(utc_midnight));
        let beijing_midnight = stamp("2026-06-30T16:00:00Z");
        assert_eq!(day_key(beijing_midnight - 1), "2026-06-30");
        assert_eq!(day_key(beijing_midnight), "2026-07-01");
    }

    #[test]
    fn median_and_signed_half_even_cover_boundaries() {
        for (sample, result) in [
            (&[][..], None),
            (&[3.][..], Some(3.)),
            (&[8., 1., 4.][..], Some(4.)),
            (&[8., -2., 4., 0.][..], Some(2.)),
        ] {
            assert_eq!(median(sample), result);
        }
        for (x, want) in [
            (-3.5, -4.),
            (-2.5, -2.),
            (-1.5, -2.),
            (-0.5, 0.),
            (0.5, 0.),
            (1.5, 2.),
            (2.5, 2.),
            (-2.51, -3.),
            (-2.49, -2.),
        ] {
            assert_eq!(round_half_even(x), want);
        }
    }
}
