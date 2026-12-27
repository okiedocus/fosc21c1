//! Harmonics and total harmonic distortion (THD): how much a repeating signal
//! differs from a sine.

use crate::measure::Cycles;
use rustfft::num_complex::Complex;
use std::f64::consts::{SQRT_2, TAU};

/// The highest harmonic, as usual for mains voltage
pub const HIGHEST: usize = 40;
/// Below this there is hardly anything to see of the shape.
const LOWEST_USEFUL: usize = 3;
/// The Hann window needs this many to keep the harmonics apart.
const MIN_PERIODS: f64 = 4.0;
/// In cycles per sample: just below half the sample rate
const MAX_FREQUENCY: f64 = 0.48;
/// Harmonics must be this many times the typical level between them.
const ABOVE_NOISE: f64 = 4.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Harmonics {
    pub frequency: f64,
    /// Effective value of the fundamental, the sine that the signal should be
    pub fundamental: f64,
    /// From the second harmonic on, as part of the fundamental. `None` if it
    /// cannot be told from noise.
    pub levels: Vec<Option<f64>>,
    /// The smallest part of the fundamental that can be told from noise
    pub smallest: f64,
}

impl Harmonics {
    /// Samples are `dt` seconds apart. The error says why it cannot be measured.
    pub fn find(samples: &[f32], dt: f64, min_vpp: f32) -> Result<Self, &'static str> {
        // From here on the frequency is in cycles per sample.
        let mut frequency = dt * Cycles::find(samples, dt, min_vpp).ok_or("no clear repeating signal")?.frequency();
        let highest = ((MAX_FREQUENCY / frequency) as usize).min(HIGHEST);
        if highest < LOWEST_USEFUL {
            return Err("too few samples per period, choose a shorter Time/DIV");
        }
        let periods = (samples.len() as f64 * frequency).floor();
        if periods < MIN_PERIODS {
            return Err("too few periods, choose a longer Time/DIV");
        }

        // With a small error in the frequency the phase shifts from the first half to
        // the second. The high harmonics need it to be this exact.
        let half = (((periods / 2.0).floor() / frequency).round() as usize).min(samples.len() / 2);
        let first = component(&samples[..half], frequency);
        let second = component(&samples[half..2 * half], frequency);
        let turned = Complex::from_polar(1.0, -TAU * frequency * half as f64);
        frequency += (second * turned * first.conj()).arg() / (TAU * half as f64);

        // Over whole periods the other harmonics exactly cancel out.
        let periods = (samples.len() as f64 * frequency + 1e-6).floor();
        let samples = &samples[..((periods / frequency).round() as usize).min(samples.len())];
        let level = |harmonic: f64| component(samples, harmonic * frequency).norm();
        let fundamental = level(1.0);
        let between = (periods / 2.0).floor() / periods;
        let mut noise: Vec<f64> = (1..highest).map(|k| level(k as f64 + between)).collect();
        noise.sort_by(f64::total_cmp);
        let smallest = (ABOVE_NOISE * noise[noise.len() / 2] / fundamental).max(1e-6);
        Ok(Self {
            frequency: frequency / dt,
            fundamental,
            levels: (2..=highest).map(|k| Some(level(k as f64) / fundamental).filter(|&l| l >= smallest)).collect(),
            smallest,
        })
    }

    /// The harmonics together as part of the fundamental. `None` if there are none to be seen.
    pub fn thd(&self) -> Option<f64> {
        let sum: f64 = self.levels.iter().flatten().map(|l| l * l).sum();
        (sum > 0.0).then(|| sum.sqrt())
    }

    pub fn highest(&self) -> usize {
        self.levels.len() + 1
    }

    /// The largest harmonics with their number, at most `count`, in order of number
    pub fn largest(&self, count: usize) -> Vec<(usize, f64)> {
        let mut found: Vec<(usize, f64)> =
            self.levels.iter().enumerate().filter_map(|(i, l)| Some((i + 2, (*l)?))).collect();
        found.sort_by(|a, b| b.1.total_cmp(&a.1));
        found.truncate(count);
        found.sort_by_key(|f| f.0);
        found
    }
}

/// Effective value and phase of one frequency, in cycles per sample
pub fn component(samples: &[f32], frequency: f64) -> Complex<f64> {
    let n = samples.len() as f64;
    let mean = samples.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
    let turn = Complex::from_polar(1.0, -TAU * frequency);
    let window_turn = Complex::from_polar(1.0, TAU / n);
    let (mut phase, mut window) = (Complex::new(1.0, 0.0), Complex::new(1.0, 0.0));
    let mut sum = Complex::new(0.0, 0.0);
    for &v in samples {
        sum += phase * ((f64::from(v) - mean) * (0.5 - 0.5 * window.re));
        phase *= turn;
        window *= window_turn;
    }
    // The window halves the signal, and half of it is at negative frequencies.
    sum * (4.0 / (n * SQRT_2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const DT: f64 = 1e-5;

    fn find(n: usize, frequency: f64, f: impl Fn(f64) -> f64) -> Result<Harmonics, &'static str> {
        let samples: Vec<f32> = (0..n).map(|i| f(i as f64 * DT * frequency + 0.123) as f32).collect();
        Harmonics::find(&samples, DT, 0.1)
    }

    #[test]
    fn known_distortion() {
        let signal = |x: f64| {
            3.0 + 2.0 * ((TAU * x).sin() + 0.03 * (2.0 * TAU * x).sin() + 0.04 * (3.0 * TAU * x + 1.0).cos()
                + 0.01 * (40.0 * TAU * x).sin())
        };
        // From 4 periods to 256, not whole
        for frequency in [50.0, 61.7, 433.3, 1000.0, 1187.3] {
            for n in [8200, 12_800] {
                if n as f64 * DT * frequency < 4.0 {
                    continue;
                }
                let h = find(n, frequency, signal).unwrap();
                assert!((h.frequency / frequency - 1.0).abs() < 1e-5, "{frequency} {}", h.frequency);
                assert!((h.fundamental * SQRT_2 / 2.0 - 1.0).abs() < 1e-3);
                assert_eq!(h.highest(), 40);
                for (number, expected) in [(2, 0.03), (3, 0.04), (40, 0.01)] {
                    let level = h.levels[number - 2].unwrap();
                    assert!((level - expected).abs() < 5e-4, "{frequency} {n} {number}: {level}");
                }
                assert!((h.thd().unwrap() - 0.0026f64.sqrt()).abs() < 5e-4);
            }
        }
    }

    #[test]
    fn pulses_as_the_adc_sees_them() {
        for duty in [0.1, 0.25, 0.4] {
            let h = find(12_800, 97.0, |x| if x.rem_euclid(1.0) < duty { 3.24 } else { 0.0 }).unwrap();
            let level = |k: f64| ((PI * k * duty).sin() / k).abs() / (PI * duty).sin();
            for (i, found) in h.levels.iter().enumerate() {
                let expected = level(i as f64 + 2.0);
                assert!((found.unwrap_or(0.0) - expected).abs() < 0.005, "{duty} {i} {found:?} {expected}");
            }
        }
    }

    #[test]
    fn clean_sine() {
        let h = find(12_800, 101.3, |x| 2.0 * (TAU * x).sin()).unwrap();
        assert!(h.thd().is_none_or(|t| t < 1e-4), "{h:?}");
        // Rounded by the ADC, 100 steps high
        let h = find(12_800, 101.3, |x| (50.0 * (TAU * x).sin()).round() / 25.0).unwrap();
        assert!(h.thd().unwrap_or(0.0) < 0.005 && h.smallest < 0.005, "{h:?}");
    }

    #[test]
    fn says_why_not() {
        assert!(find(1000, 100.0, |_| 1.0).unwrap_err().contains("repeating"));
        assert!(find(3500, 100.0, |x| (TAU * x).sin()).unwrap_err().contains("longer"));
        assert!(find(1000, 20_000.0, |x| (TAU * x).sin()).unwrap_err().contains("shorter"));
    }

    #[test]
    fn largest_in_order_of_number() {
        let levels = vec![Some(0.01), None, Some(0.3), Some(0.2)];
        let h = Harmonics { frequency: 50.0, fundamental: 1.0, levels, smallest: 0.001 };
        assert_eq!(h.largest(2), [(4, 0.3), (5, 0.2)]);
        assert_eq!(h.highest(), 5);
    }
}
