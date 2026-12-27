//! Bode plot: how a circuit passes on every frequency, from CH1 (its input) to
//! CH2 (its output).
//!
//! The source gives a square wave. Of both channels only the sine at the
//! frequency itself is used, so the shape does not matter.

use crate::generator::RANGE;
use crate::harmonics::component;
use crate::measure;
use crate::protocol::COUNTS_PER_DIV;
use rustfft::num_complex::Complex;
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use std::time::{Duration, Instant};

/// The Hann window needs this many periods.
const MIN_PERIODS: f64 = 4.0;
/// Separate pieces of signal per frequency; their differences show the noise.
const PIECES: usize = 8;
/// At fast timebases the recordings are short.
const RECORDINGS: usize = 40;
/// Shortest piece of a continuous stream, in seconds
const MIN_PIECE: f64 = 0.02;
/// After another frequency: for the scope, and at least some periods for the circuit
const SETTLE: Duration = Duration::from_millis(200);
const SETTLE_PERIODS: f64 = 4.0;
const TIMEOUT: Duration = Duration::from_secs(12);
/// A point must be this many times its uncertainty.
const ABOVE_NOISE: f64 = 4.0;
/// Smallest effective value of CH1 in volts
const MIN_INPUT: f64 = 0.01;

/// Smallest effective value of CH2 in ADC steps. By averaging, less than one step can be
/// measured, but not without end.
const MIN_OUTPUT_STEPS: f64 = 0.05;

/// Highest frequency in Hz and index in `TIME_PER_DIV`: at least 40 samples and
/// 4 periods per recording, as far as the scope can.
const TIMEBASES: [(f64, usize); 5] = [(2e3, 13), (4e3, 10), (8e3, 9), (14e3, 8), (f64::INFINITY, 6)];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    /// Serial port of the source
    pub port: String,
    pub from: u32,
    pub to: u32,
    pub per_decade: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self { port: String::new(), from: 20, to: 50_000, per_decade: 10 }
    }
}

impl Options {
    pub fn is_usable(&self) -> bool {
        self.from >= RANGE.0 && self.from < self.to && self.to <= RANGE.1 && (1..=50).contains(&self.per_decade)
    }

    fn frequencies(&self) -> Vec<u32> {
        let (from, to) = (f64::from(self.from), f64::from(self.to));
        let steps = ((to / from).log10() * f64::from(self.per_decade)).ceil().max(1.0) as usize;
        let mut all: Vec<u32> =
            (0..=steps).map(|i| (from * (to / from).powf(i as f64 / steps as f64)).round() as u32).collect();
        all.dedup();
        all
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub frequency: f64,
    /// CH2 divided by CH1
    pub gain: f64,
    /// Degrees, continuing from the previous point instead of jumping by 360
    pub phase: f64,
}

pub fn decibel(gain: f64) -> f64 {
    let exact = 20.0 * gain.max(1e-9).log10();
    // Otherwise it can be shown as -0.00.
    if exact.abs() < 0.005 { 0.0 } else { exact }
}

/// What the app must do next
#[derive(Debug, PartialEq)]
pub enum Step {
    Wait,
    /// Set the source and the timebase, then call `started`.
    Set { hz: u32, timebase: usize },
    Done,
    Failed(String),
}

enum State {
    Next,
    /// Waiting for the source since
    Source(Instant),
    /// Not using samples until the second moment; since the first
    Settling(Instant, Instant),
    Collecting(Instant),
}

/// A measurement, from the first frequency to the last
pub struct Sweep {
    frequencies: Vec<u32>,
    /// Volts
    min_output: f64,
    index: usize,
    state: State,
    /// As the source reported it
    frequency: f64,
    /// CH1 and CH2 of a continuous stream, not yet used
    waiting: [Vec<f32>; 2],
    pieces: Vec<[Complex<f64>; 2]>,
    wanted: usize,
    out_of_range: [bool; 2],
    pub points: Vec<Point>,
    /// Frequencies without a point
    pub too_small: usize,
    pub skipped_out_of_range: [usize; 2],
}

impl Sweep {
    /// `volts_per_div` is that of CH2, with the probe.
    pub fn new(options: &Options, volts_per_div: f32) -> Self {
        Self {
            min_output: MIN_OUTPUT_STEPS * f64::from(volts_per_div / COUNTS_PER_DIV),
            frequencies: options.frequencies(),
            index: 0,
            state: State::Next,
            frequency: 0.0,
            waiting: Default::default(),
            pieces: Vec::new(),
            wanted: PIECES,
            out_of_range: [false; 2],
            points: Vec::new(),
            too_small: 0,
            skipped_out_of_range: [0; 2],
        }
    }

    /// Frequencies done, and all
    pub fn progress(&self) -> (usize, usize) {
        (self.index, self.frequencies.len())
    }

    pub fn timebase(&self) -> Option<usize> {
        let hz = f64::from(*self.frequencies.get(self.index)?);
        TIMEBASES.iter().find(|t| hz <= t.0).map(|t| t.1)
    }

    pub fn step(&mut self, now: Instant) -> Step {
        let since = match self.state {
            State::Next => {
                let (Some(&hz), Some(timebase)) = (self.frequencies.get(self.index), self.timebase()) else {
                    return Step::Done;
                };
                self.state = State::Source(now);
                return Step::Set { hz, timebase };
            }
            State::Collecting(_) if self.pieces.len() >= self.wanted => {
                self.finish_point();
                self.index += 1;
                self.state = State::Next;
                return self.step(now);
            }
            State::Source(since) => return if now - since > TIMEOUT { Step::Failed("no answer from the source".into()) } else { Step::Wait },
            State::Settling(since, _) | State::Collecting(since) => since,
        };
        if now - since > TIMEOUT { Step::Failed("no samples from the scope".into()) } else { Step::Wait }
    }

    /// The source gives this frequency from now on.
    pub fn started(&mut self, frequency: f64, now: Instant) {
        if matches!(self.state, State::Source(_)) {
            self.frequency = frequency;
            let settle = SETTLE.max(Duration::from_secs_f64(SETTLE_PERIODS / frequency));
            self.state = State::Settling(now, now + settle);
            self.pieces.clear();
            self.out_of_range = [false; 2];
            self.interrupt();
        }
    }

    /// Samples are missing here, or have another scale from here on.
    pub fn interrupt(&mut self) {
        self.waiting.iter_mut().for_each(Vec::clear);
    }

    /// Volts of both channels, `dt` seconds apart, measured at the timebase of `step`
    pub fn add(&mut self, samples: impl Iterator<Item = [f32; 2]>, out_of_range: [bool; 2], dt: f64, burst: bool, now: Instant) {
        match self.state {
            // Samples that are on their way can be older than this.
            State::Settling(_, until) if now >= until => {
                self.state = State::Collecting(now);
                return;
            }
            State::Collecting(_) => {}
            _ => return,
        }
        for (known, new) in self.out_of_range.iter_mut().zip(out_of_range) {
            *known |= new;
        }
        if burst {
            self.interrupt();
        }
        for pair in samples {
            self.waiting[0].push(pair[0]);
            self.waiting[1].push(pair[1]);
        }
        let per_period = 1.0 / (self.frequency * dt);
        let available = self.waiting[0].len() as f64 / per_period;
        let periods = if burst { available.floor() } else { (MIN_PIECE * self.frequency).ceil().max(MIN_PERIODS) };
        self.wanted = if burst { RECORDINGS } else { PIECES };
        let len = (periods * per_period).round() as usize;
        while periods >= MIN_PERIODS && self.waiting[0].len() >= len {
            self.pieces.push([0, 1].map(|ch| component(&self.waiting[ch][..len], self.frequency * dt)));
            self.waiting.iter_mut().for_each(|w| drop(w.drain(..len)));
            if burst {
                break;
            }
        }
    }

    fn finish_point(&mut self) {
        if self.out_of_range != [false; 2] {
            for ch in 0..2 {
                self.skipped_out_of_range[ch] += usize::from(self.out_of_range[ch]);
            }
            return;
        }
        let Some((ratio, error)) = ratio(&self.pieces, self.min_output) else {
            self.too_small += 1;
            return;
        };
        if ratio.norm() < ABOVE_NOISE * error {
            self.too_small += 1;
            return;
        }
        let mut phase = ratio.arg().to_degrees();
        if let Some(last) = self.points.last() {
            phase += 360.0 * ((last.phase - phase) / 360.0).round();
        }
        self.points.push(Point { frequency: self.frequency, gain: ratio.norm(), phase });
    }
}

/// CH2 divided by CH1 with its uncertainty, over all pieces together. The unwanted parts
/// of the square wave that end up at this frequency differ per piece, so they average out.
fn ratio(pieces: &[[Complex<f64>; 2]], min_output: f64) -> Option<(Complex<f64>, f64)> {
    let count = pieces.len() as f64;
    let power: f64 = pieces.iter().map(|p| p[0].norm_sqr()).sum();
    if pieces.len() < 2 || (power / count).sqrt() < MIN_INPUT {
        return None;
    }
    let ratio = pieces.iter().map(|p| p[1] * p[0].conj()).sum::<Complex<f64>>() / power;
    if ratio.norm() * (power / count).sqrt() < min_output {
        return None;
    }
    let rest: f64 = pieces.iter().map(|p| (p[1] - ratio * p[0]).norm_sqr()).sum();
    Some((ratio, (rest / power / (count - 1.0)).sqrt()))
}

/// Where the gain is 3 dB below the highest, for example of a filter
pub fn cutoffs(points: &[Point]) -> Vec<f64> {
    let highest = points.iter().map(|p| p.gain).fold(0.0, f64::max);
    let level = decibel(highest) - 20.0 * 2f64.sqrt().log10();
    points
        .windows(2)
        .filter_map(|w| {
            let [a, b] = [w[0], w[1]].map(|p| decibel(p.gain) - level);
            let part = a / (a - b);
            ((a >= 0.0) != (b >= 0.0)).then(|| w[0].frequency * (w[1].frequency / w[0].frequency).powf(part))
        })
        .collect()
}

pub fn to_csv(points: &[Point], decimal_comma: bool) -> String {
    let separator = if decimal_comma { ';' } else { ',' };
    let mut csv = format!("Frequency (Hz){separator}Gain (dB){separator}Phase (°)\n");
    for p in points {
        let mut line = format!("{:.3}\t{:.3}\t{:.2}", p.frequency, decibel(p.gain), p.phase);
        if decimal_comma {
            line = line.replace('.', ",");
        }
        let _ = writeln!(csv, "{}", line.replace('\t', &separator.to_string()));
    }
    csv
}

/// One of the two graphs. The frequency axis is logarithmic.
pub fn graph(ui: &mut egui::Ui, name: &str, unit: &'static str, points: &[[f64; 2]], range: (f64, f64), step: f64, color: egui::Color32) {
    use egui_plot::{GridMark, Line, Plot, PlotBounds, PlotPoints, Points};
    let hover: Vec<[f64; 2]> = points.to_vec();
    let values = || points.iter().map(|p| p[1]);
    let bottom = (values().fold(f64::INFINITY, f64::min).min(0.0) / step - 0.2).floor() * step;
    let top = (values().fold(f64::NEG_INFINITY, f64::max).max(0.0) / step + 0.2).ceil() * step;
    let title = name.to_string();
    Plot::new(name)
        .height(ui.available_height())
        .width(ui.available_width() - 10.0)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .y_axis_min_width(60.0)
        .x_grid_spacer(|input| {
            let decades = input.bounds.0.floor() as i32..=input.bounds.1.ceil() as i32;
            decades
                .flat_map(|d| (1..10).map(move |i| (d, i)))
                .map(|(d, i)| GridMark {
                    value: f64::from(d) + f64::from(i).log10(),
                    step_size: if i == 1 { 1.0 } else { 0.1 },
                })
                // Labels outside would run into those of the other graph.
                .filter(|m| (input.bounds.0..=input.bounds.1).contains(&m.value))
                .collect()
        })
        .x_axis_formatter(|mark, _| if mark.step_size < 1.0 { String::new() } else { measure::short(10f64.powf(mark.value), "Hz") })
        .y_grid_spacer(egui_plot::uniform_grid_spacer(move |_| [step, 2.0 * step, 4.0 * step]))
        .y_axis_formatter(move |mark, _| format!("{:.0} {unit}", mark.value))
        .label_formatter(move |_, at| {
            let nearest = hover.iter().min_by(|a, b| (a[0] - at.x).abs().total_cmp(&(b[0] - at.x).abs()));
            nearest.map_or_else(String::new, |p| {
                format!("{title}\n{}\n{:.2} {unit}", measure::with_prefix(10f64.powf(p[0]), "Hz"), p[1])
            })
        })
        .show(ui, |plot_ui| {
            plot_ui.set_plot_bounds(PlotBounds::from_min_max([range.0.log10(), bottom], [range.1.log10(), top]));
            plot_ui.line(Line::new("", PlotPoints::from(points.to_vec())).color(color).width(1.5_f32).allow_hover(false));
            plot_ui.points(Points::new("", PlotPoints::from(points.to_vec())).color(color).radius(2.5_f32).allow_hover(false));
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{self, StreamParser, TIME_PER_DIV, adc_to_volts};
    use crate::simulator::{LOW_PASS, LOW_PASS_CUTOFF, Simulator};

    #[test]
    fn frequencies_from_first_to_last() {
        let options = Options { from: 10, to: 100_000, per_decade: 10, ..Options::default() };
        let f = options.frequencies();
        assert_eq!((f.len(), f[0], f[40]), (41, 10, 100_000));
        assert!(f.windows(2).all(|w| w[1] > w[0]));
        assert!(options.is_usable());
        assert!(!Options { from: 100, to: 100, ..Options::default() }.is_usable());
        assert!(!Options { from: 1, ..Options::default() }.is_usable());
    }

    /// The whole measurement on the simulated filter, as the app does it
    fn sweep(options: &Options, volt_idx: usize) -> Sweep {
        let mut simulator = Simulator::open(LOW_PASS).unwrap();
        let mut sweep = Sweep::new(options, protocol::VOLTS_PER_DIV[volt_idx].1);
        let started = Instant::now();
        let mut seconds = 0.0;
        let mut timebase = 0;
        let mut parser = StreamParser::default();
        loop {
            let now = started + Duration::from_secs_f64(seconds);
            match sweep.step(now) {
                Step::Wait => {}
                Step::Done => return sweep,
                Step::Failed(e) => panic!("{e}"),
                Step::Set { hz, timebase: wanted } => {
                    timebase = wanted;
                    simulator.set_frequency(f64::from(hz));
                    simulator.start_at(wanted, volt_idx, seconds);
                    parser = StreamParser::default();
                    sweep.started(f64::from(hz), now);
                }
            }
            seconds += 0.015;
            let data: Vec<u8> = simulator
                .read_sectors_at(TIME_PER_DIV[timebase].sectors, seconds)
                .iter()
                .flat_map(|s| protocol::parse_data_sector(s).unwrap().data.to_vec())
                .collect();
            for c in parser.push(&data) {
                let over = [c.samples.iter().any(|s| protocol::is_out_of_range(s.0)), c.samples.iter().any(|s| protocol::is_out_of_range(s.1))];
                let volts = c.samples.iter().map(|s| [adc_to_volts(s.0, 0, volt_idx, 1.0), adc_to_volts(s.1, 1, volt_idx, 1.0)]);
                let dt = protocol::sample_step(timebase, c.pairs_per_screen);
                sweep.add(volts, over, dt, c.burst, started + Duration::from_secs_f64(seconds));
            }
        }
    }

    #[test]
    fn low_pass_filter_as_calculated() {
        let options = Options { from: 10, to: 100_000, per_decade: 5, ..Options::default() };
        let sweep = sweep(&options, 10);
        assert!(sweep.points.len() + sweep.too_small == 21 && sweep.points.len() >= 18, "{}", sweep.points.len());
        for p in &sweep.points {
            let x = p.frequency / LOW_PASS_CUTOFF;
            let (gain, phase) = (-10.0 * (1.0 + x * x).log10(), -x.atan().to_degrees());
            let (allowed_gain, allowed_phase) = if gain > -30.0 { (0.3, 2.0) } else { (2.0, 12.0) };
            assert!((decibel(p.gain) - gain).abs() < allowed_gain, "{p:?} {gain}");
            assert!((p.phase - phase).abs() < allowed_phase, "{p:?} {phase}");
        }
        let cutoffs = cutoffs(&sweep.points);
        assert_eq!(cutoffs.len(), 1);
        assert!((cutoffs[0] / LOW_PASS_CUTOFF - 1.0).abs() < 0.05, "{cutoffs:?}");
    }

    #[test]
    fn says_what_does_not_fit() {
        let sweep = sweep(&Options { from: 100, to: 200, per_decade: 3, ..Options::default() }, 6);
        assert_eq!((sweep.points.len(), sweep.skipped_out_of_range), (0, [2, 2]));
    }

    #[test]
    fn smallest_output() {
        let piece = |output: f64| [Complex::new(1.0, 0.0), Complex::new(output, 0.0)];
        assert!(ratio(&[piece(0.01); 8], 0.001).is_some());
        assert!(ratio(&[piece(0.0001); 8], 0.001).is_none());
        assert!(ratio(&[[Complex::new(0.001, 0.0); 2]; 8], 0.0).is_none()); // no input
    }

    #[test]
    fn gives_up() {
        let now = Instant::now();
        let mut sweep = Sweep::new(&Options::default(), 1.0);
        assert!(matches!(sweep.step(now), Step::Set { hz: 20, .. }));
        assert_eq!(sweep.step(now), Step::Wait);
        assert!(matches!(sweep.step(now + TIMEOUT * 2), Step::Failed(_)));
        sweep.started(20.0, now);
        assert_eq!(sweep.step(now), Step::Wait);
        assert!(matches!(sweep.step(now + TIMEOUT * 2), Step::Failed(_)));
    }

    #[test]
    fn file() {
        let points = [Point { frequency: 1000.0, gain: 0.5, phase: -45.0 }];
        assert_eq!(to_csv(&points, false), "Frequency (Hz),Gain (dB),Phase (°)\n1000.000,-6.021,-45.00\n");
        assert_eq!(to_csv(&points, true).lines().nth(1), Some("1000,000;-6,021;-45,00"));
    }
}
