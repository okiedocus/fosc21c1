//! Recording for timebases slower than the scope itself offers.
//!
//! The scope measures at 40 ms/DIV and the app averages. Taking the samples of
//! the slowest setting of the scope (25 per second) would turn mains hum into
//! a slow wave that does not exist; an average over 40 ms removes it.

use std::collections::VecDeque;

/// Points across the screen, as the scope has at its own slow settings
pub const POINTS_PER_SCREEN: usize = 1600;
/// Samples of the scope per base value: 40 ms, two periods of 50 Hz
pub const SAMPLES_PER_BASE: usize = 100;
/// Seconds per base value
pub const BASE_SECONDS: f64 = 0.04;
/// Two full screens at 3 h/DIV would be more than anyone waits for; keep one.
const MAX_BASE: usize = 4_400_000;

type Pair = (f32, f32);

#[derive(Default)]
struct Mean {
    sum: [f64; 2],
    count: usize,
}

impl Mean {
    /// Returns the average once `size` values were added.
    fn add(&mut self, value: Pair, size: usize) -> Option<Pair> {
        self.sum[0] += f64::from(value.0);
        self.sum[1] += f64::from(value.1);
        self.count += 1;
        if self.count < size {
            return None;
        }
        let [a, b] = std::mem::take(self).average();
        Some((a, b))
    }

    fn average(&self) -> [f32; 2] {
        self.sum.map(|s| (s / self.count as f64) as f32)
    }
}

/// Keeps base values of 40 ms, so that another slow timebase can show the same
/// recording again.
#[derive(Default)]
pub struct SlowRecorder {
    base: VecDeque<Pair>,
    base_mean: Mean,
    point_mean: Mean,
}

impl SlowRecorder {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_empty(&self) -> bool {
        self.base.is_empty()
    }

    /// Adds one sample in volts. Returns a new point for the screen when there
    /// are enough; `average` is the number of base values per point.
    pub fn push(&mut self, sample: Pair, average: usize) -> Option<Pair> {
        let value = self.base_mean.add(sample, SAMPLES_PER_BASE)?;
        if self.base.len() == MAX_BASE {
            self.base.pop_front();
        }
        self.base.push_back(value);
        self.point_mean.add(value, average)
    }

    /// The whole recording at another timebase. Later points continue from it.
    pub fn points(&mut self, average: usize) -> Vec<Pair> {
        self.point_mean = Mean::default();
        self.base.iter().filter_map(|&v| self.point_mean.add(v, average)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{SLOW_SOURCE, TIME_PER_DIV, X_DIVS};

    #[test]
    fn table_matches_the_sampling() {
        let source = &TIME_PER_DIV[SLOW_SOURCE];
        assert_eq!(source.label, "40ms");
        let dt = source.seconds * X_DIVS as f64 / 1600.0;
        assert!((dt * SAMPLES_PER_BASE as f64 - BASE_SECONDS).abs() < 1e-9);
        for t in TIME_PER_DIV {
            if let Some(average) = t.average {
                let point = t.seconds * X_DIVS as f64 / POINTS_PER_SCREEN as f64;
                assert!((average as f64 * BASE_SECONDS - point).abs() < 1e-9, "{}", t.label);
                assert!(average * POINTS_PER_SCREEN <= MAX_BASE);
            }
        }
    }

    #[test]
    fn removes_hum_and_keeps_the_slow_signal() {
        let mut slow = SlowRecorder::default();
        // 2500 samples per second: 1 V rising 0.1 V/s, with 0.5 V hum
        let points: Vec<Pair> = (0..25_000)
            .filter_map(|i| {
                let t = f64::from(i) / 2500.0;
                let hum = 0.5 * (std::f64::consts::TAU * 50.0 * t).sin();
                slow.push(((1.0 + 0.1 * t + hum) as f32, 2.0), 2)
            })
            .collect();
        assert_eq!(points.len(), 125);
        for (i, p) in points.iter().enumerate() {
            let middle = (i as f64 + 0.5) * 0.08;
            assert!((f64::from(p.0) - 1.0 - 0.1 * middle).abs() < 0.001, "{i} {p:?}");
            assert_eq!(p.1, 2.0);
        }
    }

    #[test]
    fn another_timebase_shows_the_same_recording() {
        let sample = |i: usize| ((i / 100) as f32, 0.0);
        let mut slow = SlowRecorder::default();
        (0..1050).for_each(|i| assert!(slow.push(sample(i), 1000).is_none()));
        // 10 base values, 0 to 9
        let points: Vec<f32> = slow.points(4).iter().map(|p| p.0).collect();
        assert_eq!(points, [1.5, 5.5]);
        // Continues with the two values and 50 samples that were left over
        let next: Vec<f32> = (1050..1200).filter_map(|i| slow.push(sample(i), 4)).map(|p| p.0).collect();
        assert_eq!(next, [9.5]);
        slow.clear();
        assert!(slow.is_empty() && slow.points(1).is_empty());
    }
}
