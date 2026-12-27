//! Settings that are remembered between sessions.

use crate::bode;
use crate::math::Math;
use crate::protocol::{TIME_PER_DIV, VOLTS_PER_DIV, X_DIVS};
use crate::record::INTERVALS;
use crate::statistics::NAMES;
use crate::traces::{AVERAGES, Persistence};
use crate::trend::{SERIES, WINDOWS};
use crate::trigger::Edge;
use crate::uart;
use crate::units::Unit;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum TriggerMode {
    Off,
    /// Keeps running when there is no trigger
    Auto,
    /// Only shows triggered recordings
    Normal,
}

/// What the trigger looks for, see `trigger::Kind`
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum TriggerKind {
    Edge,
    ShortPulse,
    LongPulse,
    Runt,
    Timeout,
}

impl TriggerKind {
    pub const ALL: [Self; 5] = [Self::Edge, Self::ShortPulse, Self::LongPulse, Self::Runt, Self::Timeout];

    pub fn name(self) -> &'static str {
        match self {
            Self::Edge => "Edge",
            Self::ShortPulse => "Pulse shorter than",
            Self::LongPulse => "Pulse longer than",
            Self::Runt => "Runt (too low pulse)",
            Self::Timeout => "Signal stops for",
        }
    }

    pub fn has_time(self) -> bool {
        matches!(self, Self::ShortPulse | Self::LongPulse | Self::Timeout)
    }
}

/// In seconds
pub const TRIGGER_TIMES: std::ops::RangeInclusive<f64> = 1e-6..=100.0;

/// In divisions
pub const MASK_MARGINS: std::ops::RangeInclusive<f64> = 0.0..=4.0;

/// V/DIV and Time/DIV are stored by name, so that they stay valid when the
/// tables grow. Fields missing from an older file get their default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub time_per_div: String,
    pub volts_per_div: [String; 2],
    pub enabled: [bool; 2],
    /// In divisions
    pub offset: [f32; 2],
    pub probe: [f32; 2],
    pub units: [Unit; 2],
    pub trig_mode: TriggerMode,
    pub trig_channel: usize,
    pub trig_edge: Edge,
    pub trig_level: f32,
    pub trig_kind: TriggerKind,
    /// Seconds, for the kinds that need it
    pub trig_time: f64,
    /// The level that a runt does not reach
    pub trig_second_level: f32,
    /// Number of screens, one of `AVERAGES`
    pub average: usize,
    pub persistence: Persistence,
    pub mask_on: bool,
    /// Volts and time around the reference, in divisions
    pub mask_margin: [f64; 2],
    /// What to do when a screen is outside the mask
    pub mask_stop: bool,
    pub mask_png: bool,
    pub mask_csv: bool,
    pub mask_beep: bool,
    /// Read serial text from these channels
    pub uart_on: [bool; 2],
    pub uart: uart::Format,
    /// Show numbers instead of text
    pub uart_hex: bool,
    pub decimal_comma: bool,
    /// Seconds per line of a long recording
    pub record_interval: f64,
    pub spectrum_on: bool,
    pub bode_on: bool,
    pub bode: bode::Options,
    /// Harmonics instead of all frequencies
    pub harmonics_on: bool,
    pub statistics_on: bool,
    /// A measurement over time
    pub trend_on: bool,
    /// Of CH1, CH2 and the math channel
    pub trend_series: [bool; SERIES],
    /// Index in `statistics::NAMES`
    pub trend_measurement: usize,
    /// Seconds on screen, one of `WINDOWS`
    pub trend_window: f64,
    pub cursors_on: bool,
    #[serde(alias = "difference_on")]
    pub math_on: bool,
    pub math: Math,
    /// Units per division of the math channel, or None for automatic
    #[serde(alias = "difference_per_div")]
    pub math_per_div: Option<f32>,
    pub xy_on: bool,
    /// Divisions from the left edge
    pub cursors: [f64; 2],
}

impl Default for Config {
    fn default() -> Self {
        Self {
            time_per_div: "0.1s".into(),
            volts_per_div: ["0.5V".into(), "0.5V".into()],
            enabled: [true; 2],
            offset: [0.0; 2],
            probe: [1.0; 2],
            units: Default::default(),
            trig_mode: TriggerMode::Auto,
            trig_channel: 0,
            trig_edge: Edge::Rising,
            trig_level: 0.0,
            trig_kind: TriggerKind::Edge,
            trig_time: 1e-3,
            trig_second_level: 1.0,
            average: 1,
            persistence: Persistence::Off,
            mask_on: false,
            mask_margin: [0.3, 0.1],
            mask_stop: true,
            mask_png: false,
            mask_csv: false,
            mask_beep: false,
            uart_on: [false; 2],
            uart: uart::Format::default(),
            uart_hex: false,
            decimal_comma: true,
            record_interval: 1.0,
            spectrum_on: false,
            bode_on: false,
            bode: bode::Options::default(),
            harmonics_on: false,
            statistics_on: false,
            trend_on: false,
            trend_series: [true, false, false],
            trend_measurement: 0,
            trend_window: 0.0,
            cursors_on: false,
            math_on: false,
            math: Math::default(),
            math_per_div: None,
            xy_on: false,
            cursors: [4.0, 12.0],
        }
    }
}

impl Config {
    /// Replaces values that the app cannot use, for example from a file that
    /// was edited by hand.
    pub fn checked(mut self) -> Self {
        let default = Self::default();
        if self.time_idx().is_none() {
            self.time_per_div = default.time_per_div;
        }
        for (ch, volts) in default.volts_per_div.into_iter().enumerate() {
            if self.volt_idx(ch).is_none() {
                self.volts_per_div[ch] = volts;
            }
            if !(-4.0..=4.0).contains(&self.offset[ch]) {
                self.offset[ch] = 0.0;
            }
            if ![1.0, 10.0].contains(&self.probe[ch]) {
                self.probe[ch] = 1.0;
            }
            if !self.units[ch].is_usable() {
                self.units[ch] = Unit::default();
            }
        }
        if self.trig_channel > 1 {
            self.trig_channel = 0;
        }
        if !self.cursors.iter().all(|c| (0.0..=X_DIVS as f64).contains(c)) {
            self.cursors = default.cursors;
        }
        if !AVERAGES.contains(&self.average) {
            self.average = 1;
        }
        if !self.mask_margin.iter().all(|m| MASK_MARGINS.contains(m)) {
            self.mask_margin = default.mask_margin;
        }
        if !self.bode.is_usable() {
            self.bode = bode::Options { port: self.bode.port, ..default.bode };
        }
        if !self.uart.is_usable() {
            self.uart = default.uart;
        }
        if !INTERVALS.contains(&self.record_interval) {
            self.record_interval = default.record_interval;
        }
        if self.trend_measurement >= NAMES.len() {
            self.trend_measurement = 0;
        }
        if !WINDOWS.contains(&self.trend_window) {
            self.trend_window = 0.0;
        }
        if !self.math.is_usable() {
            self.math = default.math;
        }
        if !self.math_per_div.is_none_or(|v| (1e-9..=1e9).contains(&v)) {
            self.math_per_div = None;
        }
        if !self.trig_level.is_finite() {
            self.trig_level = 0.0;
        }
        if !self.trig_second_level.is_finite() {
            self.trig_second_level = default.trig_second_level;
        }
        if !TRIGGER_TIMES.contains(&self.trig_time) {
            self.trig_time = default.trig_time;
        }
        self
    }

    pub fn time_idx(&self) -> Option<usize> {
        TIME_PER_DIV.iter().position(|t| t.label == self.time_per_div)
    }

    pub fn volt_idx(&self, channel: usize) -> Option<usize> {
        VOLTS_PER_DIV.iter().position(|v| v.0 == self.volts_per_div[channel])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_usable() {
        let config = Config::default();
        assert_eq!(config.clone().checked(), config);
        assert_eq!(config.time_idx(), Some(21));
        assert_eq!(config.volt_idx(0), Some(10));
    }

    #[test]
    fn unusable_values_are_replaced_and_the_rest_is_kept() {
        let config = Config {
            time_per_div: "7 weeks".into(),
            volts_per_div: ["20mV".into(), "".into()],
            offset: [f32::NAN, 1.5],
            probe: [10.0, 0.0],
            units: [Unit::new("A", 100.0, 0.0), Unit::new("A", 0.0, 0.0)],
            trig_channel: 5,
            trig_level: f32::INFINITY,
            cursors: [-3.0, 2.0],
            record_interval: 0.0,
            average: 7,
            mask_margin: [0.5, f64::NAN],
            uart: uart::Format { baud: 7, ..Default::default() },
            trig_time: 0.0,
            trig_second_level: f32::NAN,
            math_per_div: Some(0.0),
            bode: bode::Options { from: 0, ..Default::default() },
            trend_measurement: 9,
            trend_window: -1.0,
            math: Math { source: 2, ..Default::default() },
            ..Default::default()
        };
        let expected = Config {
            volts_per_div: ["20mV".into(), "0.5V".into()],
            offset: [0.0, 1.5],
            probe: [10.0, 1.0],
            units: [Unit::new("A", 100.0, 0.0), Unit::default()],
            ..Default::default()
        };
        assert_eq!(config.checked(), expected);
    }

    #[test]
    fn labels_are_unique() {
        for (i, t) in TIME_PER_DIV.iter().enumerate() {
            assert_eq!(TIME_PER_DIV.iter().position(|o| o.label == t.label), Some(i));
        }
        for (i, v) in VOLTS_PER_DIV.iter().enumerate() {
            assert_eq!(VOLTS_PER_DIV.iter().position(|o| o.0 == v.0), Some(i));
        }
    }
}
