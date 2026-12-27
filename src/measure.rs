//! Measurements on a recorded signal.

use crate::trigger::{Edge, Kind, Trigger};

/// Periods may differ this much from the average; otherwise the signal is
/// noise or not periodic, and a frequency would be meaningless.
const MAX_DEVIATION: f64 = 0.2;

/// A repeating signal, averaged over all whole periods in the recording.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cycles {
    /// Seconds
    pub period: f64,
    /// Part of the time above the middle between minimum and maximum, 0 to 1
    pub duty: f64,
    /// Effective value, including the DC part
    pub rms: f64,
}

impl Cycles {
    /// Samples are `dt` seconds apart. `None` without a clear repeating signal
    /// of at least `min_vpp`.
    pub fn find(samples: &[f32], dt: f64, min_vpp: f32) -> Option<Self> {
        let max = samples.iter().copied().reduce(f32::max)?;
        let min = samples.iter().copied().reduce(f32::min)?;
        if max - min < min_vpp {
            return None;
        }
        let level = (max + min) / 2.0;
        let middle = Trigger { kind: Kind::Edge, level, hysteresis: 0.2 * (max - min), edge: Edge::Rising };
        let crossings: Vec<f64> = middle.crossings(samples).collect();
        let periods = crossings.len().checked_sub(1).filter(|&n| n > 0)?;
        let (first, last) = (crossings[0], crossings[periods]);
        let average = (last - first) / periods as f64;
        let regular = crossings
            .windows(2)
            .all(|w| ((w[1] - w[0]) / average - 1.0).abs() <= MAX_DEVIATION);
        if !regular {
            return None;
        }

        // From a rising crossing to a rising crossing: the signal is below the
        // level just before both, so whole steps between samples can be added.
        let above: f64 = samples[first.floor() as usize..=last.floor() as usize]
            .windows(2)
            .map(|w| part_above(w[0] - level, w[1] - level))
            .sum();
        Some(Self {
            period: average * dt,
            duty: above / (last - first),
            rms: rms(samples[first.ceil() as usize..last.ceil() as usize].iter().copied()),
        })
    }

    pub fn frequency(&self) -> f64 {
        1.0 / self.period
    }

    /// Average time above the middle level, in seconds.
    pub fn pulse_width(&self) -> f64 {
        self.duty * self.period
    }
}

/// Which part of the straight line from `a` to `b` is above zero.
fn part_above(a: f32, b: f32) -> f64 {
    match (a >= 0.0, b >= 0.0) {
        (true, true) => 1.0,
        (false, false) => 0.0,
        (true, false) => f64::from(a / (a - b)),
        (false, true) => f64::from(b / (b - a)),
    }
}

/// Effective value, including the DC part. Zero without samples.
pub fn rms(samples: impl ExactSizeIterator<Item = f32>) -> f64 {
    let count = samples.len().max(1) as f64;
    // Not sum(): that gives -0 without samples.
    (samples.fold(0.0, |sum, v| sum + f64::from(v).powi(2)) / count).sqrt()
}

/// Average time that the edges take from 10 % to 90 %, in seconds
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EdgeTimes {
    pub rise: Option<f64>,
    pub fall: Option<f64>,
}

impl EdgeTimes {
    /// Samples are `dt` seconds apart. Looks at whole edges only; the signal
    /// need not repeat.
    pub fn find(samples: &[f32], dt: f64, min_vpp: f32) -> Self {
        let Some((low, high)) = levels(samples).filter(|(low, high)| high - low >= min_vpp) else {
            return Self::default();
        };
        let step = 0.1 * (high - low);
        let falling = samples.iter().map(|v| -v);
        Self {
            rise: rise_time(samples.iter().copied(), low + step, high - step).map(|t| t * dt),
            fall: rise_time(falling, step - high, -low - step).map(|t| t * dt),
        }
    }

    /// An edge between two samples can have any shape, so shorter times only
    /// have an upper limit.
    pub fn show(time: f64, dt: f64) -> String {
        let limit = 2.0 * dt;
        if time < limit {
            format!("< {}", short(limit, "s"))
        } else {
            with_prefix(time, "s")
        }
    }
}

/// The levels where the signal stays longest, so that overshoot does not count.
/// Without such a level, as in a triangle, the lowest and highest value.
fn levels(samples: &[f32]) -> Option<(f32, f32)> {
    const BINS: usize = 50;
    /// Part of the samples that makes a level. The top of a sine has 9 %, any
    /// part of a triangle 2 %.
    const MIN_SHARE: f32 = 0.05;

    let max = samples.iter().copied().reduce(f32::max)?;
    let min = samples.iter().copied().reduce(f32::min)?;
    if max <= min {
        return None;
    }
    let mut bins = [(0usize, 0f32); BINS];
    for v in samples {
        let bin = ((v - min) / (max - min) * BINS as f32) as usize;
        let (count, sum) = &mut bins[bin.min(BINS - 1)];
        *count += 1;
        *sum += v;
    }
    let level = |bins: &[(usize, f32)], otherwise: f32| {
        let &(count, sum) = bins.iter().max_by_key(|b| b.0).expect("has bins");
        if count as f32 >= MIN_SHARE * samples.len() as f32 { sum / count as f32 } else { otherwise }
    };
    Some((level(&bins[..BINS * 2 / 5], min), level(&bins[BINS * 3 / 5..], max)))
}

/// Average time from `low` to `high` in samples, for edges that start below
/// `low`.
fn rise_time(samples: impl Iterator<Item = f32>, low: f32, high: f32) -> Option<f64> {
    let (mut total, mut count) = (0.0, 0);
    let mut start = None; // last time that the signal rose through `low`
    let mut previous: Option<f32> = None;
    for (i, v) in samples.enumerate() {
        if let Some(p) = previous {
            let crossing = |level: f32| i as f64 - 1.0 + f64::from((level - p) / (v - p));
            if v < low {
                start = None;
            } else if p < low {
                start = Some(crossing(low));
            }
            if v >= high && let Some(start) = start.take() {
                total += crossing(high) - start;
                count += 1;
            }
        }
        previous = Some(v);
    }
    (count > 0).then(|| total / f64::from(count))
}

/// Measurements on the math channel
#[derive(Debug, Clone, Copy)]
pub struct Summary {
    pub average: f32,
    pub rms: f64,
    pub vpp: f32,
}

impl Summary {
    /// The average is that of the newest screen. So is the RMS value, unless
    /// there are whole periods. `None` without samples.
    pub fn new(samples: &[f32], screen: usize, dt: f64, min_vpp: f32) -> Option<Self> {
        let max = samples.iter().copied().reduce(f32::max)?;
        let min = samples.iter().copied().reduce(f32::min)?;
        let newest = &samples[samples.len().saturating_sub(screen)..];
        Some(Self {
            average: newest.iter().sum::<f32>() / newest.len() as f32,
            rms: Cycles::find(samples, dt, min_vpp)
                .map_or_else(|| rms(newest.iter().copied()), |c| c.rms),
            vpp: max - min,
        })
    }
}

/// (CH1, CH2) at a position between two samples. `None` outside the recording.
pub fn volts_at(samples: &[(f32, f32)], position: f64) -> Option<[f32; 2]> {
    let (before, after, fraction) = between(samples.len(), position)?;
    let (a, b) = (samples[before], samples[after]);
    Some([a.0 + (b.0 - a.0) * fraction, a.1 + (b.1 - a.1) * fraction])
}

/// The same for one series of values
pub fn value_at(values: &[f32], position: f64) -> Option<f32> {
    let (before, after, fraction) = between(values.len(), position)?;
    Some(values[before] + (values[after] - values[before]) * fraction)
}

/// The two samples around a position and how far it is from the first to the second
fn between(len: usize, position: f64) -> Option<(usize, usize, f32)> {
    let last = len.checked_sub(1)?;
    if !(0.0..=last as f64).contains(&position) {
        return None;
    }
    let before = position.floor() as usize;
    Some((before, (before + 1).min(last), position.fract() as f32))
}

/// Long times as `1h 02m 03s`; `None` for other values.
fn long_time(value: f64, unit: &str) -> Option<String> {
    if unit != "s" || value.abs() < 100.0 {
        return None;
    }
    let sign = if value < 0.0 { "-" } else { "" };
    let total = value.abs().round() as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    Some(if h > 0 { format!("{sign}{h}h {m:02}m {s:02}s") } else { format!("{sign}{m}m {s:02}s") })
}

/// Reads a time such as `20 µs`, `1.5ms` or `0,3 s`; without unit it is seconds.
pub fn parse_time(text: &str) -> Option<f64> {
    parse(text, "s")
}

/// Reads a frequency such as `50 Hz`, `1.5kHz` or `20k`.
pub fn parse_frequency(text: &str) -> Option<f64> {
    parse(text, "Hz")
}

fn parse(text: &str, unit: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".");
    let number = text.trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.');
    let prefix = text[number.len()..].trim();
    let factor = match prefix.strip_suffix(unit).unwrap_or(prefix) {
        "" => 1.0,
        "m" => 1e-3,
        "u" | "µ" | "μ" => 1e-6,
        "k" => 1e3,
        "M" => 1e6,
        _ => return None,
    };
    number.parse::<f64>().ok().map(|n| n * factor)
}

/// Value with an SI prefix, for example `50.02 Hz` or `19.99 ms`.
pub fn with_prefix(value: f64, unit: &str) -> String {
    if let Some(text) = long_time(value, unit) {
        return text;
    }
    if !takes_prefix(unit) {
        let decimals = if value.abs() >= 100.0 { 1 } else if value.abs() >= 10.0 { 2 } else { 3 };
        return format!("{value:.decimals$} {unit}");
    }
    let (factor, prefix) = prefix(value);
    let scaled = value * factor;
    let decimals = match scaled.abs() {
        v if v >= 100.0 => 1,
        v if v >= 10.0 => 2,
        _ => 3,
    };
    format!("{scaled:.decimals$} {prefix}{unit}")
}

/// Nobody writes m°C.
fn takes_prefix(unit: &str) -> bool {
    !unit.contains(['°', '%'])
}

fn prefix(value: f64) -> (f64, &'static str) {
    match value.abs() {
        v if v >= 1e6 => (1e-6, "M"),
        v if v >= 1e3 => (1e-3, "k"),
        v if v >= 1.0 || v == 0.0 => (1.0, ""),
        v if v >= 1e-3 => (1e3, "m"),
        _ => (1e6, "µ"),
    }
}

/// For an axis with steps that can be much smaller than the values, up to `largest`
pub fn with_step(value: f64, step: f64, largest: f64, unit: &str) -> String {
    let (factor, prefix) = if takes_prefix(unit) { prefix(largest) } else { (1.0, "") };
    let decimals = (-(step * factor).log10() - 1e-6).ceil().clamp(0.0, 9.0) as usize;
    // Rounding errors around zero would otherwise show as `-0`.
    let value = if value.abs() < step / 1000.0 { 0.0 } else { value };
    format!("{:.decimals$} {prefix}{unit}", value * factor)
}

/// Like `with_prefix` but without trailing zeros, for round numbers on an axis.
pub fn short(value: f64, unit: &str) -> String {
    if let Some(text) = long_time(value, unit) {
        let text = text.strip_suffix(" 00s").unwrap_or(&text);
        return text.strip_suffix(" 00m").unwrap_or(text).into();
    }
    // Rounding errors around zero would otherwise show as `-0 µV`.
    let value = if value.abs() < 1e-9 { 0.0 } else { value };
    let text = with_prefix(value, unit);
    let (number, unit) = text.split_once(' ').unwrap_or((&text, ""));
    format!("{} {unit}", number.trim_end_matches('0').trim_end_matches('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_steps_on_an_axis() {
        assert_eq!(with_step(1000.2, 0.1, 1001.0, "Hz"), "1.0002 kHz");
        assert_eq!(with_step(50.0, 1.0, 52.0, "Hz"), "50 Hz");
        assert_eq!(with_step(0.0205, 0.0001, 0.03, "V"), "20.5 mV");
        assert_eq!(with_step(-1e-17, 0.5, 2.0, "V"), "0.0 V");
        assert_eq!(with_step(0.05, 0.01, 0.1, "°C"), "0.05 °C");
        assert_eq!(with_step(300.0, 100.0, 500.0, "A"), "300 A");
    }

    #[test]
    fn reads_times() {
        for (text, seconds) in [("20 µs", 20e-6), ("1.5ms", 1.5e-3), (" 0,3 s ", 0.3), ("2", 2.0), ("5us", 5e-6)] {
            assert!((parse_time(text).unwrap() - seconds).abs() < 1e-12, "{text}");
        }
        for text in ["", "ms", "5 V", "1.2.3 ms"] {
            assert_eq!(parse_time(text), None, "{text}");
        }
        for (text, hertz) in [("50", 50.0), ("1,5 kHz", 1500.0), ("20k", 20e3), ("100 mHz", 0.1)] {
            assert!((parse_frequency(text).unwrap() - hertz).abs() < 1e-9, "{text}");
        }
        assert_eq!(parse_frequency("5 ms"), None);
        for seconds in [20e-6, 1.5e-3, 0.3, 2.0] {
            assert!((parse_time(&short(seconds, "s")).unwrap() - seconds).abs() < 1e-9);
        }
    }
    use std::f64::consts::TAU;

    fn frequency(samples: &[f32], dt: f64, min_vpp: f32) -> Option<f64> {
        Cycles::find(samples, dt, min_vpp).map(|c| c.frequency())
    }

    /// Rounded to whole steps, as the ADC does.
    fn signal(len: usize, f: impl Fn(f64) -> f64) -> Vec<f32> {
        (0..len).map(|i| f(i as f64).round() as f32).collect()
    }

    #[test]
    fn sine_at_any_phase_and_period() {
        for period in [8.0, 33.3, 100.0, 777.7] {
            for phase in 0..20 {
                let s = signal(3200, |i| 50.0 * (TAU * (i / period + phase as f64 / 20.0)).sin());
                let f = frequency(&s, 1e-4, 8.0).unwrap();
                let expected = 1.0 / (period * 1e-4);
                assert!((f / expected - 1.0).abs() < 0.005, "{f} instead of {expected}");
            }
        }
    }

    #[test]
    fn pulses_and_double_peaks_count_once_per_period() {
        let pulse = signal(3200, |i| if i % 200.0 < 20.0 { 80.0 } else { 0.0 });
        assert!((frequency(&pulse, 1e-3, 8.0).unwrap() - 5.0).abs() < 0.01);
        // Like mains hum: a second, smaller peak in every period.
        let hum = signal(3200, |i| {
            let x = TAU * i / 200.0;
            30.0 * x.sin() + 12.0 * (3.0 * x).sin()
        });
        assert!((frequency(&hum, 1e-4, 8.0).unwrap() - 50.0).abs() < 0.1);
    }

    #[test]
    fn duty_cycle_and_pulse_width() {
        for duty in [0.05, 0.25, 0.5, 0.9] {
            for period in [50.0, 200.0, 333.3] {
                let s = signal(3200, |i| if (i + 7.0) % period < duty * period { 80.0 } else { 0.0 });
                let c = Cycles::find(&s, 1e-3, 8.0).unwrap();
                assert!((c.duty - duty).abs() < 0.5 / period + 0.002, "{} instead of {duty}", c.duty);
                assert!((c.pulse_width() - c.duty * c.period).abs() < 1e-12);
                assert!((c.rms - 80.0 * duty.sqrt()).abs() < 2.0, "{duty} {}", c.rms);
            }
        }
    }

    #[test]
    fn rms_does_not_depend_on_where_the_recording_starts() {
        for phase in 0..20 {
            // 2.7 periods; amplitude 100 on 30 DC
            let s = signal(1600, |i| 30.0 + 100.0 * (TAU * (i / 600.0 + phase as f64 / 20.0)).sin());
            let c = Cycles::find(&s, 1e-3, 8.0).unwrap();
            let expected = (30.0f64.powi(2) + 100.0f64.powi(2) / 2.0).sqrt();
            assert!((c.rms / expected - 1.0).abs() < 0.005, "{} instead of {expected}", c.rms);
            assert!((c.duty - 0.5).abs() < 0.01, "{}", c.duty);
        }
        assert_eq!(rms([-3.0f32; 10].into_iter()), 3.0);
        assert_eq!(with_prefix(rms([].into_iter()), "V"), "0.000 V");
    }

    #[test]
    fn nothing_without_a_clear_repeating_signal() {
        assert_eq!(frequency(&[], 1e-3, 8.0), None);
        assert_eq!(frequency(&[3.0; 1000], 1e-3, 8.0), None);
        // Too small
        let small = signal(1000, |i| 2.0 * (TAU * i / 50.0).sin());
        assert_eq!(frequency(&small, 1e-3, 8.0), None);
        // Less than one period between crossings
        let slow = signal(1000, |i| 50.0 * (TAU * i / 1500.0).sin());
        assert_eq!(frequency(&slow, 1e-3, 8.0), None);
        // Irregular pulses
        let irregular = signal(1000, |i| if [100., 150., 500., 900.].contains(&i) { 50.0 } else { 0.0 });
        assert_eq!(frequency(&irregular, 1e-3, 8.0), None);
    }

    /// Trapezoid of 100 high with a period of 100 samples: up in `rise`, down in `fall`
    fn trapezoid(rise: f64, fall: f64) -> Vec<f32> {
        signal(1000, |i| {
            let t = (i + 0.3) % 100.0;
            100.0 * ((t / rise).min(1.0) - ((t - 50.0) / fall).clamp(0.0, 1.0))
        })
    }

    #[test]
    fn edges_from_10_to_90_percent() {
        let times = EdgeTimes::find(&trapezoid(20.0, 10.0), 1e-3, 0.1);
        assert!((times.rise.unwrap() - 0.016).abs() < 1e-4, "{times:?}");
        assert!((times.fall.unwrap() - 0.008).abs() < 1e-4, "{times:?}");

        let sine = EdgeTimes::find(&signal(1000, |i| 100.0 * (TAU * i / 200.0).sin()), 1.0, 0.1);
        let expected = 200.0 * 2.0 * 0.8f64.asin() / TAU;
        assert!((sine.rise.unwrap() / expected - 1.0).abs() < 0.02, "{sine:?} {expected}");
        assert!((sine.fall.unwrap() / expected - 1.0).abs() < 0.02, "{sine:?} {expected}");

        // Without a level that lasts: from the lowest to the highest value, here 1 and 99
        let triangle = EdgeTimes::find(&trapezoid(50.0, 50.0), 1.0, 0.1);
        assert!((triangle.rise.unwrap() - 39.2).abs() < 0.01, "{triangle:?}");
    }

    #[test]
    fn overshoot_does_not_count_for_edges() {
        let mut samples = trapezoid(20.0, 20.0);
        for v in samples.iter_mut().skip(20).step_by(100) {
            *v = 140.0;
        }
        let times = EdgeTimes::find(&samples, 1.0, 0.1);
        assert!((times.rise.unwrap() - 16.0).abs() < 0.2, "{times:?}");
        assert!((times.fall.unwrap() - 16.0).abs() < 0.2, "{times:?}");
    }

    #[test]
    fn only_whole_and_clear_edges() {
        let rising = signal(100, |i| 100.0 * ((i - 40.0) / 20.0).clamp(0.0, 1.0));
        let times = EdgeTimes::find(&rising, 1.0, 0.1);
        assert!((times.rise.unwrap() - 16.0).abs() < 0.1 && times.fall.is_none(), "{times:?}");
        assert_eq!(EdgeTimes::find(&rising, 1.0, 200.0), EdgeTimes::default());
        assert_eq!(EdgeTimes::find(&[1.0; 50], 1.0, 0.0), EdgeTimes::default());
        assert_eq!(EdgeTimes::find(&[], 1.0, 0.0), EdgeTimes::default());

        // Between two samples
        let square = EdgeTimes::find(&trapezoid(0.1, 0.1), 40e-6, 0.1);
        assert_eq!(EdgeTimes::show(square.rise.unwrap(), 40e-6), "< 80 µs");
        assert_eq!(EdgeTimes::show(0.0059, 40e-6), "5.900 ms");
    }

    #[test]
    fn volts_between_samples() {
        let samples = [(0.0, 4.0), (1.0, 2.0), (3.0, 2.0)];
        assert_eq!(volts_at(&samples, 0.5), Some([0.5, 3.0]));
        assert_eq!(volts_at(&samples, 2.0), Some([3.0, 2.0]));
        assert_eq!(volts_at(&samples, 2.1), None);
        assert_eq!(volts_at(&samples, -0.1), None);
        assert_eq!(volts_at(&[], 0.0), None);
    }

    #[test]
    fn short_numbers() {
        assert_eq!(short(0.0, "V"), "0 V");
        assert_eq!(short(0.5, "°C"), "0.5 °C");
        assert_eq!(with_prefix(21.345, "°C"), "21.34 °C");
        assert_eq!(with_prefix(-1200.0, "°C"), "-1200.0 °C");
        assert_eq!(short(-1e-17, "V"), "0 V");
        assert_eq!(short(f64::from(0.02_f32), "V"), "20 mV");
        assert_eq!(short(-1.5, "V"), "-1.5 V");
        assert_eq!(short(100.0, "V"), "100 V");
        assert_eq!(short(0.0005, "s"), "500 µs");
        assert_eq!(short(96.0, "s"), "96 s");
        assert_eq!(short(200.0, "s"), "3m 20s");
        assert_eq!(short(5400.0, "s"), "1h 30m");
        assert_eq!(short(-172_800.0, "s"), "-48h");
    }

    #[test]
    fn prefixes() {
        assert_eq!(with_prefix(50.021, "Hz"), "50.02 Hz");
        assert_eq!(with_prefix(12_345.0, "Hz"), "12.35 kHz");
        assert_eq!(with_prefix(12_345.4, "s"), "3h 25m 45s");
        assert_eq!(with_prefix(0.01999, "s"), "19.99 ms");
        assert_eq!(with_prefix(0.000_004, "s"), "4.000 µs");
    }
}
