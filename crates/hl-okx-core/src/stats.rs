//! Shared descriptive statistics for report samples.

use serde::Serialize;

/// Summary of finite samples, with missing statistics represented as `None`.
#[derive(Default, Serialize)]
pub struct SummaryStats {
    pub min: Option<f64>,
    pub p50: Option<f64>,
    pub median: Option<f64>,
    pub p95: Option<f64>,
    pub max: Option<f64>,
    pub mean: Option<f64>,
}

impl SummaryStats {
    /// Discard non-finite values and sort once before calculating the summary.
    pub fn compute(mut values: Vec<f64>) -> Self {
        values.retain(|value| value.is_finite());
        values.sort_by(f64::total_cmp);
        if values.is_empty() {
            return Self::default();
        }
        let p50 = percentile(&values, 0.5);
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        Self {
            min: values.first().copied(),
            p50,
            median: p50,
            p95: percentile(&values, 0.95),
            max: values.last().copied(),
            mean: mean.is_finite().then_some(mean),
        }
    }
}

/// Linearly interpolate the quantile `p` in an ascending sample slice.
/// Non-finite samples are ignored. Empty samples and invalid probabilities
/// outside the inclusive range 0–1 return `None`.
pub fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if !(0.0..=1.0).contains(&p) {
        return None;
    }
    let filtered;
    let sorted = if sorted.iter().all(|value| value.is_finite()) {
        sorted
    } else {
        filtered = sorted
            .iter()
            .copied()
            .filter(|value| value.is_finite())
            .collect::<Vec<_>>();
        &filtered
    };
    let position = p * sorted.len().checked_sub(1)? as f64;
    let low = sorted[position.floor() as usize];
    let high = sorted[position.ceil() as usize];
    let fraction = position.fract();
    let result = low + (high - low) * fraction;
    // Keep the established interpolation order for normal samples.
    Some(if result.is_finite() {
        result
    } else {
        low * (1. - fraction) + high * fraction
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_interpolate_and_include_endpoints() {
        let values = [0., 10., 20.];
        for (p, expected) in [(0., 0.), (0.5, 10.), (0.95, 19.), (1., 20.)] {
            assert_eq!(percentile(&values, p), Some(expected));
            assert_eq!(percentile(&[7.], p), Some(7.));
        }
        assert_eq!(percentile(&[], 0.5), None);
        assert_eq!(percentile(&values, f64::NAN), None);
        assert_eq!(percentile(&values, 1.1), None);
        assert_eq!(
            percentile(&[f64::NEG_INFINITY, 2., 6., f64::NAN], 0.5),
            Some(4.)
        );
        assert_eq!(percentile(&[-f64::MAX, f64::MAX], 0.5), Some(0.));
    }

    #[test]
    fn summaries_sort_and_keep_the_median_alias() {
        assert_eq!(SummaryStats::compute(vec![]).mean, None);
        assert_eq!(SummaryStats::compute(vec![f64::INFINITY]).p95, None);
        for (values, median, mean) in [
            (vec![7.], 7., 7.),
            (vec![9., 1., 3.], 3., 13. / 3.),
            (vec![8., 2., 4., 6., f64::NAN], 5., 5.),
        ] {
            let stats = SummaryStats::compute(values);
            assert_eq!(
                (stats.p50, stats.median, stats.mean),
                (Some(median), Some(median), Some(mean))
            );
        }
    }
}
