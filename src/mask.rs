//! Mask test: compares every triggered screen with a margin around a reference
//! trace, to catch rare faults.

use crate::reference::Reference;

/// How far a signal may be from the reference
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Margin {
    /// Per channel
    pub volts: [f32; 2],
    pub seconds: f64,
}

/// Lowest and highest allowed voltage for every sample of the reference
pub struct Mask {
    pub margin: Margin,
    /// Seconds from the middle of the screen to the first sample
    start: f64,
    /// Seconds per sample
    dt: f64,
    /// The margin in samples of the reference
    reach: usize,
    limits: [Vec<(f32, f32)>; 2],
}

impl Mask {
    pub fn new(reference: &Reference, margin: Margin) -> Self {
        let (samples, start, dt) = reference.parts();
        // An edge can always fall on either side of a sample.
        let reach = ((margin.seconds / dt).ceil() as usize).clamp(1, samples.len());
        let limits = [0, 1].map(|ch| {
            let values: Vec<f32> = samples.iter().map(|&(a, b)| [a, b][ch]).collect();
            let low = window(&values, reach, |a, b| a <= b);
            let high = window(&values, reach, |a, b| a >= b);
            let volts = margin.volts[ch];
            low.into_iter().zip(high).map(|(l, h)| (l - volts, h + volts)).collect()
        });
        Self { margin, start, dt, reach, limits }
    }

    /// Which samples (channel, index) are outside the mask. The first sample is at
    /// `start` seconds from the middle of the screen. What the reference does not
    /// cover is not tested; `None` if that is everything. That includes its ends:
    /// an edge just outside them could be allowed.
    pub fn test(
        &self,
        samples: &[(f32, f32)],
        start: f64,
        dt: f64,
        enabled: [bool; 2],
    ) -> Option<Vec<(usize, usize)>> {
        let ends = self.reach as f64;
        let covered = ends..=(self.limits[0].len() - 1) as f64 - ends;
        let mut compared = false;
        let mut outside = Vec::new();
        for (i, &(ch1, ch2)) in samples.iter().enumerate() {
            let position = (start + i as f64 * dt - self.start) / self.dt;
            if !covered.contains(&position) {
                continue;
            }
            for ch in [0, 1].into_iter().filter(|&ch| enabled[ch]) {
                compared = true;
                // Between two samples both limits are allowed.
                let (a, b) = (self.limits[ch][position as usize], self.limits[ch][position.ceil() as usize]);
                let value = [ch1, ch2][ch];
                if value < a.0.min(b.0) || value > a.1.max(b.1) {
                    outside.push((ch, i));
                }
            }
        }
        compared.then_some(outside)
    }

    /// (seconds from the middle of the screen, lowest, highest) of a channel
    pub fn limits(&self, channel: usize) -> impl Iterator<Item = (f64, f32, f32)> {
        self.limits[channel]
            .iter()
            .enumerate()
            .map(|(i, &(low, high))| (self.start + i as f64 * self.dt, low, high))
    }
}

/// The best value within `reach` samples on both sides of every sample. Takes
/// the same time for every `reach`.
fn window(values: &[f32], reach: usize, better: impl Fn(f32, f32) -> bool) -> Vec<f32> {
    // Candidates, the best first; each is worse than the one before.
    let mut candidates = std::collections::VecDeque::new();
    let mut next = 0;
    (0..values.len())
        .map(|i| {
            while next < values.len() && next <= i + reach {
                while candidates.back().is_some_and(|&c: &usize| better(values[next], values[c])) {
                    candidates.pop_back();
                }
                candidates.push_back(next);
                next += 1;
            }
            while candidates[0] + reach < i {
                candidates.pop_front();
            }
            values[candidates[0]]
        })
        .collect()
}

/// Chooses which screens to test: with overlap, so that nothing in between is
/// skipped, but not all of them, as there can be thousands per second.
#[derive(Default)]
pub struct Chooser {
    /// Number of the first sample of the next screen
    next: u64,
}

impl Chooser {
    pub fn wanted(&self, start: u64) -> bool {
        start >= self.next
    }

    /// After a fault the next screen has no overlap, so that it counts once.
    pub fn tested(&mut self, start: u64, len: usize, failed: bool) {
        self.next = start + if failed { len as u64 } else { len as u64 / 4 };
    }
}

/// Totals since the start of the test
#[derive(Default)]
pub struct Results {
    pub tested: u64,
    pub failed: u64,
    /// Local time of the last fault
    pub last: Option<i64>,
}

/// A short beep, without waiting for it
#[cfg(windows)]
pub fn beep() {
    unsafe extern "system" {
        fn Beep(frequency: u32, milliseconds: u32) -> i32;
    }
    // SAFETY: takes numbers only.
    std::thread::spawn(|| unsafe { Beep(1000, 200) });
}

#[cfg(not(windows))]
pub fn beep() {}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 1e-5;
    const START: f64 = -5e-3;

    /// 1 kHz, 25 % high, 1000 samples, with the trigger in the middle
    fn square(shift: f64) -> Vec<(f32, f32)> {
        let high = |i: usize| (START + i as f64 * DT + shift + 1e-9).rem_euclid(1e-3) < 0.25e-3;
        (0..1000).map(|i| (if high(i) { 3.3 } else { 0.0 }, 1.0)).collect()
    }

    fn mask(volts: f32, seconds: f64) -> Mask {
        // 1 ms/DIV has 16 ms on screen: the first sample is at 3 ms.
        let reference = Reference::new(&square(0.0), 300.0, DT, 1e-3, String::new()).unwrap();
        Mask::new(&reference, Margin { volts: [volts; 2], seconds })
    }

    fn faults(mask: &Mask, samples: &[(f32, f32)]) -> usize {
        mask.test(samples, START, DT, [true; 2]).unwrap().len()
    }

    #[test]
    fn small_differences_pass_and_larger_ones_fail() {
        let mask = mask(0.3, 3e-5);
        assert_eq!(faults(&mask, &square(0.0)), 0);
        assert_eq!(faults(&mask, &square(2.5e-5)), 0);
        assert_eq!(faults(&mask, &square(-2.5e-5)), 0);
        assert!(faults(&mask, &square(6e-5)) > 0);
        assert!(faults(&mask, &square(-6e-5)) > 0);
        let higher = |by: f32| square(0.0).iter().map(|s| (s.0 + by, s.1)).collect::<Vec<_>>();
        assert_eq!(faults(&mask, &higher(0.25)), 0);
        assert!(faults(&mask, &higher(0.35)) > 900);
        assert!(faults(&mask, &higher(-0.35)) > 900);
    }

    #[test]
    fn a_single_wrong_sample_is_found() {
        let mask = mask(0.3, 3e-5);
        let mut samples = square(0.0);
        samples[460].0 = 1.0;
        samples[700].1 = 0.0;
        assert_eq!(mask.test(&samples, START, DT, [true; 2]), Some(vec![(0, 460), (1, 700)]));
        assert_eq!(mask.test(&samples, START, DT, [true, false]), Some(vec![(0, 460)]));
    }

    #[test]
    fn a_sample_of_jitter_is_always_allowed() {
        let mask = mask(0.1, 0.0);
        for tenth in -9..=9 {
            assert_eq!(faults(&mask, &square(f64::from(tenth) * 0.1 * DT)), 0, "{tenth}");
        }
    }

    #[test]
    fn only_where_there_is_a_reference() {
        let mask = mask(0.3, 3e-5);
        let wrong = [(9.0, 9.0); 10];
        assert_eq!(mask.test(&wrong, 6e-3, DT, [true; 2]), None);
        assert_eq!(mask.test(&wrong, -6e-3, DT, [true; 2]), None);
        assert_eq!(mask.test(&wrong, 0.0, DT, [false; 2]), None);
        // The reference ends at sample 999, less 3 for the margin.
        let half = mask.test(&wrong, START + 991.5 * DT, DT, [true, false]).unwrap();
        assert_eq!(half.len(), 5);
    }

    #[test]
    fn window_is_the_same_as_searching() {
        let values: Vec<f32> = (0..200).map(|i| ((i * 7919) % 101) as f32).collect();
        for reach in [1, 2, 7, 50, 200] {
            let found = window(&values, reach, |a, b| a <= b);
            for (i, &f) in found.iter().enumerate() {
                let near = &values[i.saturating_sub(reach)..(i + reach + 1).min(200)];
                assert_eq!(f, near.iter().copied().fold(f32::MAX, f32::min));
            }
        }
    }

    #[test]
    fn screens_overlap_without_holes_and_a_fault_counts_once() {
        // A trigger every 100 samples, screens of 1600; one wrong sample
        let fault = 50_030;
        let mut chooser = Chooser::default();
        let (mut covered, mut faults, mut tested) = (0, 0, 0);
        for start in (0..200_000u64).step_by(100) {
            if !chooser.wanted(start) {
                continue;
            }
            assert!(start <= covered, "hole before {start}");
            covered = start + 1600;
            let failed = (start..covered).contains(&fault);
            chooser.tested(start, 1600, failed);
            faults += u32::from(failed);
            tested += 1;
        }
        assert_eq!(faults, 1);
        assert!(tested < 510, "{tested}");
    }
}
