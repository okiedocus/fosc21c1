//! Frequency spectrum of a recording (FFT with a Hann window).

use rustfft::{FftPlanner, num_complex::Complex};
use std::f64::consts::{PI, SQRT_2, TAU};

const MIN_SAMPLES: usize = 32;
/// The Hann window spreads a sine over this many steps on both sides.
const PEAK_WIDTH: usize = 3;
/// Peaks must be this many times the typical (median) level, so not noise.
const PEAK_ABOVE_NOISE: f32 = 6.0;
/// Peaks must be at least this part of the highest one.
const PEAK_RELATIVE: f32 = 0.01;

#[derive(Debug, Clone, PartialEq)]
pub struct Spectrum {
    /// Hz between two levels; the first level is at 0 Hz
    pub step: f64,
    /// Effective voltage (RMS) per frequency
    pub levels: Vec<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Peak {
    pub frequency: f64,
    /// Effective voltage (RMS)
    pub volts: f64,
}

pub fn decibel(volts: f64) -> f64 {
    20.0 * volts.max(1e-9).log10()
}

impl Spectrum {
    /// The DC part is left out. `None` with too few samples.
    pub fn new(planner: &mut FftPlanner<f32>, samples: &[f32], dt: f64) -> Option<Self> {
        let n = samples.len();
        if n < MIN_SAMPLES {
            return None;
        }
        let mean = samples.iter().map(|&v| f64::from(v)).sum::<f64>() / n as f64;
        let mut values: Vec<Complex<f32>> = samples
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let window = 0.5 - 0.5 * (TAU * i as f64 / n as f64).cos();
                Complex::new(((f64::from(v) - mean) * window) as f32, 0.0)
            })
            .collect();
        planner.plan_fft_forward(n).process(&mut values);
        // The window halves the signal, and half of it is at negative frequencies.
        let scale = (4.0 / (n as f64 * SQRT_2)) as f32;
        Some(Self {
            step: 1.0 / (n as f64 * dt),
            levels: values[..=n / 2].iter().map(|c| c.norm() * scale).collect(),
        })
    }

    /// The highest peaks, at most `count`, in order of frequency.
    pub fn peaks(&self, count: usize) -> Vec<Peak> {
        let mut sorted = self.levels.clone();
        sorted.sort_by(f32::total_cmp);
        let noise = sorted[sorted.len() / 2];
        let highest = sorted[sorted.len() - 1];
        let minimum = (noise * PEAK_ABOVE_NOISE).max(highest * PEAK_RELATIVE).max(1e-9);

        let mut peaks: Vec<Peak> = (2..self.levels.len() - 1)
            .filter(|&i| {
                let around = i.saturating_sub(PEAK_WIDTH)..(i + PEAK_WIDTH + 1).min(self.levels.len());
                let level = self.levels[i];
                level >= minimum && self.levels[around].iter().all(|&other| other <= level)
            })
            .map(|i| self.interpolate(i))
            .collect();
        peaks.sort_by(|a, b| b.volts.total_cmp(&a.volts));
        peaks.truncate(count);
        peaks.sort_by(|a, b| a.frequency.total_cmp(&b.frequency));
        peaks
    }

    /// The real top lies between the steps. For a sine and a Hann window its
    /// place and height follow exactly from the highest level and its neighbour.
    fn interpolate(&self, i: usize) -> Peak {
        let [left, top, right] = [i - 1, i, i + 1].map(|k| f64::from(self.levels[k]));
        let ratio = left.max(right) / top;
        let shift = ((2.0 * ratio - 1.0) / (1.0 + ratio)).clamp(0.0, 0.5);
        let loss = if shift < 1e-6 {
            1.0
        } else {
            (PI * shift).sin() / (PI * shift * (1.0 - shift * shift))
        };
        let direction = if right > left { 1.0 } else { -1.0 };
        Peak { frequency: (i as f64 + direction * shift) * self.step, volts: top / loss }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spectrum(n: usize, dt: f64, f: impl Fn(f64) -> f64) -> Option<Spectrum> {
        let samples: Vec<f32> = (0..n).map(|i| f(i as f64 * dt) as f32).collect();
        Spectrum::new(&mut FftPlanner::new(), &samples, dt)
    }

    #[test]
    fn finds_frequency_and_voltage_between_the_steps() {
        for frequency in [50.0, 51.3, 123.4, 1777.7] {
            let s = spectrum(12800, 1e-4, |t| 5.0 + 0.2 * (TAU * frequency * t).sin()).unwrap();
            let peaks = s.peaks(5);
            assert_eq!(peaks.len(), 1, "{peaks:?}");
            assert!((peaks[0].frequency - frequency).abs() < 0.05, "{peaks:?}");
            assert!((peaks[0].volts * SQRT_2 / 0.2 - 1.0).abs() < 0.02, "{peaks:?}");
        }
    }

    #[test]
    fn harmonics_of_a_square_wave_as_the_adc_sees_it() {
        // 25 ADC steps high, rounded
        let square = |t: f64| (12.5 * (TAU * 50.0 * t + 0.3).sin().signum() + 121.3).round() / 25.0;
        let peaks = spectrum(12800, 1e-4, square).unwrap().peaks(4);
        for (peak, harmonic) in peaks.iter().zip([1.0, 3.0, 5.0, 7.0]) {
            assert!((peak.frequency - 50.0 * harmonic).abs() < 0.1, "{peaks:?}");
            let expected = 4.0 / PI * 0.5 / harmonic / SQRT_2;
            assert!((peak.volts / expected - 1.0).abs() < 0.06, "{peak:?} {expected}");
        }
    }

    #[test]
    fn no_peaks_without_a_signal() {
        assert_eq!(spectrum(1600, 1e-4, |_| 3.0).unwrap().peaks(5), []);
        assert_eq!(spectrum(8, 1e-6, |t| t), None);
        // Pseudo-random noise (xorshift), different every time
        for seed in 1..20u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let samples: Vec<f32> = (0..12800)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    (state >> 40) as f32 / (1u64 << 24) as f32
                })
                .collect();
            let s = Spectrum::new(&mut FftPlanner::new(), &samples, 1e-4).unwrap();
            assert_eq!(s.peaks(5), []);
        }
    }

    #[test]
    fn decibels() {
        assert_eq!(decibel(1.0), 0.0);
        assert!((decibel(0.001) + 60.0).abs() < 1e-9);
        assert!(decibel(0.0).is_finite());
    }
}
