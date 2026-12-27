//! How much the measurements vary: every screen is measured on its own.

use crate::measure::{self, Cycles, EdgeTimes};

/// Same order as in `measure_screen`
pub const NAMES: [&str; 9] = ["Avg", "RMS", "p-p", "Freq", "Period", "Duty", "Width", "Rise", "Fall"];
/// Empty: that of the channel
const UNITS: [&str; 9] = ["", "", "", "Hz", "s", "%", "s", "s", "s"];

/// Same order as `NAMES`; `None` for what a screen does not show
pub type Values = [Option<f64>; 9];

/// Unit of measurement `index`
pub fn unit(index: usize, channel_unit: &str) -> &str {
    if UNITS[index].is_empty() { channel_unit } else { UNITS[index] }
}

/// Value of measurement `index` as text
pub fn show(index: usize, value: f64, channel_unit: &str) -> String {
    match unit(index, channel_unit) {
        "%" => format!("{value:.2} %"),
        unit => measure::with_prefix(value, unit),
    }
}

/// All measurements of one channel
pub fn measure_screen(samples: &[f32], dt: f64, min_vpp: f32) -> Values {
    let extreme = |f: fn(f32, f32) -> f32| samples.iter().copied().reduce(f).map(f64::from);
    let (Some(min), Some(max)) = (extreme(f32::min), extreme(f32::max)) else {
        return [None; 9];
    };
    let average = samples.iter().copied().map(f64::from).sum::<f64>() / samples.len() as f64;
    let cycles = Cycles::find(samples, dt, min_vpp);
    let edges = EdgeTimes::find(samples, dt, min_vpp);
    // Shorter edges have no exact time, see `EdgeTimes::show`.
    let exact = |time: Option<f64>| time.filter(|&t| t >= 2.0 * dt);
    [
        Some(average),
        Some(cycles.map_or_else(|| measure::rms(samples.iter().copied()), |c| c.rms)),
        Some(max - min),
        cycles.map(|c| c.frequency()),
        cycles.map(|c| c.period),
        cycles.map(|c| 100.0 * c.duty),
        cycles.map(|c| c.pulse_width()),
        exact(edges.rise),
        exact(edges.fall),
    ]
}

/// Summary of a series of values, without keeping them
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Summary {
    pub count: u64,
    pub mean: f64,
    pub min: f64,
    pub max: f64,
    /// Sum of the squared distances to the mean
    squares: f64,
}

impl Summary {
    /// Welford's method: stays exact, also after millions of values
    fn add(&mut self, value: f64) {
        self.count += 1;
        if self.count == 1 {
            (self.min, self.max) = (value, value);
        }
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        let distance = value - self.mean;
        self.mean += distance / self.count as f64;
        self.squares += distance * (value - self.mean);
    }

    /// Standard deviation; `None` with fewer than two values
    pub fn spread(&self) -> Option<f64> {
        (self.count > 1).then(|| (self.squares / (self.count - 1) as f64).sqrt())
    }
}

/// Of both channels
#[derive(Default)]
pub struct Statistics {
    pub channels: [[Summary; 9]; 2],
    pub screens: u64,
}

impl Statistics {
    pub fn add_screen(&mut self, values: [Values; 2]) {
        self.screens += 1;
        for (summaries, values) in self.channels.iter_mut().zip(values) {
            for (summary, value) in summaries.iter_mut().zip(values) {
                if let Some(value) = value {
                    summary.add(value);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    #[test]
    fn known_values() {
        let mut s = Summary::default();
        assert_eq!(s.spread(), None);
        for v in [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0] {
            s.add(1e6 + v);
        }
        assert_eq!((s.count, s.min, s.max, s.mean), (8, 1_000_002.0, 1_000_009.0, 1_000_005.0));
        assert!((s.spread().unwrap() - (32.0f64 / 7.0).sqrt()).abs() < 1e-9);

        let mut negative = Summary::default();
        negative.add(-3.0);
        assert_eq!((negative.min, negative.max), (-3.0, -3.0));
    }

    #[test]
    fn a_changing_frequency_gives_a_spread() {
        let mut statistics = Statistics::default();
        let flat = [1.5f32; 1000];
        for frequency in [49.0, 50.0, 51.0] {
            let sine: Vec<f32> =
                (0..1000).map(|i| (TAU * frequency * f64::from(i) * 1e-4).sin() as f32).collect();
            statistics.add_screen([&sine[..], &flat].map(|s| measure_screen(s, 1e-4, 0.1)));
        }
        let of = |ch: usize, name: &str| {
            statistics.channels[ch][NAMES.iter().position(|n| *n == name).unwrap()]
        };
        let f = of(0, "Freq");
        assert_eq!((statistics.screens, f.count), (3, 3));
        assert!((f.mean - 50.0).abs() < 0.01 && (f.spread().unwrap() - 1.0).abs() < 0.01, "{f:?}");
        assert!((f.min - 49.0).abs() < 0.01 && (f.max - 51.0).abs() < 0.01, "{f:?}");
        assert!((of(0, "Duty").mean - 50.0).abs() < 0.5);
        assert!((of(0, "p-p").mean - 2.0).abs() < 0.001);

        // A constant voltage has no frequency or edges.
        assert_eq!((of(1, "Avg").mean, of(1, "Avg").spread()), (1.5, Some(0.0)));
        assert_eq!((of(1, "Freq").count, of(1, "Rise").count), (0, 0));
    }

    #[test]
    fn edges_between_two_samples_do_not_count() {
        let mut statistics = Statistics::default();
        let square: Vec<f32> = (0..1000).map(|i| if i % 100 < 25 { 3.3 } else { 0.0 }).collect();
        statistics.add_screen([&square[..], &[]].map(|s| measure_screen(s, 1e-6, 0.1)));
        let [avg, _, _, freq, _, duty, _, rise, fall] = statistics.channels[0];
        assert!((avg.mean - 0.825).abs() < 1e-6 && (duty.mean - 25.0).abs() < 0.1);
        assert!((freq.mean - 1e4).abs() < 1.0);
        assert_eq!((rise.count, fall.count), (0, 0));
        assert_eq!(statistics.channels[1], [Summary::default(); 9]);
    }

    #[test]
    fn text() {
        assert_eq!(show(5, 25.004, "V"), "25.00 %");
        assert_eq!(show(3, 1000.0, "V"), "1.000 kHz");
        assert_eq!(show(2, 0.5, "A"), "500.0 mA");
    }
}
