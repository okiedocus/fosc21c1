//! A simulated scope, to try the app without hardware.
//!
//! It delivers the same sectors as the real one, so that everything from the
//! parser onwards runs as in a real measurement.

use crate::protocol::{self, SECTOR_SIZE, Settings, TIME_PER_DIV, X_DIVS};
use std::collections::VecDeque;
use std::f64::consts::TAU;
use std::time::Instant;

/// Name in the list of devices, and frequency in Hz
const SIGNALS: [(&str, f64); 6] = [
    ("Simulation 50 Hz", 50.0),
    ("Simulation 1 kHz", 1e3),
    ("Simulation 10 kHz", 1e4),
    ("Simulation 0.05 Hz", 0.05),
    (TWO_SINES, 50.0),
    (LOW_PASS, 1e3),
];
/// Here CH2 is a sine of twice the frequency instead of pulses: a figure of
/// eight in the XY view.
const TWO_SINES: &str = "Simulation 50 + 100 Hz";

/// To try the Bode plot: CH1 is a square wave and CH2 the same after a resistor and a
/// capacitor.
pub const LOW_PASS: &str = "Simulation filter";
pub const LOW_PASS_CUTOFF: f64 = 1e3;
const SQUARE_VOLTS: f64 = 1.0;

/// CH1: sine
const SINE_VOLTS: f64 = 1.5;
/// CH2: pulses from 0 V, or the amplitude of the second sine
const PULSE_VOLTS: f64 = 1.0;
const PULSE_DUTY: f64 = 0.25;

/// Pairs per screen of the real scope from 500 ns to 0.5 ms/DIV; 1600 above
const PAIRS_PER_SCREEN: [usize; 13] = [8, 16, 32, 64, 80, 161, 323, 512, 512, 512, 533, 1066, 1333];
/// Up to 0.1 ms/DIV the scope sends separate recordings.
const BURST_TIMEBASES: usize = 10;
/// The real scope does not keep data for ever either.
const MAX_BACKLOG_SECONDS: f64 = 1.0;

pub fn names() -> impl Iterator<Item = String> {
    SIGNALS.iter().map(|s| s.0.to_string())
}

/// The name of the simulation, or None for a real scope.
pub fn simulation(device: &str) -> Option<&'static str> {
    SIGNALS.iter().map(|s| s.0).find(|&name| name == device)
}

pub struct Simulator {
    frequency: f64,
    two_sines: bool,
    low_pass: bool,
    settings: Settings,
    started: Instant,
    /// Time in seconds up to which there are samples
    time: f64,
    /// Bytes that were not read yet
    stream: VecDeque<u8>,
    counter: u32,
    sequence: u8,
    tag: u32,
    noise: u64,
    sectors: Vec<[u8; SECTOR_SIZE]>,
}

impl Simulator {
    pub fn open(name: &str) -> Option<Self> {
        let frequency = SIGNALS.iter().find(|s| s.0 == name)?.1;
        Some(Self {
            frequency,
            two_sines: name == TWO_SINES,
            low_pass: name == LOW_PASS,
            settings: Settings { time_idx: 21, ch1_volt_idx: 10, ch2_volt_idx: 10, selected: 0 },
            started: Instant::now(),
            time: 0.0,
            stream: VecDeque::new(),
            counter: 0,
            sequence: 0,
            tag: 1,
            noise: 0x9E37_79B9_7F4A_7C15,
            sectors: Vec::new(),
        })
    }

    pub fn set_frequency(&mut self, frequency: f64) {
        self.frequency = frequency;
    }

    /// As if these settings were chosen at `time`
    #[cfg(test)]
    pub fn start_at(&mut self, time_idx: usize, volt_idx: usize, time: f64) {
        assert!(self.write_settings(&Settings { time_idx, ch1_volt_idx: volt_idx, ch2_volt_idx: volt_idx, selected: 0 }));
        self.time = time;
    }

    pub fn settings_tag(&self) -> [u8; 4] {
        self.tag.to_le_bytes()
    }

    /// False for settings that the real scope does not have.
    pub fn write_settings(&mut self, settings: &Settings) -> bool {
        if protocol::build_command_sector(settings).is_none() {
            return false;
        }
        self.settings = *settings;
        self.tag = self.tag.wrapping_add(1);
        self.stream.clear();
        self.time = self.started.elapsed().as_secs_f64();
        true
    }

    pub fn read_sectors(&mut self, count: usize) -> &[[u8; SECTOR_SIZE]] {
        self.read_sectors_at(count, self.started.elapsed().as_secs_f64())
    }

    pub fn read_sectors_at(&mut self, count: usize, now: f64) -> &[[u8; SECTOR_SIZE]] {
        self.measure_until(now);
        self.sectors.clear();
        for _ in 0..count {
            self.counter = self.counter.wrapping_add(protocol::COUNTER_STEP);
            let len = self.stream.len().min(protocol::DATA_MAX);
            let data: Vec<u8> = self.stream.drain(..len).collect();
            self.sectors.push(protocol::build_data_sector(self.counter, self.settings_tag(), &data));
        }
        &self.sectors
    }

    fn measure_until(&mut self, now: f64) {
        let idx = self.settings.time_idx;
        let pairs = PAIRS_PER_SCREEN.get(idx).copied().unwrap_or(1600);
        let screen = X_DIVS as f64 * TIME_PER_DIV[idx].seconds;
        let dt = protocol::sample_step(idx, pairs);
        if idx < BURST_TIMEBASES {
            // One recording per read, at any moment of the signal
            if self.stream.is_empty() && now - self.time >= screen {
                self.frame(now - screen, dt, pairs, pairs, true);
                self.time = now;
            }
            return;
        }
        self.time = self.time.max(now - MAX_BACKLOG_SECONDS);
        let mut waiting = ((now - self.time) / dt) as usize;
        while waiting > 0 {
            let len = waiting.min(500);
            self.frame(self.time, dt, len, pairs, false);
            self.time += len as f64 * dt;
            waiting -= len;
        }
    }

    fn frame(&mut self, start: f64, dt: f64, len: usize, pairs_per_screen: usize, burst: bool) {
        self.sequence = (self.sequence + 1) & 0x7F;
        self.stream.extend(protocol::build_header(len, pairs_per_screen, burst, self.sequence));
        for i in 0..len {
            let cycles = (start + i as f64 * dt) * self.frequency;
            let mut sine = SINE_VOLTS * (TAU * cycles).sin();
            let second = if self.low_pass {
                let (input, output) = square_and_filtered(cycles, self.frequency);
                sine = input;
                output
            } else if self.two_sines {
                PULSE_VOLTS * (2.0 * TAU * cycles).sin()
            } else if cycles.rem_euclid(1.0) < PULSE_DUTY {
                PULSE_VOLTS
            } else {
                0.0
            };
            let sample = [
                protocol::volts_to_adc(sine as f32, 0, self.settings.ch1_volt_idx, self.noise()),
                protocol::volts_to_adc(second as f32, 1, self.settings.ch2_volt_idx, self.noise()),
            ];
            self.stream.extend(sample);
        }
    }

    /// Between -0.5 and 0.5 ADC steps
    fn noise(&mut self) -> f32 {
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 7;
        self.noise ^= self.noise << 17;
        (self.noise >> 40) as f32 / (1u32 << 24) as f32 - 0.5
    }
}

/// A square wave before and after the filter, long after switching on
fn square_and_filtered(cycles: f64, frequency: f64) -> (f64, f64) {
    let half = cycles.rem_euclid(1.0) * 2.0;
    let sign = if half < 1.0 { 1.0 } else { -1.0 };
    // In time constants of the filter
    let half_period = TAU * LOW_PASS_CUTOFF / (2.0 * frequency);
    let after_half = (-half_period).exp();
    let start = -(1.0 - after_half) / (1.0 + after_half);
    let output = 1.0 - (1.0 - start) * (-half.fract() * half_period).exp();
    (sign * SQUARE_VOLTS, sign * output * SQUARE_VOLTS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measure::Cycles;
    use crate::protocol::{Chunk, StreamParser, adc_to_volts, parse_data_sector};

    /// Reads as the device thread does, every 15 ms.
    fn chunks(name: &str, time_idx: usize, reads: usize) -> Vec<Chunk> {
        let mut simulator = Simulator::open(name).unwrap();
        assert!(simulator.write_settings(&Settings { time_idx, ..simulator.settings }));
        simulator.time = 0.0;
        let mut parser = StreamParser::default();
        let mut counter = None;
        let mut chunks = Vec::new();
        for read in 1..=reads {
            let mut data = Vec::new();
            for sector in simulator.read_sectors_at(TIME_PER_DIV[time_idx].sectors, read as f64 * 0.015) {
                let sector = parse_data_sector(sector).unwrap();
                assert!(counter.is_none_or(|c: u32| c + protocol::COUNTER_STEP == sector.counter));
                counter = Some(sector.counter);
                data.extend_from_slice(sector.data);
            }
            chunks.extend(parser.push(&data));
        }
        chunks
    }

    fn check(samples: &[(u8, u8)], dt: f64, frequency: f64) {
        let ch1: Vec<f32> = samples.iter().map(|s| adc_to_volts(s.0, 0, 10, 1.0)).collect();
        let ch2: Vec<f32> = samples.iter().map(|s| adc_to_volts(s.1, 1, 10, 1.0)).collect();
        let sine = Cycles::find(&ch1, dt, 0.2).unwrap();
        let pulse = Cycles::find(&ch2, dt, 0.2).unwrap();
        assert!((sine.frequency() / frequency - 1.0).abs() < 0.01, "{sine:?}");
        assert!((pulse.frequency() / frequency - 1.0).abs() < 0.02, "{pulse:?}");
        assert!((sine.rms - SINE_VOLTS / 2f64.sqrt()).abs() < 0.03, "{sine:?}");
        assert!((pulse.duty - PULSE_DUTY).abs() < 0.03, "{pulse:?}");
    }

    #[test]
    fn continuous_stream_measures_right() {
        for (name, time_idx) in [("Simulation 50 Hz", 18), ("Simulation 1 kHz", 14), ("Simulation 1 kHz", 10)] {
            let chunks = chunks(name, time_idx, 40);
            let pairs = chunks[0].pairs_per_screen;
            assert!(chunks.iter().all(|c| !c.burst && c.pairs_per_screen == pairs));
            let samples: Vec<_> = chunks.into_iter().flat_map(|c| c.samples).collect();
            let dt = protocol::sample_step(time_idx, pairs);
            assert!((samples.len() as f64 * dt - 0.6).abs() < 0.05, "{name} {}", samples.len());
            check(&samples, dt, SIGNALS.iter().find(|s| s.0 == name).unwrap().1);
        }
    }

    #[test]
    fn difference_of_two_sines() {
        let samples: Vec<_> = chunks(TWO_SINES, 18, 40).into_iter().flat_map(|c| c.samples).collect();
        let volts = samples.iter().map(|s| (adc_to_volts(s.0, 0, 10, 1.0), adc_to_volts(s.1, 1, 10, 1.0)));
        let difference: Vec<f32> = volts.map(|(a, b)| a - b).collect();
        let found = crate::measure::Summary::new(&difference, 1600, 16.0 * 0.02 / 1600.0, 0.2).unwrap();
        // Different frequencies: the squares add up.
        let rms = ((SINE_VOLTS.powi(2) + PULSE_VOLTS.powi(2)) / 2.0).sqrt();
        assert!((found.rms - rms).abs() < 0.01, "{found:?}");
        assert!(found.average.abs() < 0.01, "{found:?}");
        // Highest point of 1.5 sin x - sin 2x, times two
        let top = (0..3600).map(|i| f64::from(i) * TAU / 3600.0)
            .map(|x| SINE_VOLTS * x.sin() - PULSE_VOLTS * (2.0 * x).sin())
            .fold(0.0, f64::max);
        assert!((f64::from(found.vpp) - 2.0 * top).abs() < 0.06, "{found:?} {top}");
    }

    #[test]
    fn separate_recordings_measure_right() {
        // 10 kHz at 50 µs and 0.1 ms/DIV
        for time_idx in [8, 9] {
            let chunks = chunks("Simulation 10 kHz", time_idx, 10);
            assert!(chunks.len() >= 9);
            for c in chunks {
                assert!(c.burst && c.samples.len() == 512);
                check(&c.samples, protocol::sample_step(time_idx, 512), 1e4);
            }
        }
    }

    #[test]
    fn every_setting_gives_data() {
        for time_idx in 0..protocol::DEVICE_TIMEBASES {
            assert!(!chunks("Simulation 50 Hz", time_idx, 20).is_empty(), "{time_idx}");
        }
        let mut simulator = Simulator::open("Simulation 50 Hz").unwrap();
        let wrong = Settings { time_idx: protocol::DEVICE_TIMEBASES, ..simulator.settings };
        assert!(!simulator.write_settings(&wrong));
        assert!(Simulator::open(r"\\.\F:").is_none());
    }
}
