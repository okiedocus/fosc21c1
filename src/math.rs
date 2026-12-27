//! The math channel: a trace calculated from CH1 and CH2.

use crate::units;
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, SQRT_2};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Operation {
    Difference,
    Sum,
    Product,
    Integral,
    LowPass,
    HighPass,
}

impl Operation {
    pub const ALL: [Self; 6] =
        [Self::Difference, Self::Sum, Self::Product, Self::Integral, Self::LowPass, Self::HighPass];

    /// In the list to choose from
    pub fn title(self) -> &'static str {
        match self {
            Self::Difference => "CH1 − CH2",
            Self::Sum => "CH1 + CH2",
            Self::Product => "CH1 × CH2",
            Self::Integral => "Integral",
            Self::LowPass => "Low-pass filter",
            Self::HighPass => "High-pass filter",
        }
    }

    /// Whether it works on one channel instead of both
    pub fn has_source(self) -> bool {
        matches!(self, Self::Integral) || self.is_filter()
    }

    pub fn is_filter(self) -> bool {
        matches!(self, Self::LowPass | Self::HighPass)
    }

}

/// Values per division to choose from, around the automatic one
pub fn scales(automatic: f32) -> impl Iterator<Item = f32> {
    steps().skip_while(move |&s| s < automatic * 0.0009).take_while(move |&s| s < automatic * 1100.0)
}

/// In Hz
pub const CUTOFFS: std::ops::RangeInclusive<f64> = 0.01..=250e3;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Math {
    pub operation: Operation,
    /// Channel for the operations on one channel
    pub source: usize,
    /// Of the filters, in Hz
    pub cutoff: f64,
    /// Subtract the average before integrating
    pub remove_average: bool,
}

impl Default for Math {
    fn default() -> Self {
        Self { operation: Operation::Difference, source: 0, cutoff: 1000.0, remove_average: false }
    }
}

impl Math {
    pub fn is_usable(&self) -> bool {
        self.source < 2 && CUTOFFS.contains(&self.cutoff)
    }

    pub fn name(&self) -> String {
        let channel = self.source + 1;
        match self.operation {
            Operation::Integral => format!("Integral CH{channel}"),
            Operation::LowPass => format!("CH{channel} low-pass"),
            Operation::HighPass => format!("CH{channel} high-pass"),
            both => both.title().into(),
        }
    }

    /// `units` are those of the channels.
    pub fn unit(&self, units: [&str; 2]) -> String {
        match self.operation {
            Operation::Difference | Operation::Sum => units[0].into(),
            Operation::Product => units::product(units[0], units[1]),
            Operation::Integral => format!("{}·s", units[self.source]),
            Operation::LowPass | Operation::HighPass => units[self.source].into(),
        }
    }

    /// The trace for samples that are `dt` seconds apart. An integral starts at 0.
    pub fn trace(&self, samples: &[(f32, f32)], dt: f64) -> Vec<f32> {
        let source = || samples.iter().map(|s| f64::from([s.0, s.1][self.source]));
        match self.operation {
            Operation::Difference => samples.iter().map(|(a, b)| a - b).collect(),
            Operation::Sum => samples.iter().map(|(a, b)| a + b).collect(),
            Operation::Product => samples.iter().map(|(a, b)| a * b).collect(),
            Operation::Integral => {
                let mean = if self.remove_average { source().sum::<f64>() / samples.len().max(1) as f64 } else { 0.0 };
                let (mut area, mut before) = (0.0, None);
                let add = |value: f64| {
                    let value = value - mean;
                    area += before.replace(value).map_or(0.0, |b| (b + value) / 2.0 * dt);
                    area as f32
                };
                source().map(add).collect()
            }
            Operation::LowPass | Operation::HighPass => {
                let high = self.operation == Operation::HighPass;
                filter(&source().collect::<Vec<_>>(), self.cutoff * dt, high)
            }
        }
    }

    /// The part of a trace to measure. What a filter makes of the ends is uncertain:
    /// it depends on the signal outside the recording.
    pub fn measured(&self, len: usize, dt: f64) -> std::ops::Range<usize> {
        let ends = if self.operation.is_filter() { ((0.5 / (self.cutoff * dt)) as usize).min(len / 4) } else { 0 };
        ends..len - ends
    }

    /// Lowest and highest cutoff that work for a recording. Below that less than
    /// two periods fit in it, above that there are too few samples per period.
    pub fn cutoff_limits(samples: usize, dt: f64) -> [f64; 2] {
        [2.0 / (samples.max(1) as f64 * dt), 0.4 / dt]
    }
}

/// Butterworth filter, forwards and then backwards, so that the result is not
/// delayed. At `cutoff` (periods per sample) 71 % is left, as usual.
fn filter(samples: &[f64], cutoff: f64, high: bool) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    // Mirrored at the ends, so that the filter has settled where it matters. Not
    // turned upside down as well, which is usual: that keeps the first and last
    // value, and those of a pulse signal are far from its average.
    let extra = ((2.0 / cutoff.max(1e-9)) as usize).min(samples.len());
    let before = samples[..extra].iter().rev().copied();
    let after = samples[samples.len() - extra..].iter().rev().copied();
    let mut all: Vec<f64> = before.chain(samples.iter().copied()).chain(after).collect();

    // Twice through the filter: every pass may leave 84 % at the cutoff.
    let correction = (SQRT_2 - 1.0).powf(0.25);
    let w = (PI * cutoff.clamp(1e-9, 0.499)).tan();
    let w = if high { w * correction } else { w / correction };
    let scale = 1.0 / (1.0 + SQRT_2 * w + w * w);
    let b = if high { [scale, -2.0 * scale, scale] } else { [w * w * scale, 2.0 * w * w * scale, w * w * scale] };
    let a = [2.0 * (w * w - 1.0) * scale, (1.0 - SQRT_2 * w + w * w) * scale];
    let pass = |values: &mut dyn Iterator<Item = &mut f64>, start: f64| {
        // As if the signal had always been at `start` before
        let settled = if high { 0.0 } else { start };
        let (mut x, mut y) = ([start; 2], [settled; 2]);
        for value in values {
            let out = b[0] * *value + b[1] * x[0] + b[2] * x[1] - a[0] * y[0] - a[1] * y[1];
            x = [*value, x[0]];
            y = [out, y[0]];
            *value = out;
        }
    };
    let mean = |all: &[f64]| all.iter().sum::<f64>() / all.len() as f64;
    let start = mean(&all);
    pass(&mut all.iter_mut(), start);
    let start = mean(&all);
    pass(&mut all.iter_mut().rev(), start);
    all[extra..extra + samples.len()].iter().map(|&v| v as f32).collect()
}

/// 1, 2, 5, 10, ... from 1e-9 to 5e8
fn steps() -> impl Iterator<Item = f32> {
    (-9..9).flat_map(|power| [1.0, 2.0, 5.0].map(|n| (n * 10f64.powi(power)) as f32))
}

/// Value per division with which `peak` fits in 4 divisions. Keeps the one before
/// as long as that is reasonable, so that the trace does not jump.
pub fn automatic_scale(peak: f32, before: Option<f32>) -> f32 {
    if let Some(before) = before && (1.0..=4.0).contains(&(peak / before)) {
        return before;
    }
    steps().find(|step| peak <= 3.6 * step).unwrap_or(1e9)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::{FRAC_1_SQRT_2, TAU};

    const DT: f64 = 1e-5;

    fn math(operation: Operation) -> Math {
        Math { operation, ..Default::default() }
    }

    fn sine(frequency: f64, len: usize) -> Vec<(f32, f32)> {
        (0..len).map(|i| ((TAU * frequency * i as f64 * DT).sin() as f32, 1.0)).collect()
    }

    /// Largest value in the middle half
    fn height(trace: &[f32]) -> f64 {
        let n = trace.len();
        trace[n / 4..3 * n / 4].iter().fold(0f32, |m, v| m.max(v.abs())).into()
    }

    #[test]
    fn two_channels() {
        let samples = [(3.0, 2.0), (-1.0, 0.5)];
        assert_eq!(math(Operation::Difference).trace(&samples, DT), [1.0, -1.5]);
        assert_eq!(math(Operation::Sum).trace(&samples, DT), [5.0, -0.5]);
        assert_eq!(math(Operation::Product).trace(&samples, DT), [6.0, -0.5]);
        for operation in Operation::ALL {
            assert!(math(operation).trace(&[], DT).is_empty());
            assert_eq!(math(operation).trace(&[(1.0, 1.0)], DT).len(), 1);
        }
    }

    #[test]
    fn integral() {
        // 1 V during 1 ms is 1 mV·s
        let trace = Math { source: 1, ..math(Operation::Integral) }.trace(&sine(1000.0, 101), DT);
        assert_eq!(trace[0], 0.0);
        assert!((trace[100] - 1e-3).abs() < 1e-8);
        // Half a period of a sine: 1 / (pi f)
        let trace = math(Operation::Integral).trace(&sine(1000.0, 51), DT);
        assert!((f64::from(trace[50]) - 1.0 / (PI * 1000.0)).abs() < 1e-6);
        // A constant voltage gives nothing without its average.
        let trace = Math { source: 1, remove_average: true, ..math(Operation::Integral) }.trace(&sine(1000.0, 101), DT);
        assert!(trace.iter().all(|v| v.abs() < 1e-9));
    }

    #[test]
    fn filters_pass_and_stop() {
        for (frequency, low, high) in [(100.0, 1.0, 0.0), (1000.0, FRAC_1_SQRT_2, FRAC_1_SQRT_2), (10_000.0, 0.0, 1.0)] {
            let samples = sine(frequency, 4000);
            let before = height(&samples.iter().map(|s| s.0).collect::<Vec<_>>());
            for (operation, expected) in [(Operation::LowPass, low), (Operation::HighPass, high)] {
                let found = height(&math(operation).trace(&samples, DT)) / before;
                assert!((found - expected).abs() < 0.011, "{operation:?} {frequency}: {found}");
            }
        }
    }

    #[test]
    fn filters_do_not_delay_and_know_dc() {
        let samples = sine(100.0, 4000);
        let trace = math(Operation::LowPass).trace(&samples, DT);
        for (i, (found, expected)) in trace.iter().zip(&samples).enumerate() {
            // Mirroring makes a bend at the ends.
            let limit = if (150..3850).contains(&i) { 0.01 } else { 0.08 };
            assert!((found - expected.0).abs() < limit, "{i}: {found} {}", expected.0);
        }
        let dc = |operation| Math { source: 1, ..math(operation) }.trace(&samples, DT);
        assert!(dc(Operation::LowPass).iter().all(|v| (v - 1.0).abs() < 1e-5));
        assert!(dc(Operation::HighPass).iter().all(|v| v.abs() < 1e-5));
    }

    #[test]
    fn average_of_pulses() {
        // 25 % high, starting anywhere in the pulse
        for shift in (0..100).step_by(5) {
            let samples: Vec<_> = (0..800).map(|i| (if (i + shift) % 100 < 25 { 3.2 } else { 0.0 }, 0.0)).collect();
            let math = Math { cutoff: 300.0, ..math(Operation::LowPass) };
            let trace = math.trace(&samples, DT);
            let trace = &trace[math.measured(800, DT)];
            let mean = trace.iter().sum::<f32>() / trace.len() as f32;
            assert!((mean - 0.8).abs() < 0.02, "{shift}: {mean}");
            assert!(trace.iter().all(|v| (v - 0.8).abs() < 0.1), "{shift}: {trace:?}");
        }
    }

    #[test]
    fn extreme_cutoffs_stay_finite() {
        for cutoff in [*CUTOFFS.start(), *CUTOFFS.end()] {
            for operation in [Operation::LowPass, Operation::HighPass] {
                for dt in [1e-6, 1e-3, 10.0] {
                    let trace = Math { cutoff, ..math(operation) }.trace(&sine(1000.0, 1600), dt);
                    assert!(trace.iter().all(|v| v.is_finite() && v.abs() < 10.0), "{operation:?} {cutoff} {dt}");
                }
            }
        }
    }

    #[test]
    fn scales_around_the_signal() {
        assert_eq!(automatic_scale(3.0, None), 1.0);
        assert_eq!(automatic_scale(3.9, None), 2.0);
        assert_eq!(automatic_scale(3.9, Some(1.0)), 1.0); // stays
        assert_eq!(automatic_scale(4.1, Some(1.0)), 2.0);
        assert_eq!(automatic_scale(0.0, Some(1.0)), 1e-9);
        let around: Vec<f32> = scales(2.0).collect();
        assert_eq!((around[0], around[around.len() - 1]), (2e-3, 2000.0));
    }

    #[test]
    fn names_of_units() {
        let unit = |operation, source, units| Math { source, ..math(operation) }.unit(units);
        assert_eq!(unit(Operation::Product, 0, ["V", "A"]), "W");
        assert_eq!(unit(Operation::Integral, 1, ["V", "A"]), "A·s");
        assert_eq!(unit(Operation::LowPass, 1, ["V", "°C"]), "°C");
        assert_eq!(unit(Operation::Sum, 1, ["V", "V"]), "V");
    }
}
