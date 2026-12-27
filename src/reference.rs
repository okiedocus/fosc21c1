//! A recording that stays on screen, to compare new ones with.

use crate::protocol::X_DIVS;
use serde::{Deserialize, Serialize};

/// Both channels in volts at the probe tip or in their own unit, and times from the middle of the
/// screen, where the trigger is. So it stays right when the scales change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    samples: Vec<(f32, f32)>,
    /// Seconds from the middle of the screen to the first sample
    start: f64,
    /// Seconds per sample
    dt: f64,
    /// When it was made and with which scales, to show to the user
    pub description: String,
}

impl Reference {
    /// Sample `k` is at position `k + x0`, in samples from the left edge.
    /// `None` without samples.
    pub fn new(samples: &[(f32, f32)], x0: f64, dt: f64, seconds_per_div: f64, description: String) -> Option<Self> {
        let start = x0 * dt - seconds_per_div * X_DIVS as f64 / 2.0;
        let reference = Self { samples: samples.to_vec(), start, dt, description };
        reference.is_usable().then_some(reference)
    }

    /// Also for one from a file that could be damaged
    pub fn is_usable(&self) -> bool {
        !self.samples.is_empty()
            && self.dt.is_finite()
            && self.dt > 0.0
            && self.start.is_finite()
            && self.samples.iter().all(|s| s.0.is_finite() && s.1.is_finite())
    }

    /// For another unit
    pub fn convert(&mut self, channel: usize, convert: impl Fn(f32) -> f32) {
        for sample in &mut self.samples {
            let value = if channel == 0 { &mut sample.0 } else { &mut sample.1 };
            *value = convert(*value);
        }
    }

    /// The samples, the time of the first and the time between them
    pub fn parts(&self) -> (&[(f32, f32)], f64, f64) {
        (&self.samples, self.start, self.dt)
    }

    /// (divisions from the left edge, volts) of a channel
    pub fn points(&self, channel: usize, seconds_per_div: f64) -> impl Iterator<Item = (f64, f32)> {
        self.samples.iter().enumerate().map(move |(i, &(ch1, ch2))| {
            let seconds = self.start + i as f64 * self.dt;
            (X_DIVS as f64 / 2.0 + seconds / seconds_per_div, [ch1, ch2][channel])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLES: [(f32, f32); 5] = [(0.0, 5.0), (1.0, 4.0), (2.0, 3.0), (3.0, 2.0), (4.0, 1.0)];

    #[test]
    fn trigger_stays_in_the_middle_at_another_timebase() {
        // 1 ms/DIV, a sample every 0.5 ms from 7 ms: the third is in the middle
        let r = Reference::new(&SAMPLES, 14.0, 0.5e-3, 1e-3, String::new()).unwrap();
        let close = |found: Vec<(f64, f32)>, expected: [(f64, f32); 5]| {
            for (f, e) in found.iter().zip(expected) {
                assert!((f.0 - e.0).abs() < 1e-9 && f.1 == e.1, "{found:?}");
            }
        };
        close(r.points(0, 1e-3).collect(), [(7.0, 0.0), (7.5, 1.0), (8.0, 2.0), (8.5, 3.0), (9.0, 4.0)]);
        close(r.points(1, 0.5e-3).collect(), [(6.0, 5.0), (7.0, 4.0), (8.0, 3.0), (9.0, 2.0), (10.0, 1.0)]);
    }

    #[test]
    fn unusable_ones_are_refused() {
        let new = |samples: &[(f32, f32)], dt| Reference::new(samples, 0.0, dt, 1.0, String::new());
        assert!(new(&SAMPLES, 0.1).is_some());
        assert_eq!(new(&[], 0.1), None);
        assert_eq!(new(&SAMPLES, 0.0), None);
        assert_eq!(new(&[(f32::NAN, 0.0)], 0.1), None);
    }
}
