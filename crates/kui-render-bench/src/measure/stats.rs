//! Nearest-rank percentiles, the prototype's method (`PROTO/report.rs`), so
//! the two harnesses summarise the same samples the same way.

/// A summary of one measure over a run's frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
}

impl Summary {
    /// Sorts `samples` in place. `None` when there are none.
    pub fn of(samples: &mut [f64]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        samples.sort_by(f64::total_cmp);
        let n = samples.len();
        let rank = |p: f64| samples[((p * n as f64).ceil() as usize).clamp(1, n) - 1];
        Some(Self {
            n,
            p50: rank(0.50),
            p95: rank(0.95),
            p99: rank(0.99),
            min: samples[0],
            max: samples[n - 1],
            mean: samples.iter().sum::<f64>() / n as f64,
        })
    }
}

/// The median of a few values (sorted in place); `None` when empty.
pub fn median(values: &mut [f64]) -> Option<f64> {
    Summary::of(values).map(|s| s.p50)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_matches_the_prototype() {
        let mut samples: Vec<f64> = (1..=100).rev().map(f64::from).collect();
        let s = Summary::of(&mut samples).expect("samples");
        assert_eq!(
            (s.n, s.p50, s.p95, s.p99, s.min, s.max),
            (100, 50.0, 95.0, 99.0, 1.0, 100.0)
        );
        let mut three = [3.0, 1.0, 2.0];
        assert_eq!(median(&mut three), Some(2.0));
        assert_eq!(Summary::of(&mut []), None);
    }
}
