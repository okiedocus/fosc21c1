use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};
use eframe::egui;
use egui::containers::scroll_area::ScrollSource;
use egui_plot::{
    AxisHints, Bar, BarChart, HLine, HPlacement, Line, LineStyle, Plot, PlotBounds, PlotImage, PlotPoints, PlotTransform, Points, Text,
    VLine,
    uniform_grid_spacer,
};

use crate::device::{DeviceCmd, DeviceHandle, DeviceMsg};
use crate::config::{Config, MASK_MARGINS, TRIGGER_TIMES, TriggerKind, TriggerMode};
use crate::export::{self, Recording};
use crate::bode::{self, Step, Sweep};
use crate::generator::{self, Generator};
use crate::harmonics::{self, Harmonics};
use crate::history::{self, History};
use crate::mask::{self, Chooser, Margin, Mask, Results};
use crate::math::{self, CUTOFFS, Math, Operation};
use crate::measure::{self, Cycles, EdgeTimes, Summary};
use crate::protocol::{self, Chunk, Settings, TIME_PER_DIV, VOLTS_PER_DIV, X_DIVS};
use crate::record;
use crate::reference::Reference;
use crate::replay::{self, Replay};
use crate::shortcuts::{self, Action};
use crate::simulator;
use crate::slow::{self, SlowRecorder};
use crate::spectrum::{self, Spectrum};
use crate::support;
use crate::statistics::{self, Statistics, measure_screen};
use crate::traces::{self, AVERAGES, Afterglow, Average, Persistence};
use crate::trend::{SERIES, Series, Trend, WINDOWS};
use crate::trigger::{Edge, Kind, Trigger, View};
use crate::uart;
use crate::units::{self, Unit};

const CURSOR_COLOR: egui::Color32 = egui::Color32::from_rgb(255, 130, 130);
const XY_COLOR: egui::Color32 = egui::Color32::from_rgb(120, 230, 120);
/// How close to a cursor the mouse must be to grab it, in points
const CURSOR_GRAB: f32 = 8.0;
/// Calculating it more often costs time and is hard to read
const SPECTRUM_INTERVAL: Duration = Duration::from_millis(200);
/// The spectrum goes this many decibels below the full scale of a channel
const SPECTRUM_RANGE: f64 = 80.0;
const CH_NAMES: [&str; 2] = ["CH1", "CH2"];
const CH_COLORS: [egui::Color32; 2] =
    [egui::Color32::from_rgb(255, 215, 0), egui::Color32::from_rgb(0, 205, 205)];
/// Name in the stored settings
const REFERENCE_KEY: &str = "reference";
const REFERENCE_NAMES: [&str; 2] = ["CH1 reference", "CH2 reference"];
const REFERENCE_COLORS: [egui::Color32; 2] =
    [egui::Color32::from_rgb(255, 130, 60), egui::Color32::from_rgb(110, 140, 255)];
/// How long a fault stays on screen at most until its picture is saved
const IMAGE_TIMEOUT: Duration = Duration::from_secs(2);
/// Between two beeps or files of the mask test
const MASK_ACTION_INTERVAL: Duration = Duration::from_secs(1);
/// Files per test, a PNG and a CSV together count as one
const MASK_MAX_SAVED: usize = 100;
/// Characters in the text field; more are kept, for the file
const UART_SHOWN: usize = 4000;
/// Characters next to the signal at most
const UART_LABELS: usize = 60;
const MATH_COLOR: egui::Color32 = egui::Color32::from_rgb(235, 130, 255);
/// Divisions above and below the middle of the screen
const Y_HALF_DIVS: f64 = 4.0;

/// In Auto a triggered recording stays on screen this long without a new one
const AUTO_HOLD: Duration = Duration::from_millis(500);

/// The frequency is averaged over at most this many screens
const FREQUENCY_SCREENS: usize = 8;
/// Smallest signal for a frequency, in divisions (8 ADC steps)
const FREQUENCY_MIN_DIVS: f32 = 0.32;

/// Maximum samples kept in memory per channel (~100 k @ 1 kHz ≈ 100 s)
const BUF_CAP: usize = 100_000;

#[derive(Default, PartialEq, Clone)]
enum Status {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    /// Lost; the device thread keeps looking for the scope
    Reconnecting,
    Error,
}

pub struct OscApp {
    device: DeviceHandle,

    status: Status,
    status_msg: String,
    /// The simulation that the samples come from, also after disconnecting.
    /// None for a real scope.
    simulation: Option<&'static str>,

    available_devices: Vec<String>,
    selected_device: usize,

    // Per-channel waveform buffers (volts)
    ch1_buf: VecDeque<f32>,
    ch2_buf: VecDeque<f32>,
    /// Source of the buffers at timebases slower than those of the scope
    slow: SlowRecorder,
    ch1_enabled: bool,
    ch2_enabled: bool,
    ch1_volt_idx: usize, // as chosen in the UI
    ch2_volt_idx: usize,
    range_channel: u8, // channel whose V/DIV was changed last
    ch1_offset: f32, // vertical offset in divisions
    /// Probe attenuation per channel, 1 or 10
    probe: [f32; 2],
    /// All values are in these, also the trigger level and the reference.
    units: [Unit; 2],
    out_of_range: [bool; 2],
    averages: [f32; 2],
    rms: [f64; 2],
    cycles: [Option<Cycles>; 2],
    edges: [EdgeTimes; 2],
    ch2_offset: f32,

    timebase_idx: usize,


    running: bool,

    // Protocol analyser
    raw_log_enabled: bool,
    raw_log: VecDeque<String>,

    // Computed measurements
    ch1_vpp: f32,
    ch2_vpp: f32,
    sample_count: u64,
    statistics_on: bool,
    statistics: Statistics,
    trend_on: bool,
    trend_series: [bool; SERIES],
    trend_measurement: usize,
    trend_window: f64,
    trend: Trend,
    /// Local time of `started`
    started_at: i64,
    /// Samples in the buffers that are not in the statistics yet
    unmeasured: usize,
    reference: Option<Reference>,
    uart_on: [bool; 2],
    uart: uart::Format,
    uart_hex: bool,
    decoders: [uart::Decoder; 2],
    uart_logs: [uart::Log; 2],
    /// Between low and high, from when there was a signal last
    uart_level: [Option<f32>; 2],
    /// The baud rate could not be found
    uart_unclear: bool,
    mask_on: bool,
    /// Volts and time, in divisions
    mask_margin: [f64; 2],
    mask_stop: bool,
    mask_png: bool,
    mask_csv: bool,
    mask_beep: bool,
    /// Made from the reference when needed
    mask: Option<Mask>,
    mask_chooser: Chooser,
    mask_results: Results,
    /// Files saved since the start of the test, and when the last action was
    mask_saved: usize,
    mask_acted: Option<Instant>,
    /// Samples (channel, index) of `shown` that are outside the mask
    outside: Vec<(usize, usize)>,
    /// A screen outside the mask stays until its picture is saved
    waiting_for_image: Option<Instant>,
    image_requested: bool,
    average_of: usize,
    average: Average,
    persistence: Persistence,
    afterglow: [Afterglow; 2],
    /// Pictures of the afterglow; `None` when they are outdated
    glow_images: [Option<egui::TextureHandle>; 2],
    /// Trigger settings of the combined screens
    combined: Option<(usize, Trigger)>,
    /// Start of the first screen that does not overlap with the combined ones,
    /// counted like `sample_count`
    combine_from: u64,
    started: Instant,
    gap_count: u64,
    /// How many of those because the computer was too slow
    too_slow_count: u64,

    trig_mode: TriggerMode,
    trig_channel: usize,
    trig_edge: Edge,
    trig_level: f32,
    trig_kind: TriggerKind,
    trig_time: f64,
    trig_second_level: f32,
    /// Events found since the last change of the trigger or the scales
    trig_found: u64,
    /// Local time of the last one
    trig_found_at: i64,
    /// Its position, counted like `sample_count`
    trig_found_position: f64,
    /// The trigger that `trig_found` is about
    trig_counted: Option<Trigger>,
    /// Stop after the next trigger
    single: bool,
    triggered: bool,
    last_trigger: Option<Instant>,
    /// What is on screen: (CH1, CH2) in volts, and the position of the first
    /// sample counted from the left edge
    shown: Vec<(f32, f32)>,
    shown_x0: f64,
    /// Number of the first sample, counted like `sample_count`; `None` for an average
    shown_start: Option<u64>,
    /// The scale depends on the settings, the probes and which scope it is.
    history: History<(Settings, [f32; 2], Option<&'static str>)>,
    /// The one on screen, when stopped
    history_at: Option<usize>,
    /// Goes up when `sample_count` starts again
    run: u32,
    /// Goes up when samples are missing
    part: u32,

    /// Samples that span the width of the plot, as reported by the scope
    pairs_per_screen: usize,
    write_error: Option<String>,
    /// Seconds between the samples in the buffers
    sample_dt: f64,
    /// The buffers hold samples from before the last change of settings
    outdated: bool,

    decimal_comma: bool,

    /// Seconds per line of a long recording
    record_interval: f64,
    /// The file of the long recording and its length in seconds
    recording: Option<(PathBuf, f64)>,
    /// An opened file, or why it could not be opened
    replay: Option<Result<Replay, String>>,

    math_on: bool,
    math: Math,
    /// As chosen in the UI; None for automatic
    math_scale: Option<f32>,
    /// The automatic one, for operations of which the size is not known beforehand
    math_fitted: Option<f32>,
    /// Belongs to `shown`
    math_trace: Vec<f32>,
    math_summary: Option<Summary>,
    /// CH2 against CH1 instead of both against time
    xy_on: bool,

    spectrum_on: bool,
    bode_on: bool,
    bode: bode::Options,
    ports: Vec<String>,
    /// While measuring
    sweep: Option<Sweep>,
    generator: Option<Generator>,
    timebase_before_sweep: usize,
    /// The last measurement
    bode_points: Vec<bode::Point>,
    bode_message: Option<String>,
    support: support::Button,
    /// The sections start closed, however they were left.
    sections_closed: bool,
    spectra: [Option<Spectrum>; 2],
    /// Shows these instead of the spectra
    harmonics_on: bool,
    harmonics: [Result<Harmonics, &'static str>; 2],
    /// When the spectra were calculated
    spectra_from: Option<Instant>,
    /// No newer samples since then
    spectra_valid: bool,
    fft: rustfft::FftPlanner<f32>,

    cursors_on: bool,
    /// Positions in divisions from the left edge
    cursors: [f64; 2],
    /// The cursor under the mouse or being dragged
    cursor_hovered: Option<usize>,
    cursor_dragged: Option<usize>,

    /// Result of the last save: the file, or what went wrong
    saved: Option<Result<PathBuf, String>>,
}

/// A triggered screen
struct Screen {
    /// Number of the first sample, counted like `sample_count`
    start: u64,
    samples: Vec<(f32, f32)>,
    /// Position of the first sample on screen, in samples
    x0: f64,
}

impl OscApp {
    pub fn new(cc: &eframe::CreationContext) -> Self {
        let config: Config = cc
            .storage
            .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
            .unwrap_or_default();
        let config = config.checked();
        let reference = cc
            .storage
            .and_then(|s| eframe::get_value::<Option<Reference>>(s, REFERENCE_KEY))
            .flatten()
            .filter(Reference::is_usable);
        let device = DeviceHandle::spawn();
        let _ = device.tx.send(DeviceCmd::ListDevices);
        Self {
            device,
            status: Status::Disconnected,
            status_msg: String::new(),
            simulation: None,
            available_devices: Vec::new(),
            selected_device: 0,
            ch1_buf: VecDeque::with_capacity(BUF_CAP),
            ch2_buf: VecDeque::with_capacity(BUF_CAP),
            slow: SlowRecorder::default(),
            ch1_enabled: config.enabled[0],
            ch2_enabled: config.enabled[1],
            ch1_volt_idx: config.volt_idx(0).unwrap_or(0),
            ch2_volt_idx: config.volt_idx(1).unwrap_or(0),
            range_channel: 0,
            ch1_offset: config.offset[0],
            probe: config.probe,
            units: config.units.clone(),
            out_of_range: [false; 2],
            averages: [0.0; 2],
            rms: [0.0; 2],
            cycles: [None; 2],
            edges: [EdgeTimes::default(); 2],
            ch2_offset: config.offset[1],
            timebase_idx: config.time_idx().unwrap_or(0),
            running: true,
            raw_log_enabled: false,
            raw_log: VecDeque::new(),
            ch1_vpp: 0.0,
            ch2_vpp: 0.0,
            sample_count: 0,
            statistics_on: config.statistics_on,
            statistics: Statistics::default(),
            trend_on: config.trend_on,
            trend_series: config.trend_series,
            trend_measurement: config.trend_measurement,
            trend_window: config.trend_window,
            trend: Trend::default(),
            started_at: crate::clock::local(SystemTime::now()),
            unmeasured: 0,
            reference,
            uart_on: config.uart_on,
            uart: config.uart,
            uart_hex: config.uart_hex,
            decoders: Default::default(),
            uart_logs: Default::default(),
            uart_level: [None; 2],
            uart_unclear: false,
            mask_on: config.mask_on,
            mask_margin: config.mask_margin,
            mask_stop: config.mask_stop,
            mask_png: config.mask_png,
            mask_csv: config.mask_csv,
            mask_beep: config.mask_beep,
            mask: None,
            mask_chooser: Chooser::default(),
            mask_results: Results::default(),
            mask_saved: 0,
            mask_acted: None,
            outside: Vec::new(),
            waiting_for_image: None,
            image_requested: false,
            average_of: config.average,
            average: Average::default(),
            persistence: config.persistence,
            afterglow: Default::default(),
            glow_images: [None, None],
            combined: None,
            combine_from: 0,
            started: Instant::now(),
            gap_count: 0,
            too_slow_count: 0,
            trig_mode: config.trig_mode,
            trig_channel: config.trig_channel,
            trig_edge: config.trig_edge,
            trig_level: config.trig_level,
            trig_kind: config.trig_kind,
            trig_time: config.trig_time,
            trig_second_level: config.trig_second_level,
            trig_found: 0,
            trig_found_at: 0,
            trig_found_position: 0.0,
            trig_counted: None,
            single: false,
            triggered: false,
            last_trigger: None,
            shown: Vec::new(),
            shown_x0: 0.0,
            shown_start: None,
            history: History::default(),
            history_at: None,
            run: 0,
            part: 0,
            pairs_per_screen: 1600,
            write_error: None,
            sample_dt: 1e-3,
            outdated: false,
            decimal_comma: config.decimal_comma,
            record_interval: config.record_interval,
            recording: None,
            replay: None,
            spectrum_on: config.spectrum_on,
            bode_on: config.bode_on,
            bode: config.bode.clone(),
            ports: if config.bode_on { generator::ports() } else { Vec::new() },
            sweep: None,
            generator: None,
            timebase_before_sweep: 0,
            bode_points: Vec::new(),
            bode_message: None,
            support: support::Button::default(),
            sections_closed: false,
            spectra: [None, None],
            harmonics_on: config.harmonics_on,
            harmonics: [Err(""), Err("")],
            spectra_from: None,
            spectra_valid: false,
            fft: rustfft::FftPlanner::new(),
            math_on: config.math_on,
            math: config.math,
            math_scale: config.math_per_div,
            math_fitted: None,
            math_trace: Vec::new(),
            math_summary: None,
            xy_on: config.xy_on,
            cursors_on: config.cursors_on,
            cursors: config.cursors,
            cursor_hovered: None,
            cursor_dragged: None,
            saved: None,
        }
    }

    fn config(&self) -> Config {
        Config {
            time_per_div: TIME_PER_DIV[self.timebase_idx].label.into(),
            volts_per_div: [self.ch1_volt_idx, self.ch2_volt_idx]
                .map(|i| VOLTS_PER_DIV[i].0.into()),
            enabled: [self.ch1_enabled, self.ch2_enabled],
            offset: [self.ch1_offset, self.ch2_offset],
            probe: self.probe,
            units: self.units.clone(),
            trig_mode: self.trig_mode,
            trig_channel: self.trig_channel,
            trig_edge: self.trig_edge,
            trig_level: self.trig_level,
            trig_kind: self.trig_kind,
            trig_time: self.trig_time,
            trig_second_level: self.trig_second_level,
            average: self.average_of,
            persistence: self.persistence,
            mask_on: self.mask_on,
            mask_margin: self.mask_margin,
            mask_stop: self.mask_stop,
            mask_png: self.mask_png,
            mask_csv: self.mask_csv,
            mask_beep: self.mask_beep,
            uart_on: self.uart_on,
            uart: self.uart,
            uart_hex: self.uart_hex,
            decimal_comma: self.decimal_comma,
            record_interval: self.record_interval,
            spectrum_on: self.spectrum_on,
            bode_on: self.bode_on,
            bode: self.bode.clone(),
            harmonics_on: self.harmonics_on,
            statistics_on: self.statistics_on,
            trend_on: self.trend_on,
            trend_series: self.trend_series,
            trend_measurement: self.trend_measurement,
            trend_window: self.trend_window,
            cursors_on: self.cursors_on,
            math_on: self.math_on,
            math: self.math,
            math_per_div: self.math_scale,
            xy_on: self.xy_on,
            cursors: self.cursors,
        }
    }
}

impl Drop for OscApp {
    /// Let the device thread finish the file before the program ends.
    fn drop(&mut self) {
        if self.recording.is_none() || self.device.tx.send(DeviceCmd::StopRecording).is_err() {
            return;
        }
        let end = Instant::now() + Duration::from_secs(3);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.device.rx.recv_timeout(left) {
                Ok(DeviceMsg::Recorded(_)) | Err(_) => return,
                Ok(_) => {}
            }
        }
    }
}

impl eframe::App for OscApp {
    /// Called by eframe every 30 s and when the window closes.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.config());
        eframe::set_value(storage, REFERENCE_KEY, &self.reference);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_device();
        self.handle_shortcuts(ui.ctx());
        self.save_image(ui.ctx());

        #[allow(deprecated)]
        egui::TopBottomPanel::top("topbar").show_inside(ui, |ui| {
            ui.horizontal(|ui| self.top_bar(ui));
        });

        #[allow(deprecated)]
        egui::SidePanel::left("controls")
            .exact_size(220.0)
            .show_inside(ui, |ui| {
                // Outside the scroll area, so always in view
                #[allow(deprecated)]
                egui::TopBottomPanel::bottom("support")
                    .show_separator_line(false)
                    .exact_size(support::PANEL_HEIGHT)
                    .show_inside(ui, |ui| {
                        ui.add_space(6.0);
                        self.support.show(ui);
                    });
                // Always visible, also when the sections do not fit
                if self.mask.is_some() {
                    #[allow(deprecated)]
                    egui::TopBottomPanel::bottom("mask result").show_inside(ui, |ui| {
                        let Results { tested, failed, .. } = self.mask_results;
                        let color = if failed > 0 { egui::Color32::RED } else { egui::Color32::GREEN };
                        ui.colored_label(color, format!("Mask: {failed} of {tested} wrong"))
                            .on_hover_text("Screens tested; they overlap, so that nothing is skipped");
                    });
                }
                // The top bar has no room for this.
                if self.saved.is_some() {
                    #[allow(deprecated)]
                    egui::TopBottomPanel::bottom("saved").show_inside(ui, |ui| self.saved_message(ui));
                }
                // With a mouse a slightly unsteady click would move the panel.
                let drag = ui.input(|i| i.has_touch_screen());
                egui::ScrollArea::vertical()
                    .scroll_source(ScrollSource { drag, ..ScrollSource::ALL })
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        self.controls_panel(ui);
                    });
            });

        if let Some(replay) = &mut self.replay {
            // Measuring and recording go on meanwhile.
            let open = match replay {
                Ok(replay) => replay.show(ui, CH_NAMES, CH_COLORS),
                Err(e) => {
                    ui.colored_label(egui::Color32::RED, format!("Cannot open {e}"));
                    !ui.button("✖ Close").clicked()
                }
            };
            if !open {
                self.replay = None;
            }
        } else if self.raw_log_enabled {
            self.raw_log_panel(ui);
        } else {
            if self.spectrum_on {
                self.update_spectra();
                let half = ui.available_height() / 2.0;
                #[allow(deprecated)]
                egui::TopBottomPanel::bottom("spectrum")
                    .resizable(true)
                    .default_size(half)
                    .show_inside(ui, |ui| self.spectrum_panel(ui));
            }
            if self.bode_on {
                #[allow(deprecated)]
                egui::TopBottomPanel::bottom("bode")
                    .resizable(true)
                    .default_size(ui.available_height() * 0.55)
                    .min_size(150.0)
                    .show_inside(ui, |ui| {
                        ui.set_min_height(ui.available_height());
                        self.bode_panel(ui);
                    });
            }
            if self.statistics_on {
                #[allow(deprecated)]
                egui::TopBottomPanel::bottom("statistics").show_inside(ui, |ui| self.statistics_panel(ui));
            }
            if self.trend_on {
                #[allow(deprecated)]
                egui::TopBottomPanel::bottom("trend")
                    .resizable(true)
                    .default_size(ui.available_height() * 0.45)
                    .min_size(120.0)
                    .show_inside(ui, |ui| {
                        // Otherwise the panel shrinks to its contents, a little every frame.
                        ui.set_min_height(ui.available_height());
                        self.trend_panel(ui);
                    });
            }
            if self.uart_on.contains(&true) {
                #[allow(deprecated)]
                egui::TopBottomPanel::bottom("serial")
                    .resizable(true)
                    .default_size(150.0)
                    .show_inside(ui, |ui| self.uart_panel(ui));
            }
            if self.cursors_on && !self.xy_on {
                #[allow(deprecated)]
                egui::TopBottomPanel::bottom("cursors").show_inside(ui, |ui| self.cursor_readout(ui));
            }
            if !self.running && self.rolling().is_none() && self.history.len() > 0 {
                #[allow(deprecated)]
                egui::TopBottomPanel::bottom("history").show_inside(ui, |ui| self.history_panel(ui));
            }
            if self.xy_on {
                self.xy_panel(ui);
            } else {
                self.waveform_panel(ui);
            }
        }

        // Recording goes on in the device thread, but its messages must be read.
        let pause = if crate::display::is_off() { 1000 } else { 33 };
        ui.ctx().request_repaint_after(Duration::from_millis(pause));
    }
}

impl OscApp {
    // ── Message handling ────────────────────────────────────────────────────

    fn poll_device(&mut self) {
        let mut new_samples = false;
        while let Ok(msg) = self.device.rx.try_recv() {
            match msg {
                DeviceMsg::Connected { path } => {
                    self.status = Status::Connected;
                    let simulation = simulator::simulation(&path);
                    if simulation != self.simulation {
                        self.simulation = simulation;
                        self.clear();
                        self.history.clear();
                        self.trend = Trend::default();
                    }
                    // The drive letter can change after a lost connection.
                    if !self.available_devices.contains(&path)
                        && let Some(selected) = self.available_devices.get_mut(self.selected_device)
                    {
                        selected.clone_from(&path);
                    }
                    self.status_msg = path;
                    // The scope cannot report its settings, so impose ours.
                    self.apply_settings();
                }
                DeviceMsg::Reconnecting { error } => {
                    self.status = Status::Reconnecting;
                    self.status_msg = error;
                }
                DeviceMsg::Disconnected { error } => {
                    self.status =
                        if error.is_some() { Status::Error } else { Status::Disconnected };
                    self.status_msg = error.unwrap_or_default();
                }
                DeviceMsg::Samples(chunk, settings) => {
                    // After a change, samples with the old settings can still
                    // come: they have another scale. If the scope refused the
                    // settings there is a warning about the scale instead.
                    let current = settings == Some(self.settings()) || self.write_error.is_some();
                    if settings == Some(self.settings()) {
                        self.sweep_samples(&chunk);
                    }
                    if self.running && current {
                        self.handle_samples(&chunk);
                        new_samples = true;
                    }
                }
                DeviceMsg::Applied { .. } => {
                    // Older samples have another scale. When stopped, the
                    // recording stays on screen until new samples arrive.
                    self.outdated = true;
                    if self.running {
                        self.clear();
                    }
                    self.write_error = None;
                }
                DeviceMsg::WriteFailed(e) => self.write_error = Some(e),
                DeviceMsg::Recording { path, seconds } => self.recording = Some((path, seconds)),
                DeviceMsg::Recorded(result) => {
                    self.recording = None;
                    self.saved = Some(result);
                }
                DeviceMsg::Gap { too_slow } => {
                    self.gap_count += 1;
                    self.too_slow_count += u64::from(too_slow);
                    self.part += 1;
                    self.interrupt_uart();
                    if let Some(sweep) = &mut self.sweep {
                        sweep.interrupt();
                    }
                    // Do not join samples from before and after the gap.
                    // A slow recording is too valuable for that: it only
                    // loses a moment.
                    if self.running {
                        if self.slow.is_empty() {
                            self.unmeasured = 0;
                            self.ch1_buf.clear();
                            self.ch2_buf.clear();
                        }
                    } else {
                        self.outdated = true;
                    }
                }
                DeviceMsg::RawBytes(bytes) => {
                    if self.raw_log_enabled {
                        let hex: String =
                            bytes.iter().map(|b| format!("{b:02X} ")).collect();
                        self.raw_log.push_back(hex.trim_end().to_string());
                        if self.raw_log.len() > 500 {
                            self.raw_log.pop_front();
                        }
                    }
                }
                DeviceMsg::DeviceList(devices) => {
                    self.available_devices = devices;
                    if self.selected_device >= self.available_devices.len() {
                        self.selected_device =
                            self.available_devices.len().saturating_sub(1);
                    }
                }
            }
        }
        if new_samples {
            self.update_measurements();
        }
        self.run_sweep();
    }

    fn start_sweep(&mut self) {
        self.bode_message = None;
        self.bode_points.clear();
        self.timebase_before_sweep = self.timebase_idx;
        self.generator = self.simulation.is_none().then(|| Generator::open(&self.bode.port));
        self.sweep = Some(Sweep::new(&self.bode, protocol::VOLTS_PER_DIV[self.ch2_volt_idx].1 * self.probe[1]));
    }

    fn run_sweep(&mut self) {
        let Some(sweep) = &mut self.sweep else { return };
        let mut failure = None;
        if let Some(reply) = self.generator.as_ref().and_then(Generator::reply) {
            match reply {
                Ok(hz) => sweep.started(hz, Instant::now()),
                Err(e) => failure = Some(e),
            }
        }
        if self.status != Status::Connected {
            failure = Some("the scope was disconnected".into());
        } else if sweep.progress().0 > 0 && sweep.timebase().is_some() && self.write_error.is_some() {
            failure = Some("the scope refused the settings".into());
        }
        match sweep.step(Instant::now()) {
            Step::Wait => {}
            Step::Set { hz, timebase } => {
                if let Some(generator) = &self.generator {
                    generator.set(hz);
                } else {
                    let _ = self.device.tx.send(DeviceCmd::SetFrequency(f64::from(hz)));
                    sweep.started(f64::from(hz), Instant::now());
                }
                self.set_timebase(timebase);
            }
            Step::Done => return self.end_sweep(None),
            Step::Failed(e) => failure = failure.or(Some(e)),
        }
        if let Some(e) = failure {
            self.end_sweep(Some(format!("Stopped: {e}")));
        }
    }

    fn end_sweep(&mut self, failure: Option<String>) {
        let Some(sweep) = self.sweep.take() else { return };
        match self.generator.take() {
            Some(generator) => generator.set(1000),
            None => {
                let _ = self.device.tx.send(DeviceCmd::SetFrequency(1000.0));
            }
        }
        self.set_timebase(self.timebase_before_sweep);
        let mut text: Vec<String> = failure.into_iter().collect();
        for (ch, &count) in sweep.skipped_out_of_range.iter().enumerate() {
            if count > 0 {
                text.push(format!("{} out of range at {count} frequencies: choose a higher V/DIV", CH_NAMES[ch]));
            }
        }
        if sweep.too_small > 0 {
            text.push(format!("signal too small at {} frequencies", sweep.too_small));
        }
        self.bode_message = (!text.is_empty()).then(|| text.join(". "));
        self.bode_points = sweep.points;
    }

    fn sweep_samples(&mut self, chunk: &Chunk) {
        let Some(sweep) = &mut self.sweep else { return };
        if sweep.timebase() != Some(self.timebase_idx) {
            return;
        }
        let over = [
            chunk.samples.iter().any(|s| protocol::is_out_of_range(s.0)),
            chunk.samples.iter().any(|s| protocol::is_out_of_range(s.1)),
        ];
        // In volts, whatever the units on screen are: the ratio must have none.
        let volts = |sample, ch, idx| protocol::adc_to_volts(sample, ch, idx, self.probe[ch]);
        let samples = chunk.samples.iter().map(|s| [volts(s.0, 0, self.ch1_volt_idx), volts(s.1, 1, self.ch2_volt_idx)]);
        let dt = protocol::sample_step(self.timebase_idx, chunk.pairs_per_screen);
        sweep.add(samples, over, dt, chunk.burst, Instant::now());
    }

    fn update_measurements(&mut self) {
        self.spectra_valid = false;
        self.ch1_vpp = vpp(&self.ch1_buf).unwrap_or(0.0);
        self.ch2_vpp = vpp(&self.ch2_buf).unwrap_or(0.0);
        let dt = self.sample_dt;
        let min_vpp = [0, 1].map(|ch| FREQUENCY_MIN_DIVS * self.volts_per_div(ch));
        let count = FREQUENCY_SCREENS * self.pairs_per_screen;
        let from = self.ch1_buf.len().saturating_sub(count);
        self.cycles = [
            Cycles::find(&self.ch1_buf.make_contiguous()[from..], dt, min_vpp[0]),
            Cycles::find(&self.ch2_buf.make_contiguous()[from..], dt, min_vpp[1]),
        ];
        // Contiguous since the lines above
        self.edges = [
            EdgeTimes::find(&self.ch1_buf.as_slices().0[from..], dt, min_vpp[0]),
            EdgeTimes::find(&self.ch2_buf.as_slices().0[from..], dt, min_vpp[1]),
        ];
        let buffers = [&self.ch1_buf, &self.ch2_buf];
        self.averages = buffers.map(|b| average(b, self.pairs_per_screen));
        for (ch, buf) in buffers.into_iter().enumerate() {
            // Whole periods if there are any, otherwise the newest screen
            self.rms[ch] = self.cycles[ch].map_or_else(
                || measure::rms(buf.iter().rev().take(self.pairs_per_screen).copied()),
                |c| c.rms,
            );
        }
        self.update_math();
    }

    fn update_math(&mut self) {
        self.math_trace.clear();
        self.math_summary = None;
        if !self.math_on {
            return;
        }
        self.math_trace = self.math.trace(&self.shown, self.sample_dt);
        let peak = self.math_trace.iter().fold(0f32, |m, v| m.max(v.abs()));
        self.math_fitted = Some(math::automatic_scale(peak, self.math_fitted));
        let min_vpp = FREQUENCY_MIN_DIVS * self.math_per_div();
        self.math_summary = if self.math.operation.has_source() {
            // These depend on where the screen starts and ends.
            let values = &self.math_trace[self.math.measured(self.math_trace.len(), self.sample_dt)];
            Summary::new(values, values.len(), self.sample_dt, min_vpp)
        } else {
            let from = self.ch1_buf.len().saturating_sub(FREQUENCY_SCREENS * self.pairs_per_screen);
            let samples: Vec<_> = self.ch1_buf.iter().copied().zip(self.ch2_buf.iter().copied()).skip(from).collect();
            let values = self.math.trace(&samples, self.sample_dt);
            Summary::new(&values, self.pairs_per_screen, self.sample_dt, min_vpp)
        };
    }

    fn settings(&self) -> Settings {
        Settings {
            time_idx: protocol::device_time_idx(self.timebase_idx),
            ch1_volt_idx: self.ch1_volt_idx,
            ch2_volt_idx: self.ch2_volt_idx,
            selected: self.range_channel,
        }
    }

    fn apply_settings(&self) {
        let _ = self.device.tx.send(DeviceCmd::Apply(self.settings()));
    }

    fn trigger_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.trig_mode, TriggerMode::Off, "Off");
            ui.selectable_value(&mut self.trig_mode, TriggerMode::Auto, "Auto");
            ui.selectable_value(&mut self.trig_mode, TriggerMode::Normal, "Normal");
        });
        if self.trig_mode == TriggerMode::Off {
            return;
        }
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.trig_channel, 0, "CH1");
            ui.radio_value(&mut self.trig_channel, 1, "CH2");
        });
        let before = self.trig_kind;
        egui::ComboBox::from_id_salt("trigger kind")
            .width(170.0)
            .selected_text(self.trig_kind.name())
            .show_ui(ui, |ui| {
                for kind in TriggerKind::ALL {
                    ui.selectable_value(&mut self.trig_kind, kind, kind.name());
                }
            });
        if before == TriggerKind::Edge && self.trig_kind != before {
            // These are rare: Auto would replace them after half a second.
            self.trig_mode = TriggerMode::Normal;
        }
        if self.trig_kind != TriggerKind::Timeout {
            let names = match self.trig_kind {
                TriggerKind::Edge => ["Rising", "Falling"],
                _ => ["High", "Low"],
            };
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.trig_edge, Edge::Rising, names[0]);
                ui.radio_value(&mut self.trig_edge, Edge::Falling, names[1]);
            });
        }
        if self.trig_kind.has_time() {
            ui.add(
                egui::Slider::new(&mut self.trig_time, TRIGGER_TIMES)
                    .logarithmic(true)
                    .custom_formatter(|v, _| measure::short(v, "s"))
                    .custom_parser(measure::parse_time),
            );
        }
        let unit = &self.units[self.trig_channel];
        let (middle, limit) = (unit.of_volts(0.0), 4.0 * self.volts_per_div(self.trig_channel));
        let range = middle - limit..=middle + limit;
        ui.add(egui::Slider::new(&mut self.trig_level, range.clone()).text(&unit.name));
        if self.trig_kind == TriggerKind::Runt {
            ui.add(egui::Slider::new(&mut self.trig_second_level, range).text(&unit.name))
                .on_hover_text("A runt crosses one of the two levels but not the other");
        }
        if self.trig_kind == TriggerKind::Edge || self.rolling().is_some() {
            return;
        }
        let bursts = TIME_PER_DIV[self.timebase_idx].seconds < 0.000_15;
        let warning = |ui: &mut egui::Ui, text: String| ui.colored_label(egui::Color32::YELLOW, text);
        if self.trig_kind.has_time() {
            let longest = if bursts { self.pairs_per_screen } else { BUF_CAP - 4 * self.pairs_per_screen };
            let [shortest, longest] = [2, longest].map(|n| n as f64 * self.sample_dt);
            if self.trig_time < shortest {
                warning(ui, format!("At this Time/DIV at least {}", measure::short(shortest, "s")));
            } else if self.trig_time > longest {
                warning(ui, format!("At this Time/DIV at most {}", measure::short(longest, "s")));
            }
        }
        if bursts {
            warning(ui, "Can miss some: at 0.1 ms/DIV and shorter there are gaps".into());
        }
        if self.trig_counted.is_some() && self.trig_found > 0 {
            let at = crate::clock::time(self.trig_found_at as f64, 0);
            ui.label(format!("Found: {}, last {at}", self.trig_found));
        } else {
            ui.label("Found: 0");
        }
    }

    fn trigger(&self) -> Trigger {
        let time = self.trig_time / self.sample_dt;
        Trigger {
            kind: match self.trig_kind {
                TriggerKind::Edge => Kind::Edge,
                TriggerKind::ShortPulse => Kind::Pulse { shorter: true, than: time },
                TriggerKind::LongPulse => Kind::Pulse { shorter: false, than: time },
                TriggerKind::Runt => Kind::Runt { other: self.trig_second_level },
                TriggerKind::Timeout => Kind::Timeout { after: time },
            },
            level: self.trig_level,
            hysteresis: 0.15 * self.volts_per_div(self.trig_channel),
            edge: self.trig_edge,
        }
    }

    fn probe_selector(&mut self, ui: &mut egui::Ui, channel: usize) {
        let before = self.probe[channel];
        ui.horizontal(|ui| {
            ui.label("Probe");
            // A recording has one scale from start to end.
            ui.add_enabled_ui(self.recording.is_none(), |ui| {
                ui.radio_value(&mut self.probe[channel], 1.0, "1×");
                ui.radio_value(&mut self.probe[channel], 10.0, "10×");
            });
        });
        if self.probe[channel] != before {
            self.clear(); // the stored voltages have the old scale
            self.trend = Trend::default();
            self.history.clear();
        }
    }

    fn unit_controls(&mut self, ui: &mut egui::Ui) {
        for ch in 0..2 {
            let mut unit = self.units[ch].clone();
            // A recording has one scale from start to end.
            ui.add_enabled_ui(self.recording.is_none(), |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(CH_COLORS[ch], CH_NAMES[ch]);
                    egui::ComboBox::from_id_salt(("unit", ch))
                        .height(400.0)
                        .width(130.0)
                        .selected_text(unit.preset().unwrap_or("Own"))
                        .show_ui(ui, |ui| {
                            for (title, name, sensitivity, zero) in units::PRESETS {
                                ui.selectable_value(&mut unit, Unit::new(name, sensitivity, zero), title);
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label("Unit");
                    let field = ui.add(egui::TextEdit::singleline(&mut unit.name).desired_width(50.0));
                    if field.changed() {
                        unit.name = units::clean(&unit.name);
                    }
                    let one = format!("mV per {}", unit.name);
                    ui.add(egui::DragValue::new(&mut unit.sensitivity).speed(1.0).max_decimals(3)).on_hover_text(&one);
                    ui.label(one);
                });
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut unit.zero).speed(1.0).max_decimals(3));
                    ui.label(format!("mV at 0 {}", unit.name)).on_hover_text("Voltage at the probe tip");
                });
            });
            if unit != self.units[ch] && unit.is_usable() {
                self.set_unit(ch, unit);
            }
        }
    }

    fn set_unit(&mut self, ch: usize, unit: Unit) {
        let before = std::mem::replace(&mut self.units[ch], unit);
        let unit = &self.units[ch];
        if (before.sensitivity, before.zero) == (unit.sensitivity, unit.zero) {
            return; // only another name
        }
        let convert = |v: f32| unit.convert(v, &before);
        if self.trig_channel == ch {
            self.trig_level = convert(self.trig_level);
            self.trig_second_level = convert(self.trig_second_level);
        }
        if let Some(reference) = &mut self.reference {
            reference.convert(ch, convert);
        }
        self.mask = None; // made again from the reference
        self.math_scale = None;
        self.math_fitted = None;
        self.clear();
        self.history.clear();
        self.trend = Trend::default();
    }

    fn unit_names(&self) -> [&str; 2] {
        [&self.units[0].name, &self.units[1].name]
    }

    fn clear(&mut self) {
        self.ch1_buf.clear();
        self.ch2_buf.clear();
        self.outdated = false;
        self.slow.clear();
        self.shown.clear();
        self.outside.clear();
        self.waiting_for_image = None;
        self.mask_chooser = Chooser::default();
        self.spectra_valid = false;
        self.cycles = [None; 2];
        self.edges = [EdgeTimes::default(); 2];
        self.averages = [0.0; 2];
        self.rms = [0.0; 2];
        self.math_trace.clear();
        self.math_summary = None;
        self.ch1_vpp = 0.0;
        self.ch2_vpp = 0.0;
        self.triggered = false;
        self.last_trigger = None;
        self.trig_counted = None;
        self.sample_count = 0;
        self.history_at = None;
        self.run += 1;
        self.clear_combined();
        self.interrupt_uart();
        self.uart_level = [None; 2];
        self.uart_logs.iter_mut().for_each(|l| l.recent.clear());
        self.statistics = Statistics::default();
        self.trend.interrupt();
        self.unmeasured = 0;
        self.gap_count = 0;
        self.too_slow_count = 0;
    }

    fn handle_samples(&mut self, chunk: &Chunk) {
        if self.outdated {
            self.clear();
        }
        let average = self.rolling();
        self.set_scale(if average.is_some() { slow::POINTS_PER_SCREEN } else { chunk.pairs_per_screen });
        if chunk.burst {
            // A separate recording: do not join it to the previous one.
            self.part += 1;
            self.unmeasured = 0;
            self.ch1_buf.clear();
            self.ch2_buf.clear();
        }
        let [p1, p2] = self.probe;
        self.out_of_range = [
            chunk.samples.iter().any(|s| protocol::is_out_of_range(s.0)),
            chunk.samples.iter().any(|s| protocol::is_out_of_range(s.1)),
        ];
        self.sample_count += chunk.samples.len() as u64;
        let before = self.ch1_buf.len();
        for &(ch1, ch2) in &chunk.samples {
            let [u1, u2] = &self.units;
            let volts = (
                u1.of_volts(protocol::adc_to_volts(ch1, 0, self.ch1_volt_idx, p1)),
                u2.of_volts(protocol::adc_to_volts(ch2, 1, self.ch2_volt_idx, p2)),
            );
            let point = match average {
                Some(average) => self.slow.push(volts, average),
                None => Some(volts),
            };
            if let Some((v1, v2)) = point {
                self.push_sample(v1, v2);
            }
        }
        self.update_statistics();
        if average.is_none() {
            self.read_uart(chunk.samples.len(), chunk.burst);
        }
        if average.is_some() {
            if self.ch1_buf.len() != before || self.ch1_buf.len() == BUF_CAP {
                self.update_view(1, false);
            }
        } else {
            self.history.set_scale(self.history_scale());
            self.update_view(chunk.samples.len(), chunk.burst);
            if !self.running {
                self.remember_shown(); // stopped by Single or by the mask
            }
        }
    }

    /// Samples are missing: a character can be cut in two.
    fn interrupt_uart(&mut self) {
        self.decoders.iter_mut().for_each(uart::Decoder::reset);
        self.uart_logs.iter_mut().for_each(uart::Log::gap);
    }

    /// Reads serial text from the newest `added` samples.
    fn read_uart(&mut self, added: usize, burst: bool) {
        for ch in (0..2).filter(|&ch| self.uart_on[ch]) {
            let min_vpp = FREQUENCY_MIN_DIVS * self.volts_per_div(ch);
            let samples = &*[&mut self.ch1_buf, &mut self.ch2_buf][ch].make_contiguous();
            if let Some(level) = middle(samples, min_vpp) {
                self.uart_level[ch] = Some(level);
            }
            let Some(level) = self.uart_level[ch] else {
                continue;
            };
            if burst {
                self.uart_logs[ch].gap();
            }
            let new = &samples[samples.len().saturating_sub(added)..];
            let first = self.sample_count - new.len() as u64;
            let found = self.decoders[ch].push(first, new, self.sample_dt, level, self.uart, burst);
            self.uart_logs[ch].add(found);
        }
    }

    fn uart_controls(&mut self, ui: &mut egui::Ui) {
        let before = (self.uart_on, self.uart);
        ui.horizontal(|ui| {
            ui.label("Read");
            for (on, name) in self.uart_on.iter_mut().zip(CH_NAMES) {
                ui.checkbox(on, name);
            }
        });
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("baud")
                .width(70.0)
                .selected_text(self.uart.baud.to_string())
                .show_ui(ui, |ui| {
                    for baud in uart::BAUD_RATES {
                        ui.selectable_value(&mut self.uart.baud, baud, baud.to_string());
                    }
                });
            ui.label("baud");
            if ui.button("Detect").on_hover_text("Finds the speed; text must be coming in").clicked() {
                self.detect_baud();
            }
        });
        if self.uart_unclear {
            ui.colored_label(egui::Color32::YELLOW, "Speed not found");
        }
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.uart.bits, 8, "8 bits");
            ui.radio_value(&mut self.uart.bits, 7, "7 bits");
        });
        egui::ComboBox::from_id_salt("parity")
            .selected_text(self.uart.parity.name())
            .show_ui(ui, |ui| {
                for parity in uart::Parity::ALL {
                    ui.selectable_value(&mut self.uart.parity, parity, parity.name());
                }
            });
        ui.checkbox(&mut self.uart.inverted, "Inverted")
            .on_hover_text("For RS-232: there the line is low when nothing is sent");
        if before != (self.uart_on, self.uart) {
            self.uart_unclear = false;
            self.interrupt_uart();
            self.uart_logs.iter_mut().for_each(uart::Log::restart);
        }
        if !self.uart_on.contains(&true) {
            return;
        }
        let warning = |ui: &mut egui::Ui, text: &str| ui.colored_label(egui::Color32::YELLOW, text);
        if self.rolling().is_some() || 1.0 / (f64::from(self.uart.baud) * self.sample_dt) < uart::MIN_SAMPLES_PER_BIT {
            warning(ui, "Too few samples per bit: choose a shorter Time/DIV");
        } else if TIME_PER_DIV[self.timebase_idx].seconds < 0.000_15 {
            warning(ui, "Only parts of the text: at 0.1 ms/DIV and shorter the scope misses a lot in between");
        }
    }

    fn detect_baud(&mut self) {
        let found = [0, 1].into_iter().filter(|&ch| self.uart_on[ch]).find_map(|ch| {
            let samples = &*[&mut self.ch1_buf, &mut self.ch2_buf][ch].make_contiguous();
            uart::detect(samples.iter(), self.sample_dt, self.uart_level[ch]?)
        });
        match found {
            Some(baud) => self.uart.baud = baud,
            None => self.uart_unclear = true,
        }
    }

    fn uart_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Serial text");
            ui.selectable_value(&mut self.uart_hex, false, "Text");
            ui.selectable_value(&mut self.uart_hex, true, "Hex");
            if ui.button("Clear").clicked() {
                self.uart_logs = Default::default();
            }
        });
        let channels: Vec<usize> = (0..2).filter(|&ch| self.uart_on[ch]).collect();
        ui.columns(channels.len(), |columns| {
            for (ui, &ch) in columns.iter_mut().zip(&channels) {
                let log = &self.uart_logs[ch];
                let mut save = false;
                ui.horizontal(|ui| {
                    ui.colored_label(CH_COLORS[ch], CH_NAMES[ch]);
                    ui.label(format!("{} characters", log.characters));
                    if log.wrong > 0 {
                        ui.colored_label(egui::Color32::RED, format!("{} wrong", log.wrong))
                            .on_hover_text("Check the baud rate, the bits and the parity");
                    }
                    save = ui.add_enabled(!log.is_empty(), egui::Button::new("Save TXT")).clicked();
                });
                egui::ScrollArea::vertical()
                    .id_salt(("serial", ch))
                    .auto_shrink(false)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        let text = log.text(self.uart_hex, UART_SHOWN);
                        ui.add(egui::Label::new(egui::RichText::new(text).monospace()).wrap());
                    });
                if save {
                    let text = log.text(self.uart_hex, usize::MAX);
                    self.save_file(&format!("ch{}", ch + 1), "txt", text.as_bytes());
                }
            }
        });
    }

    /// Measures every new whole screen.
    fn update_statistics(&mut self) {
        let screen = self.pairs_per_screen;
        let min_vpp = [0, 1].map(|ch| FREQUENCY_MIN_DIVS * self.volts_per_div(ch));
        let math_min_vpp = FREQUENCY_MIN_DIVS * self.math_per_div();
        while self.unmeasured >= screen {
            let start = self.ch1_buf.len() - self.unmeasured;
            let ch1 = &self.ch1_buf.make_contiguous()[start..start + screen];
            let ch2 = &self.ch2_buf.make_contiguous()[start..start + screen];
            let values = [0, 1].map(|ch| measure_screen([ch1, ch2][ch], self.sample_dt, min_vpp[ch]));
            let math = self.math_on.then(|| {
                let samples: Vec<_> = ch1.iter().copied().zip(ch2.iter().copied()).collect();
                let trace = self.math.trace(&samples, self.sample_dt);
                let measured = &trace[self.math.measured(trace.len(), self.sample_dt)];
                measure_screen(measured, self.sample_dt, math_min_vpp)
            });
            self.statistics.add_screen(values);
            let duration = screen as f64 * self.sample_dt;
            self.trend.add(self.started.elapsed().as_secs_f64(), duration, [Some(values[0]), Some(values[1]), math]);
            self.unmeasured -= screen;
        }
    }

    /// At timebases slower than those of the scope the recording rolls over the
    /// screen without trigger. Returns the base values per point.
    fn rolling(&self) -> Option<usize> {
        TIME_PER_DIV[self.timebase_idx].average
    }

    fn set_scale(&mut self, pairs_per_screen: usize) {
        self.pairs_per_screen = pairs_per_screen;
        self.sample_dt = if self.rolling().is_some() {
            X_DIVS as f64 * TIME_PER_DIV[self.timebase_idx].seconds / pairs_per_screen as f64
        } else {
            protocol::sample_step(self.timebase_idx, pairs_per_screen)
        };
    }

    /// Shows a slow recording at the slow timebase that was just chosen.
    fn rescale_slow(&mut self, average: usize) {
        if self.slow.is_empty() {
            return;
        }
        let (ch1, ch2): (Vec<f32>, Vec<f32>) = self.slow.points(average).into_iter().unzip();
        // The buffers need no more than the measurements use.
        let from = ch1.len().saturating_sub(FREQUENCY_SCREENS * slow::POINTS_PER_SCREEN);
        self.ch1_buf = ch1[from..].iter().copied().collect();
        self.ch2_buf = ch2[from..].iter().copied().collect();
        self.set_scale(slow::POINTS_PER_SCREEN);
        // Screens of another length: start again.
        self.statistics = Statistics::default();
        self.unmeasured = 0;
        self.update_view(0, false);
        self.update_measurements();
    }

    /// Volts per division at the probe tip, or whatever the channel measures
    fn volts_per_div(&self, channel: usize) -> f32 {
        let idx = [self.ch1_volt_idx, self.ch2_volt_idx][channel];
        VOLTS_PER_DIV[idx].1 * self.probe[channel] * self.units[channel].per_volt().abs()
    }

    /// Units per division of the math channel
    fn math_per_div(&self) -> f32 {
        self.math_scale.unwrap_or_else(|| self.automatic_math_per_div())
    }

    fn automatic_math_per_div(&self) -> f32 {
        match self.math.operation {
            // Twice that of the least sensitive channel always fits, also when
            // the channels are opposite.
            Operation::Difference | Operation::Sum => 2.0 * self.volts_per_div(0).max(self.volts_per_div(1)),
            Operation::LowPass => self.volts_per_div(self.math.source),
            _ => self.math_fitted.unwrap_or(1.0),
        }
    }

    /// Chooses what to show after `added` new samples.
    fn update_view(&mut self, added: usize, burst: bool) {
        self.update_mask();
        let screen = self.pairs_per_screen;
        let rolling = self.rolling().is_some();
        let trigger = self.trigger();
        // All new samples, plus what is needed around an event and before it.
        let from = self.ch1_buf.len().saturating_sub(added + 2 * screen + trigger.history());
        let ch1 = &self.ch1_buf.make_contiguous()[from..];
        let ch2 = &self.ch2_buf.make_contiguous()[from..];

        // All new triggered screens, the newest last
        let mut views: Vec<View> = if rolling || self.trig_mode == TriggerMode::Off {
            Vec::new()
        } else {
            let source = [ch1, ch2][self.trig_channel];
            if burst {
                trigger.view_burst(source).into_iter().collect()
            } else {
                trigger.views_stream(source, screen).collect()
            }
        };
        // The samples of one screen take slightly longer than its divisions. Keep
        // the crossing in the middle of the divisions.
        let width = X_DIVS as f64 * TIME_PER_DIV[self.timebase_idx].seconds / self.sample_dt;
        for view in &mut views {
            view.x0 += (width - screen as f64) / 2.0;
        }
        let found = views.last().copied();
        if found.is_some() {
            self.last_trigger = Some(Instant::now());
        }
        let first = self.sample_count.saturating_sub(ch1.len() as u64);
        if self.trig_counted != Some(trigger) {
            self.trig_counted = Some(trigger);
            self.trig_found = 0;
            self.trig_found_position = f64::NEG_INFINITY;
        }
        let mut new = Vec::new();
        for view in &views {
            // The same event comes back in every piece while it is in the window.
            let position = (first + view.start as u64) as f64 + width / 2.0 - view.x0;
            if position > self.trig_found_position + 1.0 {
                self.trig_found += 1;
                new.push(*view);
                self.trig_found_position = position;
                self.trig_found_at = crate::clock::local(std::time::SystemTime::now());
            }
        }
        // At fast timebases not every recording contains an edge. Holding the
        // last one for a moment keeps the picture from jumping.
        let hold = self.last_trigger.is_some_and(|t| t.elapsed() < AUTO_HOLD);
        let keep = found.is_none() && !rolling && match self.trig_mode {
            TriggerMode::Off => false,
            TriggerMode::Auto => hold,
            TriggerMode::Normal => true,
        };
        self.triggered = found.is_some() || (keep && hold);
        if keep {
            return;
        }

        let samples = |view: View| -> Vec<(f32, f32)> {
            let range = view.start..view.start + view.len;
            ch1[range.clone()].iter().copied().zip(ch2[range].iter().copied()).collect()
        };
        let mut faults = Vec::new();
        if let Some(mask) = &self.mask {
            let enabled = [self.ch1_enabled, self.ch2_enabled];
            for v in &views {
                let start = first + v.start as u64;
                if !burst && !self.mask_chooser.wanted(start) {
                    continue;
                }
                let samples = samples(*v);
                let seconds = (v.x0 - width / 2.0) * self.sample_dt;
                if let Some(outside) = mask.test(&samples, seconds, self.sample_dt, enabled) {
                    self.mask_chooser.tested(start, v.len, !outside.is_empty());
                    self.mask_results.tested += 1;
                    if !outside.is_empty() {
                        self.mask_results.failed += 1;
                        faults.push((samples, v.x0, Some(start), outside));
                        if self.mask_stop {
                            break;
                        }
                    }
                }
            }
        }
        // Screens for the history: edges without overlap, rare events all, and faults
        if !rolling {
            let mut end = self.history.end(self.run);
            let mut kept = Vec::new();
            if found.is_none() {
                let total = first + ch1.len() as u64;
                for start in history::successive(end, first, total, screen) {
                    let view = View { start: (start - first) as usize, len: screen, x0: 0.0 };
                    kept.push((start, samples(view), 0.0));
                }
            }
            for v in new {
                let start = first + v.start as u64;
                if self.trig_kind != TriggerKind::Edge || start >= end {
                    kept.push((start, samples(v), v.x0));
                    end = start + v.len as u64;
                }
            }
            for (samples, x0, start, _) in &faults {
                if let Some(start) = *start && !kept.iter().any(|k| k.0 == start) {
                    kept.push((start, samples.clone(), *x0));
                }
            }
            kept.sort_by_key(|k| k.0);
            if self.mask_stop && let Some((_, _, Some(fault), _)) = faults.first() {
                kept.retain(|k| k.0 <= *fault); // that is where it stops
            }
            for (start, samples, x0) in kept {
                let (run, part, at) = (self.run, self.part, SystemTime::now());
                self.history.add(history::Screen { start, samples, x0, run, part, at });
            }
        }
        let view = found.unwrap_or_else(|| View::newest(ch1.len(), screen));
        // The picture of a fault comes a moment later.
        let hold = self.waiting_for_image.is_some_and(|t| t.elapsed() < IMAGE_TIMEOUT);
        let held = hold.then(|| (self.shown.clone(), self.shown_x0, self.shown_start));
        (self.shown, self.shown_x0) = (samples(view), view.x0);
        self.shown_start = Some(first + view.start as u64);

        if self.average_of > 1 || self.persistence != Persistence::Off {
            let screens = views
                .into_iter()
                .map(|v| Screen { start: first + v.start as u64, samples: samples(v), x0: v.x0 })
                .collect();
            self.combine(screens, width, burst);
        }
        if let Some(held) = held {
            (self.shown, self.shown_x0, self.shown_start) = held;
        } else {
            self.outside.clear();
            // Of several at once the first one: with Stop on, that is the fault.
            if let Some((samples, x0, start, outside)) = faults.into_iter().next() {
                self.shown_start = start;
                self.mask_failed(samples, x0, outside);
            }
        }
        if self.triggered && self.single {
            self.single = false;
            self.running = false;
        }
    }

    fn history_scale(&self) -> (Settings, [f32; 2], Option<&'static str>) {
        (self.settings(), self.probe, self.simulation)
    }

    /// Makes the screen at which the measurement stopped the last one of the history.
    fn remember_shown(&mut self) {
        // Nothing new since Run was pressed or the settings changed
        if self.outdated || self.history_at.is_some() {
            return;
        }
        // An average is not a screen by itself.
        let Some(start) = self.shown_start.filter(|_| self.rolling().is_none() && !self.shown.is_empty()) else {
            return;
        };
        if !self.history.ends_with(self.run, start) {
            let (run, part, at) = (self.run, self.part, SystemTime::now());
            self.history.add(history::Screen { start, samples: self.shown.clone(), x0: self.shown_x0, run, part, at });
        }
        self.history_at = Some(self.history.len() - 1);
    }

    /// Goes `step` screens back or forward in the history. Stops the measurement.
    fn step_history(&mut self, step: isize) {
        if self.rolling().is_some() || self.history.len() == 0 {
            return;
        }
        if self.running {
            self.toggle_running();
        }
        let last = self.history.len() - 1;
        // Without a position an average is on screen, which comes after the last one.
        let at = self.history_at.unwrap_or(last + 1);
        self.show_history(at.saturating_add_signed(step).min(last));
    }

    /// Shows a screen of the history. The measurements are then about that screen.
    fn show_history(&mut self, index: usize) {
        let Some(screen) = self.history.get(index) else {
            return;
        };
        self.history_at = Some(index);
        (self.shown, self.shown_x0) = (screen.samples.clone(), screen.x0);
        // Of an older run the characters of the serial text are gone.
        self.shown_start = (screen.run == self.run).then_some(screen.start);
        self.outside.clear();
        if let Some(mask) = self.mask.as_ref().filter(|_| self.history.has_scale(&self.history_scale())) {
            let width = X_DIVS as f64 * TIME_PER_DIV[self.timebase_idx].seconds / self.sample_dt;
            let seconds = (self.shown_x0 - width / 2.0) * self.sample_dt;
            let enabled = [self.ch1_enabled, self.ch2_enabled];
            self.outside = mask.test(&self.shown, seconds, self.sample_dt, enabled).unwrap_or_default();
        }
        (self.ch1_buf, self.ch2_buf) = self.shown.iter().copied().unzip();
        self.unmeasured = 0;
        self.outdated = true; // new samples do not continue these
        self.update_measurements();
    }

    fn history_panel(&mut self, ui: &mut egui::Ui) {
        let last = self.history.len() - 1;
        let at = self.history_at;
        let mut go = None;
        ui.horizontal(|ui| {
            ui.label("History").on_hover_text("The last screens before Stop. Also with the arrow keys");
            let mut button = |ui: &mut egui::Ui, text: &str, possible: bool, to: usize| {
                if ui.add_enabled(possible, egui::Button::new(text)).clicked() {
                    go = Some(to);
                }
            };
            button(ui, "⏮", at != Some(0), 0);
            button(ui, "◀", at != Some(0), at.map_or(last, |i| i.saturating_sub(1)));
            button(ui, "▶", at.is_some_and(|i| i < last), at.map_or(last, |i| i + 1));
            button(ui, "⏭", at != Some(last), last);
            let mut number = at.unwrap_or(last) + 1;
            ui.spacing_mut().slider_width = 200.0;
            if ui.add(egui::Slider::new(&mut number, 1..=last + 1).show_value(false)).changed() {
                go = Some(number - 1);
            }
            let Some((i, screen)) = at.and_then(|i| Some((i, self.history.get(i)?))) else {
                ui.label(format!("{} screens", last + 1));
                return;
            };
            let time = crate::clock::time(crate::clock::local(screen.at) as f64, 0);
            ui.label(format!("{} of {}, {time}", i + 1, last + 1));
            if let Some(samples) = self.history.distance(i) {
                let text = measure::with_prefix(samples * self.sample_dt, "s");
                ui.label(format!("{text} after the previous one"));
            }
        });
        if let Some(index) = go {
            self.show_history(index);
        }
    }

    /// Makes the mask again if something changed, and starts the test again then.
    fn update_mask(&mut self) {
        let possible = self.mask_on && self.trig_mode != TriggerMode::Off && self.rolling().is_none();
        let Some(reference) = self.reference.as_ref().filter(|_| possible) else {
            self.mask = None;
            return;
        };
        let margin = Margin {
            volts: [0, 1].map(|ch| self.mask_margin[0] as f32 * self.volts_per_div(ch)),
            seconds: self.mask_margin[1] * TIME_PER_DIV[self.timebase_idx].seconds,
        };
        if self.mask.as_ref().is_none_or(|m| m.margin != margin) {
            self.mask = Some(Mask::new(reference, margin));
            self.restart_mask();
        }
    }

    fn restart_mask(&mut self) {
        self.mask_results = Results::default();
        self.mask_chooser = Chooser::default();
        self.mask_saved = 0;
        self.mask_acted = None;
    }

    /// Shows a screen that is outside the mask and does what was asked for.
    fn mask_failed(&mut self, samples: Vec<(f32, f32)>, x0: f64, outside: Vec<(usize, usize)>) {
        self.mask_results.last = Some(crate::clock::local(std::time::SystemTime::now()));
        (self.shown, self.shown_x0, self.outside) = (samples, x0, outside);
        if self.mask_stop {
            self.running = false;
            self.single = false;
        }
        // With a fault in every screen there is no end to it.
        if self.mask_acted.is_some_and(|t| t.elapsed() < MASK_ACTION_INTERVAL) && !self.mask_stop {
            return;
        }
        self.mask_acted = Some(Instant::now());
        if self.mask_beep {
            mask::beep();
        }
        if self.mask_saved >= MASK_MAX_SAVED {
            return;
        }
        if self.mask_csv {
            self.save_csv("fail");
        }
        if self.mask_png {
            self.waiting_for_image = Some(Instant::now());
            self.image_requested = false;
        }
        self.mask_saved += usize::from(self.mask_csv || self.mask_png);
    }

    fn mask_controls(&mut self, ui: &mut egui::Ui) {
        if self.reference.is_none() {
            ui.label("First keep a good trace under Reference.");
            return;
        }
        let before = self.mask_on;
        ui.add_enabled_ui(self.trig_mode != TriggerMode::Off && self.rolling().is_none(), |ui| {
            ui.checkbox(&mut self.mask_on, "Test against the reference")
                .on_hover_text("Tests triggered screens only: a signal that disappears is not a fault");
        })
        .response
        .on_disabled_hover_text("Needs the trigger, which works up to 4 s/DIV");
        if self.mask_on != before {
            self.restart_mask();
        }
        let [volts, time] = &mut self.mask_margin;
        for (margin, name) in [(volts, "div in height"), (time, "div in time")] {
            ui.horizontal(|ui| {
                ui.label("±");
                ui.add(egui::DragValue::new(margin).range(MASK_MARGINS).speed(0.01).fixed_decimals(2));
                ui.label(name);
            });
        }
        ui.label("On a fault:");
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.mask_stop, "Stop");
            // There is no simple way to beep on Linux.
            if cfg!(windows) {
                ui.checkbox(&mut self.mask_beep, "Beep");
            }
        });
        ui.horizontal(|ui| {
            let help = format!("At most once per second and {MASK_MAX_SAVED} times per test");
            ui.checkbox(&mut self.mask_png, "Save PNG").on_hover_text(&help);
            ui.checkbox(&mut self.mask_csv, "Save CSV").on_hover_text(&help);
        });
        if self.mask_on {
            if let Some(last) = self.mask_results.last {
                ui.label(format!("Last fault: {}", crate::clock::time(last as f64, 0)));
            }
            if ui.button("Start again").clicked() {
                self.restart_mask();
            }
        }
    }

    /// Adds triggered screens to the average and the afterglow.
    fn combine(&mut self, screens: Vec<Screen>, width: f64, burst: bool) {
        let trigger = Some((self.trig_channel, self.trigger()));
        if screens.is_empty() || self.combined != trigger {
            self.clear_combined();
            self.combined = trigger;
        }
        let now = self.started.elapsed().as_secs_f32();
        for Screen { start, samples, x0 } in screens {
            // The same samples twice would not reduce noise.
            if !burst && start < self.combine_from {
                continue;
            }
            self.combine_from = start + samples.len() as u64;
            if self.average_of > 1 {
                self.average.add(&samples, x0, width, self.average_of);
            }
            if self.persistence != Persistence::Off {
                let samples_per_div = width / X_DIVS as f64;
                for ch in 0..2 {
                    let per_div = f64::from(self.volts_per_div(ch));
                    let points = samples.iter().enumerate().map(|(i, &(v1, v2))| {
                        ((i as f64 + x0) / samples_per_div, f64::from([v1, v2][ch]) / per_div)
                    });
                    self.afterglow[ch].add(points, now);
                    self.glow_images[ch] = None;
                }
            }
        }
        if self.average_of > 1 && self.average.count() > 0 {
            (self.shown, self.shown_x0) = self.average.samples();
            self.shown_start = None;
        }
    }

    fn clear_combined(&mut self) {
        self.average.clear();
        for glow in &mut self.afterglow {
            glow.clear();
        }
        self.glow_images = [None, None];
        self.combine_from = 0;
    }

    fn combine_screens_controls(&mut self, ui: &mut egui::Ui) {
        let before = (self.average_of, self.persistence);
        ui.add_enabled_ui(self.trig_mode != TriggerMode::Off && self.rolling().is_none(), |ui| {
            egui::ComboBox::from_label("Average")
                .selected_text(average_name(self.average_of))
                .show_ui(ui, |ui| {
                    for n in AVERAGES {
                        ui.selectable_value(&mut self.average_of, n, average_name(n));
                    }
                })
                .response
                .on_hover_text("Less noise, for a repeating signal. The measurements use the signal itself");
            let name = |p| Persistence::ALL.iter().find(|a| a.0 == p).map_or("", |a| a.1);
            egui::ComboBox::from_label("Persistence")
                .selected_text(name(self.persistence))
                .show_ui(ui, |ui| {
                    for (p, name) in Persistence::ALL {
                        ui.selectable_value(&mut self.persistence, p, name);
                    }
                })
                .response
                .on_hover_text("Earlier traces stay visible, to find rare events");
        })
        .response
        .on_disabled_hover_text("Needs the trigger, which works up to 4 s/DIV");
        if self.average_of > 1 {
            ui.label(format!("{} of {} averaged", self.average.count(), self.average_of));
        }
        if ui.button("Start again").clicked() || before != (self.average_of, self.persistence) {
            self.clear_combined();
        }
    }

    fn reference_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.shown.is_empty(), egui::Button::new("Keep this trace"))
                .on_hover_text("Stays on screen to compare with, also after closing the app")
                .clicked()
            {
                let timebase = &TIME_PER_DIV[self.timebase_idx];
                let mut description = format!(
                    "{}\n{}/DIV",
                    crate::clock::text(crate::clock::local(std::time::SystemTime::now())),
                    timebase.label
                );
                if self.simulation.is_some() {
                    description += ", simulation";
                }
                self.mask = None;
                self.reference =
                    Reference::new(&self.shown, self.shown_x0, self.sample_dt, timebase.seconds, description);
            }
            if ui.add_enabled(self.reference.is_some(), egui::Button::new("Remove")).clicked() {
                self.reference = None;
                self.mask = None;
            }
        });
        if let Some(reference) = &self.reference {
            ui.label(&reference.description);
            ui.horizontal(|ui| {
                for ch in 0..2 {
                    ui.colored_label(REFERENCE_COLORS[ch], CH_NAMES[ch]);
                }
            });
        }
    }

    fn update_glow_images(&mut self, ctx: &egui::Context) {
        for (ch, color) in CH_COLORS.into_iter().enumerate() {
            if self.persistence != Persistence::Off && self.glow_images[ch].is_none() {
                let image = self.afterglow[ch].image(color, self.persistence);
                let name = format!("afterglow {ch}");
                self.glow_images[ch] = Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR));
            }
        }
    }

    fn push_sample(&mut self, s1: f32, s2: f32) {
        self.ch1_buf.push_back(s1);
        self.ch2_buf.push_back(s2);
        self.unmeasured += 1;
        while self.ch1_buf.len() > BUF_CAP { self.ch1_buf.pop_front(); }
        while self.ch2_buf.len() > BUF_CAP { self.ch2_buf.pop_front(); }
    }

    // ── UI panels ───────────────────────────────────────────────────────────

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        if ui.small_button("🔄 Refresh").clicked() {
            let _ = self.device.tx.send(DeviceCmd::ListDevices);
        }

        let port_label = self.available_devices
            .get(self.selected_device)
            .map(|s| s.as_str())
            .unwrap_or("No scope found");

        egui::ComboBox::from_id_salt("device_combo")
            .selected_text(port_label)
            .show_ui(ui, |ui| {
                for (i, p) in self.available_devices.clone().iter().enumerate() {
                    ui.selectable_value(&mut self.selected_device, i, p);
                }
            });

        match self.status {
            Status::Disconnected | Status::Error => {
                let enabled = !self.available_devices.is_empty();
                if ui.add_enabled(enabled, egui::Button::new("Connect")).clicked() {
                    let port = self.available_devices[self.selected_device].clone();
                    let _ = self.device.tx.send(DeviceCmd::Connect(port));
                    self.status = Status::Connecting;
                }
            }
            Status::Connecting => {
                ui.spinner();
                ui.label("Connecting…");
            }
            Status::Connected | Status::Reconnecting => {
                if ui.button("Disconnect").clicked() {
                    let _ = self.device.tx.send(DeviceCmd::Disconnect);
                }
            }
        }

        ui.separator();

        let (color, label) = match self.status {
            Status::Disconnected => (egui::Color32::GRAY,   "⏺ Disconnected"),
            Status::Connecting   => (egui::Color32::YELLOW, "⏺ Connecting"),
            Status::Connected if self.simulation.is_some() => (egui::Color32::YELLOW, "⏺ Not a real signal"),
            Status::Connected    => (egui::Color32::GREEN,  "⏺ Connected"),
            Status::Reconnecting => (egui::Color32::YELLOW, "⏺ Connection lost, retrying"),
            Status::Error        => (egui::Color32::RED,    "⏺ Error"),
        };
        let label = ui.colored_label(color, label);
        if self.status == Status::Reconnecting {
            label.on_hover_text(&self.status_msg); // often too long for the bar
        } else if self.status != Status::Connected && !self.status_msg.is_empty() {
            // When connected this is the device, which the list already shows.
            ui.label(egui::RichText::new(&self.status_msg).small());
        }

        ui.separator();

        let run_label = if self.running { "⏸ Stop" } else { "▶ Run" };
        if ui.button(run_label).clicked() {
            self.toggle_running();
        }
        let single = ui
            .add_enabled(self.rolling().is_none(), egui::Button::new("Single"))
            .on_hover_text("Stop after the next trigger")
            .on_disabled_hover_text("The trigger works up to 4 s/DIV");
        if single.clicked() {
            self.trig_mode = TriggerMode::Normal;
            self.clear();
            self.single = true;
            self.running = true;
        }
        if let (Status::Connected, true, Some(average)) = (&self.status, self.running, self.rolling()) {
            let point = measure::short(average as f64 * slow::BASE_SECONDS, "s");
            ui.colored_label(egui::Color32::GREEN, format!("Rolling, a point every {point}"));
        } else if self.status == Status::Connected && self.trig_mode != TriggerMode::Off {
            let (color, text) = if !self.running {
                (egui::Color32::GRAY, "Stopped")
            } else if self.triggered {
                (egui::Color32::GREEN, "Triggered")
            } else if self.trig_mode == TriggerMode::Auto {
                (egui::Color32::YELLOW, "No trigger")
            } else {
                (egui::Color32::YELLOW, "Waiting for trigger")
            };
            ui.colored_label(color, text);
        }

        ui.separator();
        ui.toggle_value(&mut self.spectrum_on, "Spectrum")
            .on_hover_text("Which frequencies the signal consists of");
        if ui
            .toggle_value(&mut self.bode_on, "Bode")
            .on_hover_text("How a filter or amplifier passes on every frequency, with an ESP32 as signal source")
            .clicked()
        {
            self.ports = generator::ports();
            self.end_sweep(None);
        }
        ui.toggle_value(&mut self.cursors_on, "Cursors")
            .on_hover_text("Two lines to measure between; drag them");
        ui.toggle_value(&mut self.raw_log_enabled, "🔍 Raw Log");
        ui.separator();
        self.save_controls(ui);
    }

    /// `kind` is for the name: nothing, or what is special about it.
    fn save_file(&mut self, kind: &str, extension: &str, data: &[u8]) {
        let prefix = if self.simulation.is_some() { "sim" } else { "fosc" };
        let prefix = &if kind.is_empty() { prefix.into() } else { format!("{prefix}_{kind}") };
        self.saved = Some(match export::folder() {
            Some(folder) => export::save(&folder, prefix, extension, data).map_err(|e| e.to_string()),
            None => Err("no home folder".into()),
        });
    }

    /// The picture comes a moment after `request_image`.
    fn save_image(&mut self, ctx: &egui::Context) {
        // Asked for one frame after the fault, so that the fault is on screen.
        if let Some(since) = self.waiting_for_image {
            if since.elapsed() >= IMAGE_TIMEOUT {
                self.waiting_for_image = None; // nothing is drawn, for example when minimised
            } else if !self.image_requested {
                self.image_requested = true;
                request_image(ctx);
            }
        }
        let image = ctx.input(|i| {
            i.events.iter().find_map(|event| match event {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        match image.map(|image| export::to_png(&image)) {
            Some(Ok(data)) => {
                let kind = if self.waiting_for_image.is_some() { "fail" } else { "" };
                self.save_file(kind, "png", &data);
            }
            Some(Err(e)) => self.saved = Some(Err(e.to_string())),
            None => return,
        }
        self.waiting_for_image = None;
        self.image_requested = false;
    }

    /// The recording on screen
    fn save_csv(&mut self, kind: &str) {
        let csv = Recording {
            samples: &self.shown,
            enabled: [self.ch1_enabled, self.ch2_enabled],
            start: self.shown_x0 * self.sample_dt,
            dt: self.sample_dt,
            math: (self.math_trace.len() == self.shown.len())
                .then(|| (self.math.name(), self.math.unit(self.unit_names()), &self.math_trace[..])),
            units: self.unit_names(),
        }
        .to_csv(self.decimal_comma);
        self.save_file(kind, "csv", csv.as_bytes());
    }

    fn save_controls(&mut self, ui: &mut egui::Ui) {
        let enabled = [self.ch1_enabled, self.ch2_enabled];
        let can_save = !self.shown.is_empty() && enabled.contains(&true);
        if ui
            .add_enabled(can_save, egui::Button::new("Save CSV"))
            .on_hover_text("Save the recording on screen")
            .clicked()
        {
            self.save_csv("");
        }
        if ui.button("Save PNG").on_hover_text("Save a picture of this window (Ctrl+S)").clicked() {
            request_image(ui.ctx());
        }
        self.record_button(ui);
        ui.menu_button("CSV…", |ui| {
            ui.menu_button("Open a recording", |ui| self.open_menu(ui));
            ui.separator();
            ui.checkbox(&mut self.decimal_comma, "Decimal comma")
                .on_hover_text("On for Excel with Dutch settings, off for most other programs");
            ui.separator();
            ui.label("Record a line every");
            ui.add_enabled_ui(self.recording.is_none(), |ui| {
                for interval in record::INTERVALS {
                    // Excel stops at 1 048 576 lines.
                    let days = 1_048_575.0 * interval / 86_400.0;
                    ui.radio_value(&mut self.record_interval, interval, measure::short(interval, "s"))
                        .on_hover_text(format!("Excel can open a recording of up to {days:.0} days"));
                }
            });
        });
    }

    fn saved_message(&mut self, ui: &mut egui::Ui) {
        match &self.saved {
            Some(Ok(path)) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let link = ui.link(format!("Saved {name}"));
                if link.on_hover_text(format!("{}\nClick to open the folder", path.display())).clicked()
                    && let Some(folder) = path.parent()
                    && let Err(e) = export::open_folder(folder)
                {
                    self.saved = Some(Err(e.to_string()));
                }
            }
            Some(Err(e)) => {
                ui.colored_label(egui::Color32::RED, format!("Not saved: {e}"));
            }
            None => {}
        }
    }

    fn open_menu(&mut self, ui: &mut egui::Ui) {
        let files = export::folder().map(|f| replay::files(&f)).unwrap_or_default();
        if files.is_empty() {
            ui.label("No recordings yet");
        }
        egui::ScrollArea::vertical().max_height(500.0).show(ui, |ui| {
            for path in files {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if ui.button(name).clicked() {
                    self.replay = Some(Replay::open(&path));
                    ui.close();
                }
            }
        });
    }

    fn record_button(&mut self, ui: &mut egui::Ui) {
        if let Some((path, seconds)) = &self.recording {
            let stop = ui.button("⏹ Stop recording").on_hover_text(path.display().to_string());
            if stop.clicked() {
                let _ = self.device.tx.send(DeviceCmd::StopRecording);
            }
            let (color, text) = if self.status != Status::Connected {
                (egui::Color32::YELLOW, "⏺ Recording waits")
            } else if TIME_PER_DIV[self.timebase_idx].seconds < 0.000_2 {
                (egui::Color32::YELLOW, "⏺ Recording waits: choose 0.2 ms/DIV or slower")
            } else {
                (egui::Color32::RED, "⏺")
            };
            ui.colored_label(color, text);
            ui.label(measure::short(seconds.round(), "s"));
            return;
        }

        let enabled = [self.ch1_enabled, self.ch2_enabled];
        let possible = self.status == Status::Connected
            && enabled.contains(&true)
            && TIME_PER_DIV[self.timebase_idx].seconds >= 0.000_2;
        let start = ui
            .add_enabled(possible, egui::Button::new("⏺ Record"))
            .on_hover_text("Write average, minimum and maximum to a file until you stop")
            .on_disabled_hover_text("Connect the scope and choose 0.2 ms/DIV or slower");
        if start.clicked() {
            match export::folder() {
                Some(folder) => {
                    let options = record::Options {
                        folder,
                        prefix: if self.simulation.is_some() { "sim_rec" } else { "rec" },
                        interval: self.record_interval,
                        enabled,
                        probe: self.probe,
                        units: self.units.clone(),
                        decimal_comma: self.decimal_comma,
                    };
                    let _ = self.device.tx.send(DeviceCmd::StartRecording(options));
                    self.saved = None;
                }
                None => self.saved = Some(Err("no home folder".into())),
            }
        }
    }

    fn controls_panel(&mut self, ui: &mut egui::Ui) {
        let close = !std::mem::replace(&mut self.sections_closed, true);
        if let Some(e) = &self.write_error {
            ui.colored_label(
                egui::Color32::RED,
                format!("Settings not applied, the scale may be wrong: {e}"),
            );
            ui.separator();
        }

        let mut timebase = self.timebase_idx;
        egui::ComboBox::from_label("Time/DIV").height(700.0)
            .selected_text(TIME_PER_DIV[timebase].label)
            .show_ui(ui, |ui| {
                // Columns, so that all 42 fit without scrolling
                ui.horizontal_top(|ui| {
                    for column in 0..3 {
                        ui.vertical(|ui| {
                            ui.set_width(60.0);
                            let rows = TIME_PER_DIV.len().div_ceil(3);
                            for (i, t) in TIME_PER_DIV.iter().enumerate().skip(column * rows).take(rows) {
                                ui.selectable_value(&mut timebase, i, t.label);
                            }
                        });
                    }
                });
            });
        self.set_timebase(timebase);
        let before = self.settings();

        for channel in 0..2 {
            ui.separator();
            self.channel_controls(ui, channel);
        }
        ui.separator();

        if self.ch1_volt_idx != before.ch1_volt_idx {
            self.range_channel = 0;
        } else if self.ch2_volt_idx != before.ch2_volt_idx {
            self.range_channel = 1;
        }
        if self.settings() != before {
            self.apply_settings();
        }

        let on = if self.xy_on || self.math_on { " (on)" } else { "" };
        let units_on = if self.units.iter().any(|u| *u != Unit::default()) { " (on)" } else { "" };
        section(ui, "units", &format!("Units: A, °C, …{units_on}"), close, |ui| self.unit_controls(ui));
        section(ui, "combine", &format!("XY, math{on}"), close, |ui| self.combine_controls(ui));
        section(ui, "trigger", "Trigger", close, |ui| self.trigger_controls(ui));
        let on = if self.average_of > 1 || self.persistence != Persistence::Off { " (on)" } else { "" };
        section(ui, "screens", &format!("Combine screens{on}"), close, |ui| self.combine_screens_controls(ui));
        let on = if self.reference.is_some() { " (on)" } else { "" };
        section(ui, "reference", &format!("Reference{on}"), close, |ui| self.reference_controls(ui));
        let on = if self.mask.is_some() { " (on)" } else { "" };
        section(ui, "mask", &format!("Mask test{on}"), close, |ui| self.mask_controls(ui));
        let on = if self.uart_on.contains(&true) { " (on)" } else { "" };
        section(ui, "uart", &format!("Serial text{on}"), close, |ui| self.uart_controls(ui));
        section(ui, "measurements", "Measurements", close, |ui| {
            self.measurement_table(ui);
            ui.checkbox(&mut self.statistics_on, "Statistics")
                .on_hover_text("How much the measurements vary, in a table below the signal");
            ui.checkbox(&mut self.trend_on, "Graph over time")
                .on_hover_text("How a measurement changes, from seconds to days");
        });
        // Outside the sections: must be seen when they are closed as well.
        for (i, name) in CH_NAMES.iter().enumerate() {
            if self.out_of_range[i] {
                ui.colored_label(
                    egui::Color32::RED,
                    format!("{name} out of range: choose a higher V/DIV"),
                );
            }
        }
        if self.too_slow_count > 0 {
            ui.colored_label(egui::Color32::YELLOW, format!("Computer too slow: {}×", self.too_slow_count))
                .on_hover_text(
                    "Samples were lost because the scope had to wait too long. Close other \
                     programs or choose a longer Time/DIV.",
                );
        }
        if self.gap_count > 0 {
            ui.label(format!("Gaps: {}", self.gap_count))
                .on_hover_text("How often samples were lost since the last change of settings");
        }
        section(ui, "more", "More", close, |ui| {
            ui.label(format!("Samples: {}", self.sample_count));
            if ui.button("Clear buffer").clicked() {
                self.clear();
            }
            ui.separator();
            for (keys, what) in shortcuts::HELP {
                ui.label(format!("{keys}: {what}"));
            }
            ui.separator();
            ui.label("USB disk 0483:572A (STM32)");
            ui.label("Data: sector 0x1000");
            ui.label("Settings: _Command, sector 0x211 (write-only)");
        });
    }

    fn channel_controls(&mut self, ui: &mut egui::Ui, channel: usize) {
        let (enabled, volt_idx) = match channel {
            0 => (&mut self.ch1_enabled, &mut self.ch1_volt_idx),
            _ => (&mut self.ch2_enabled, &mut self.ch2_volt_idx),
        };
        ui.horizontal(|ui| {
            let name = egui::RichText::new(CH_NAMES[channel]).color(CH_COLORS[channel]).heading();
            ui.checkbox(enabled, name).on_hover_text("Show this channel");
            egui::ComboBox::from_id_salt(("volts per div", channel))
                .height(700.0)
                .width(80.0)
                .selected_text(VOLTS_PER_DIV[*volt_idx].0)
                .show_ui(ui, |ui| {
                    for (i, (label, _)) in VOLTS_PER_DIV.iter().enumerate() {
                        ui.selectable_value(volt_idx, i, *label);
                    }
                });
            ui.label("V/DIV");
        });
        self.probe_selector(ui, channel);
        let offset = if channel == 0 { &mut self.ch1_offset } else { &mut self.ch2_offset };
        ui.add(egui::Slider::new(offset, -4.0..=4.0).text("Offset"))
            .on_hover_text("Moves the line up or down, in divisions");
    }

    fn combine_controls(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.xy_on, "XY: CH2 against CH1")
            .on_hover_text("CH1 horizontal, CH2 vertical, for phase and Lissajous figures");
        let before = (self.math_on, self.math);
        ui.add_enabled(!self.xy_on, egui::Checkbox::new(&mut self.math_on, "Math: calculated trace"));
        if self.math_on && !self.xy_on {
            self.math_controls(ui);
        }
        if before != (self.math_on, self.math) {
            if before.1.operation != self.math.operation {
                self.math_scale = None; // often another unit
            }
            self.math_fitted = None;
            self.trend.clear_series(2);
            self.update_math(); // also when stopped
        }
    }

    fn math_controls(&mut self, ui: &mut egui::Ui) {
        egui::ComboBox::from_id_salt("math").width(170.0).selected_text(self.math.operation.title()).show_ui(ui, |ui| {
            for operation in Operation::ALL {
                let item = ui.selectable_value(&mut self.math.operation, operation, operation.title());
                let explanation = match operation {
                    Operation::Difference => "The voltage between the two probe tips",
                    Operation::Product => "For example power; choose what the channels measure under Units",
                    Operation::Integral => "The area below the signal, from the left edge of the screen",
                    Operation::LowPass => "Leaves out what is faster than the frequency, such as noise",
                    Operation::HighPass => "Leaves out what is slower than the frequency, and DC",
                    Operation::Sum => continue,
                };
                item.on_hover_text(explanation);
            }
        });
        let operation = self.math.operation;
        if operation.has_source() {
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.math.source, 0, CH_NAMES[0]);
                ui.radio_value(&mut self.math.source, 1, CH_NAMES[1]);
            });
        }
        if operation == Operation::Integral {
            ui.checkbox(&mut self.math.remove_average, "Without DC")
                .on_hover_text("Subtracts the average of the screen first; otherwise DC makes the line go up or down");
        }
        if operation.is_filter() {
            ui.add(
                egui::Slider::new(&mut self.math.cutoff, CUTOFFS)
                    .logarithmic(true)
                    .custom_formatter(|v, _| measure::short(v, "Hz"))
                    .custom_parser(measure::parse_frequency),
            );
            let [lowest, highest] = Math::cutoff_limits(self.pairs_per_screen, self.sample_dt);
            let limit = |v| measure::short(v, "Hz");
            if self.math.cutoff < lowest {
                ui.colored_label(egui::Color32::YELLOW, format!("At this Time/DIV at least {}", limit(lowest)));
            } else if self.math.cutoff > highest {
                ui.colored_label(egui::Color32::YELLOW, format!("At this Time/DIV at most {}", limit(highest)));
            }
        }
        if matches!(operation, Operation::Difference | Operation::Sum) && self.units[0].name != self.units[1].name {
            ui.colored_label(egui::Color32::YELLOW, "The channels have different units");
        }
        let unit = self.math.unit(self.unit_names());
        let automatic = self.automatic_math_per_div();
        let label = |v: f32| measure::short(v.into(), &unit);
        let selected = match self.math_scale {
            Some(v) => label(v),
            None => format!("Auto: {}", label(automatic)),
        };
        egui::ComboBox::from_label("/DIV, 0 mid").height(700.0).selected_text(selected).show_ui(ui, |ui| {
            ui.selectable_value(&mut self.math_scale, None, "Auto");
            for v in math::scales(automatic) {
                ui.selectable_value(&mut self.math_scale, Some(v), label(v));
            }
        });
        let Some(summary) = self.math_summary else {
            return;
        };
        let value = |v: f64| measure::with_prefix(v, &unit);
        ui.colored_label(MATH_COLOR, format!("Avg {}", value(summary.average.into())));
        ui.colored_label(MATH_COLOR, format!("p-p {}", value(summary.vpp.into())));
        if let (Operation::Integral, Some(&total)) = (operation, self.math_trace.last()) {
            ui.colored_label(MATH_COLOR, format!("Total {}", value(total.into())))
                .on_hover_text("At the right edge of the screen");
        } else {
            ui.colored_label(MATH_COLOR, format!("RMS {}", value(summary.rms)));
        }
    }

    fn measurement_table(&self, ui: &mut egui::Ui) {
        let units = self.unit_names();
        let volts = |values: [f64; 2]| [0, 1].map(|ch| measure::with_prefix(values[ch], units[ch]));
        let of_cycles = |show: &dyn Fn(Cycles) -> String| {
            self.cycles.map(|c| c.map_or_else(|| "–".into(), show))
        };
        let of_edges = |time: fn(&EdgeTimes) -> Option<f64>| {
            self.edges.map(|e| time(&e).map_or_else(|| "–".into(), |t| EdgeTimes::show(t, self.sample_dt)))
        };
        let rows: [(&str, &str, [String; 2]); 9] = [
            ("Avg", "Average, the DC part", volts(self.averages.map(f64::from))),
            ("RMS", "Effective value, including the DC part", volts(self.rms)),
            ("p-p", "Peak to peak, from lowest to highest", volts([self.ch1_vpp, self.ch2_vpp].map(f64::from))),
            ("Freq", "Frequency", of_cycles(&|c| measure::with_prefix(c.frequency(), "Hz"))),
            ("Period", "Duration of one cycle", of_cycles(&|c| measure::with_prefix(c.period, "s"))),
            (
                "Duty",
                "Part of the time above the middle between lowest and highest",
                of_cycles(&|c| format!("{:.1} %", 100.0 * c.duty)),
            ),
            (
                "Width",
                "Pulse width: time per cycle above the middle",
                of_cycles(&|c| measure::with_prefix(c.pulse_width(), "s")),
            ),
            ("Rise", "Time of a rising edge from 10 % to 90 %. With <: choose a shorter Time/DIV", of_edges(|e| e.rise)),
            ("Fall", "Time of a falling edge from 90 % to 10 %. With <: choose a shorter Time/DIV", of_edges(|e| e.fall)),
        ];
        egui::Grid::new("measurements").num_columns(3).min_col_width(40.0).spacing([8.0, 1.0]).min_row_height(0.0).show(ui, |ui| {
            ui.label("");
            for ch in 0..2 {
                ui.colored_label(CH_COLORS[ch], CH_NAMES[ch]);
            }
            ui.end_row();
            for (name, explanation, values) in rows {
                ui.label(name).on_hover_text(explanation);
                for value in values {
                    ui.scope(|ui| {
                        ui.set_min_width(70.0); // keeps the columns still
                        ui.label(value);
                    });
                }
                ui.end_row();
            }
        });
    }

    fn trend_panel(&mut self, ui: &mut egui::Ui) {
        const TITLES: [&str; SERIES] = [CH_NAMES[0], CH_NAMES[1], "Math"];
        let mut save = false;
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("trend")
                .width(70.0)
                .height(400.0)
                .selected_text(statistics::NAMES[self.trend_measurement])
                .show_ui(ui, |ui| {
                    for (i, name) in statistics::NAMES.into_iter().enumerate() {
                        ui.selectable_value(&mut self.trend_measurement, i, name);
                    }
                });
            for (i, on) in self.trend_series.iter_mut().enumerate() {
                ui.add_enabled(i < 2 || self.math_on, egui::Checkbox::new(on, TITLES[i]));
            }
            let window = |seconds: f64| match seconds {
                0.0 => "Everything".into(),
                s if s < 3600.0 => format!("Last {} min", s / 60.0),
                s => format!("Last {} h", s / 3600.0),
            };
            egui::ComboBox::from_id_salt("trend window").width(90.0).selected_text(window(self.trend_window)).show_ui(ui, |ui| {
                for seconds in WINDOWS {
                    ui.selectable_value(&mut self.trend_window, seconds, window(seconds));
                }
            });
            if ui.button("Start again").clicked() {
                self.trend = Trend::default();
            }
            save = ui.add_enabled(!self.trend.is_empty(), egui::Button::new("Save CSV")).clicked();
        });
        let units = self.unit_names();
        let math = self.math.unit(units);
        let names = [CH_NAMES[0], CH_NAMES[1], &self.math.name()].map(str::to_string);
        let colors = [CH_COLORS[0], CH_COLORS[1], MATH_COLOR];
        let shown = (0..SERIES).filter(|&i| self.trend_series[i] && (i < 2 || self.math_on));
        let series: Vec<Series> = shown
            .map(|i| Series {
                index: i,
                name: &names[i],
                unit: statistics::unit(self.trend_measurement, [units[0], units[1], &math][i]).into(),
                color: colors[i],
            })
            .collect();
        self.trend.show(ui, self.trend_measurement, &series, self.trend_window, self.started_at);
        if save {
            let csv = self.trend.to_csv(self.trend_measurement, &series, self.started_at, self.decimal_comma);
            let kind = statistics::NAMES[self.trend_measurement].to_lowercase();
            self.save_file(&kind, "csv", csv.as_bytes());
        }
    }

    fn statistics_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(format!("Statistics of {} screens, each measured on its own", self.statistics.screens));
            if ui.button("Start again").clicked() {
                self.statistics = Statistics::default();
            }
        });
        let enabled = [self.ch1_enabled, self.ch2_enabled];
        ui.horizontal_top(|ui| {
            for ch in [0, 1].into_iter().filter(|&ch| enabled[ch]) {
                let grid = egui::Grid::new(("statistics", ch)).min_col_width(74.0).spacing([8.0, 1.0]).min_row_height(0.0);
                grid.show(ui, |ui| {
                    ui.colored_label(CH_COLORS[ch], CH_NAMES[ch]);
                    ui.label("Mean");
                    ui.label("Min");
                    ui.label("Max");
                    ui.label("Spread").on_hover_text(
                        "Standard deviation: usually two thirds of the values are closer to the mean than this",
                    );
                    ui.end_row();
                    for (i, name) in statistics::NAMES.into_iter().enumerate() {
                        let summary = self.statistics.channels[ch][i];
                        ui.label(name);
                        let some = summary.count > 0;
                        for value in [
                            some.then_some(summary.mean),
                            some.then_some(summary.min),
                            some.then_some(summary.max),
                            summary.spread(),
                        ] {
                            ui.label(value.map_or_else(|| "–".into(), |v| statistics::show(i, v, &self.units[ch].name)));
                        }
                        ui.end_row();
                    }
                });
                ui.add_space(24.0);
            }
        });
    }

    fn toggle_running(&mut self) {
        self.running = !self.running;
        self.single = false;
        if self.running {
            self.outdated = true; // samples were skipped while stopped
        } else {
            self.remember_shown();
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // A focused field or button uses the keys itself.
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        for action in ctx.input(|i| shortcuts::pressed(&i.events)) {
            match action {
                Action::ShorterTimebase => self.set_timebase(self.timebase_idx.saturating_sub(1)),
                Action::LongerTimebase => self.set_timebase(self.timebase_idx + 1),
                Action::RunStop => self.toggle_running(),
                Action::FullScreen => {
                    let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
                }
                Action::LeaveFullScreen => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                Action::TriggerOnOff => {
                    self.trig_mode = match self.trig_mode {
                        TriggerMode::Off => TriggerMode::Auto,
                        _ => TriggerMode::Off,
                    };
                }
                Action::SaveImage => request_image(ctx),
                Action::PreviousScreen if self.replay.is_none() => self.step_history(-1),
                Action::NextScreen if self.replay.is_none() => self.step_history(1),
                Action::PreviousScreen | Action::NextScreen => {}
                Action::TriggerEdge => {
                    self.trig_edge = match self.trig_edge {
                        Edge::Rising => Edge::Falling,
                        Edge::Falling => Edge::Rising,
                    };
                }
            }
        }
    }

    fn set_timebase(&mut self, idx: usize) {
        if idx != self.timebase_idx && idx < TIME_PER_DIV.len() {
            let (before, was_rolling) = (self.settings(), self.rolling().is_some());
            self.timebase_idx = idx;
            if self.settings() != before {
                self.apply_settings();
            } else if let (true, Some(average)) = (was_rolling, self.rolling()) {
                self.rescale_slow(average);
            } else {
                // Between 40 ms/DIV and a slow one the scope changes nothing,
                // so it will not report that older samples are outdated.
                self.outdated = true;
            }
            if self.rolling().is_some() {
                self.single = false; // there is no trigger to wait for
            }
        }
    }

    fn update_spectra(&mut self) {
        if self.spectra_valid || self.spectra_from.is_some_and(|t| t.elapsed() < SPECTRUM_INTERVAL) {
            return;
        }
        let from = self.ch1_buf.len().saturating_sub(FREQUENCY_SCREENS * self.pairs_per_screen);
        let min_vpp = [0, 1].map(|ch| FREQUENCY_MIN_DIVS * self.volts_per_div(ch));
        for (ch, buf) in [&mut self.ch1_buf, &mut self.ch2_buf].into_iter().enumerate() {
            let samples = &buf.make_contiguous()[from..];
            if self.harmonics_on {
                let volt_idx = [self.ch1_volt_idx, self.ch2_volt_idx][ch];
                let (a, b) = protocol::volts_in_range(ch, volt_idx, self.probe[ch]);
                let (a, b) = (self.units[ch].of_volts(a), self.units[ch].of_volts(b));
                // The unit can turn the signal upside down.
                let in_range = a.min(b)..=a.max(b);
                self.harmonics[ch] = if samples.iter().all(|v| in_range.contains(v)) {
                    Harmonics::find(samples, self.sample_dt, min_vpp[ch])
                } else {
                    Err("out of range, so distorted by the scope: choose a higher V/DIV")
                };
            } else {
                self.spectra[ch] = Spectrum::new(&mut self.fft, samples, self.sample_dt);
            }
        }
        self.spectra_from = Some(Instant::now());
        self.spectra_valid = true;
    }

    fn bode_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        let (mut save, mut start, mut stop) = (false, false, false);
        ui.horizontal(|ui| {
            ui.add_enabled_ui(self.sweep.is_none(), |ui| {
                if self.simulation.is_none() {
                    if !self.ports.contains(&self.bode.port) && let Some(first) = self.ports.first() {
                        self.bode.port.clone_from(first);
                    }
                    let name = if self.ports.is_empty() { "no ESP32 found" } else { &self.bode.port };
                    egui::ComboBox::from_id_salt("source").width(80.0).selected_text(name.to_string()).show_ui(ui, |ui| {
                        for port in &self.ports {
                            ui.selectable_value(&mut self.bode.port, port.clone(), port);
                        }
                    });
                    if ui.small_button("🔄").on_hover_text("Look for the ESP32 again").clicked() {
                        self.ports = generator::ports();
                    }
                }
                let (lowest, highest) = generator::RANGE;
                ui.add(egui::DragValue::new(&mut self.bode.from).range(lowest..=self.bode.to - 1).speed(10.0).suffix(" Hz"));
                ui.label("to");
                ui.add(egui::DragValue::new(&mut self.bode.to).range(self.bode.from + 1..=highest).speed(100.0).suffix(" Hz"));
                ui.add(egui::DragValue::new(&mut self.bode.per_decade).range(1..=50).speed(0.1).suffix(" per ×10"))
                    .on_hover_text("Measurements between, for example, 100 and 1000 Hz");
            });
            if let Some(sweep) = &self.sweep {
                stop = ui.button("Stop").clicked();
                let (done, all) = sweep.progress();
                ui.add(egui::ProgressBar::new(done as f32 / all as f32).desired_width(100.0).text(format!("{done} of {all}")));
            } else {
                let known = self.simulation.is_none_or(|s| s == simulator::LOW_PASS);
                let ready = self.status == Status::Connected && self.recording.is_none() && known
                    && (self.simulation.is_some() || !self.ports.is_empty());
                start = ui
                    .add_enabled(ready, egui::Button::new("Measure"))
                    .on_disabled_hover_text(
                        "Needs a connected scope and an ESP32, or the simulated filter. Not during a recording.",
                    )
                    .clicked();
                save = ui.add_enabled(!self.bode_points.is_empty(), egui::Button::new("Save CSV")).clicked();
            }
        });
        if start {
            self.start_sweep();
        } else if stop {
            self.end_sweep(None);
        }
        if save {
            let csv = bode::to_csv(&self.bode_points, self.decimal_comma);
            self.save_file("bode", "csv", csv.as_bytes());
        }

        let points = self.sweep.as_ref().map_or(&self.bode_points, |s| &s.points);
        if let Some(message) = &self.bode_message {
            ui.colored_label(egui::Color32::YELLOW, message);
        } else if let Some(highest) = points.iter().map(|p| p.gain).reduce(f64::max) {
            let mut text = format!("Highest {:.2} dB ({:.3}×)", bode::decibel(highest), highest);
            let cutoffs: Vec<String> = bode::cutoffs(points).into_iter().take(4).map(|f| measure::with_prefix(f, "Hz")).collect();
            if !cutoffs.is_empty() {
                text += &format!("    3 dB lower at {}", cutoffs.join(" and "));
            }
            ui.label(text);
        } else {
            ui.label(""); // keeps the graphs in place when the first point comes
        }
        let range = (f64::from(self.bode.from), f64::from(self.bode.to));
        let gain: Vec<[f64; 2]> = points.iter().map(|p| [p.frequency.log10(), bode::decibel(p.gain)]).collect();
        let phase: Vec<[f64; 2]> = points.iter().map(|p| [p.frequency.log10(), p.phase]).collect();
        ui.columns(2, |columns| {
            bode::graph(&mut columns[0], "Gain", "dB", &gain, range, 10.0, CH_COLORS[1]);
            bode::graph(&mut columns[1], "Phase", "°", &phase, range, 45.0, MATH_COLOR);
        });
    }

    fn spectrum_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let before = self.harmonics_on;
            ui.selectable_value(&mut self.harmonics_on, false, "Frequencies");
            ui.selectable_value(&mut self.harmonics_on, true, "Harmonics, THD")
                .on_hover_text("How much a signal differs from a sine");
            if self.harmonics_on != before {
                (self.spectra_valid, self.spectra_from) = (false, None);
                self.update_spectra();
            }
        });
        if self.harmonics_on { self.show_harmonics(ui) } else { self.show_spectrum(ui) }
    }

    fn show_harmonics(&self, ui: &mut egui::Ui) {
        let enabled = [self.ch1_enabled, self.ch2_enabled];
        let mut bars = Vec::new();
        for ch in (0..2).filter(|&ch| enabled[ch]) {
            let percent = |level: f64| {
                let percent = 100.0 * level;
                if percent < 1.0 { format!("{percent:.2} %") } else { format!("{percent:.1} %") }
            };
            let text = match &self.harmonics[ch] {
                Err(why) => (*why).into(),
                Ok(h) => {
                    let thd = match h.thd() {
                        Some(thd) => format!("THD {}", percent(thd)),
                        None => format!("THD –, no harmonics above {}", percent(h.smallest)),
                    };
                    let largest: Vec<String> =
                        h.largest(5).into_iter().map(|(number, level)| format!("{number}: {}", percent(level))).collect();
                    bars.push((ch, h));
                    format!(
                        "{thd} (2–{})    sine of {}: {} RMS    {}",
                        h.highest(),
                        measure::with_prefix(h.frequency, "Hz"),
                        measure::with_prefix(h.fundamental, &self.units[ch].name),
                        largest.join("   ")
                    )
                }
            };
            ui.colored_label(CH_COLORS[ch], format!("{}  {text}", CH_NAMES[ch])).on_hover_text(
                "THD: all harmonics together, compared with the sine at the frequency of the signal itself. \
                 0 % is a perfect sine. Behind it: the largest harmonics with their number.\n\
                 Let the signal fill most of the screen height: small signals look more distorted than they are.",
            );
        }
        let top = bars.iter().flat_map(|(_, h)| h.levels.iter().flatten()).fold(0.1, |m, &l| f64::max(m, 110.0 * l));
        let last = bars.iter().map(|(_, h)| h.highest()).max().unwrap_or(harmonics::HIGHEST) as f64;
        Plot::new("harmonics")
            .height(ui.available_height())
            .width(ui.available_width() - 10.0)
            .allow_drag(false)
            .allow_scroll(false)
            .allow_zoom(false)
            .allow_boxed_zoom(false)
            .allow_double_click_reset(false)
            .x_axis_label("harmonic")
            .y_axis_label("% of the sine")
            .x_grid_spacer(uniform_grid_spacer(|_| [1.0, 5.0, 10.0]))
            .x_axis_formatter(|mark, _| format!("{:.0}", mark.value))
            .label_formatter(|_, _| String::new())
            .show(ui, |plot_ui| {
                plot_ui.set_plot_bounds(PlotBounds::from_min_max([1.4, 0.0], [last + 0.6, top]));
                let width = 0.8 / bars.len().max(1) as f64;
                for (i, (ch, h)) in bars.iter().enumerate() {
                    let shift = (i as f64 + 0.5) * width - 0.4;
                    let chart = h.levels.iter().enumerate().filter_map(|(k, level)| {
                        Some(Bar::new((k + 2) as f64 + shift, 100.0 * (*level)?).width(0.9 * width))
                    });
                    let step = h.frequency;
                    let chart = BarChart::new(CH_NAMES[*ch], chart.collect()).color(CH_COLORS[*ch]);
                    plot_ui.bar_chart(chart.element_formatter(Box::new(move |bar, _| {
                        let number = bar.argument.round();
                        format!("{number}: {:.2} %\n{}", bar.value, measure::with_prefix(number * step, "Hz"))
                    })));
                }
            });
    }

    fn show_spectrum(&self, ui: &mut egui::Ui) {
        let enabled = [self.ch1_enabled, self.ch2_enabled];
        for ch in (0..2).filter(|&ch| enabled[ch]) {
            let text = match &self.spectra[ch] {
                None => "too few samples, choose a longer Time/DIV".into(),
                Some(s) => {
                    let peaks: Vec<String> = s.peaks(5).iter()
                        .map(|p| {
                            format!("{}: {}", measure::with_prefix(p.frequency, "Hz"), measure::with_prefix(p.volts, &self.units[ch].name))
                        })
                        .collect();
                    if peaks.is_empty() { "–".into() } else { peaks.join("    ") }
                }
            };
            ui.colored_label(CH_COLORS[ch], format!("{}  {text}", CH_NAMES[ch]))
                .on_hover_text("Strongest frequencies with their effective value (RMS)");
        }

        // From the largest signal that fits the ADC range of either channel,
        // to well below that of the most sensitive channel.
        let full_scale = |ch: usize| {
            let volts = 5.0 * f64::from(self.volts_per_div(ch));
            (spectrum::decibel(volts) / 10.0).ceil() * 10.0
        };
        let scales = || (0..2).filter(|&ch| enabled[ch]).map(full_scale);
        let Some(top) = scales().reduce(f64::max) else { return };
        let bottom = scales().fold(top, f64::min) - SPECTRUM_RANGE;
        let max_frequency = 0.5 / self.sample_dt;
        let units = self.unit_names().map(str::to_string);
        // A unit of one channel can only be named if the other is not shown or the same.
        let same = !(enabled[0] && enabled[1]) || units[0] == units[1];
        let unit = if same { units[usize::from(!enabled[0])].clone() } else { String::new() };
        let label = match &unit[..] {
            "V" => "dBV (0 = 1 V RMS)".into(),
            "" => "dB (0 = 1 RMS)".into(),
            other => format!("dB (0 = 1 {other} RMS)"),
        };
        // Another scale gives another id, and so a fresh view without old zoom.
        Plot::new(("spectrum", top as i64, bottom as i64, max_frequency as i64))
            .height(ui.available_height())
            .width(ui.available_width() - 10.0)
            .allow_double_click_reset(false)
            .default_x_bounds(0.0, max_frequency)
            .default_y_bounds(bottom, top)
            .x_axis_formatter(|mark, _| measure::short(mark.value, "Hz"))
            .y_axis_label(label)
            .label_formatter(move |name, point| {
                let own = CH_NAMES.iter().position(|n| *n == name).map(|ch| &units[ch]);
                let mut text = format!("{name}\n{}\n{:.1} dB", measure::with_prefix(point.x, "Hz"), point.y);
                // Next to the traces the unit can be unclear.
                if let Some(unit) = own.or(Some(&unit).filter(|u| !u.is_empty())) {
                    text += &format!(" = {}", measure::with_prefix(10f64.powf(point.y / 20.0), unit));
                }
                text
            })
            .show(ui, |plot_ui| {
                if plot_ui.response().double_clicked() {
                    plot_ui.set_plot_bounds(PlotBounds::from_min_max(
                        [0.0, bottom],
                        [max_frequency, top],
                    ));
                }
                for ch in (0..2).filter(|&ch| enabled[ch]) {
                    let Some(s) = &self.spectra[ch] else { continue };
                    let points: PlotPoints = s.levels.iter().enumerate()
                        .map(|(i, &v)| [i as f64 * s.step, spectrum::decibel(v.into())])
                        .collect();
                    plot_ui.line(Line::new(CH_NAMES[ch], points).color(CH_COLORS[ch]).width(1.0_f32));
                }
            });
    }

    fn cursor_readout(&self, ui: &mut egui::Ui) {
        let t_per_div = TIME_PER_DIV[self.timebase_idx].seconds;
        let times = self.cursors.map(|c| c * t_per_div);
        let volts = times.map(|t| {
            measure::volts_at(&self.shown, t / self.sample_dt - self.shown_x0)
        });
        ui.horizontal_wrapped(|ui| {
            let seconds = |t| measure::with_prefix(t, "s");
            let difference = times[1] - times[0];
            ui.colored_label(CURSOR_COLOR, format!("1: {}   2: {}", seconds(times[0]), seconds(times[1])));
            ui.label(format!("Δt {}", seconds(difference)));
            if difference != 0.0 {
                let frequency = measure::with_prefix(1.0 / difference.abs(), "Hz");
                ui.label(format!("(1/Δt {frequency})"));
            }
            for ch in 0..2 {
                if ![self.ch1_enabled, self.ch2_enabled][ch] {
                    continue;
                }
                ui.separator();
                let text = match volts {
                    [Some(a), Some(b)] => {
                        let volts = |v: f32| measure::with_prefix(f64::from(v), &self.units[ch].name);
                        format!("{}  1: {}   2: {}   Δ {}", CH_NAMES[ch], volts(a[ch]), volts(b[ch]), volts(b[ch] - a[ch]))
                    }
                    _ => format!("{}  –", CH_NAMES[ch]),
                };
                ui.colored_label(CH_COLORS[ch], text);
            }
            let math = times.map(|t| measure::value_at(&self.math_trace, t / self.sample_dt - self.shown_x0));
            if let [Some(a), Some(b)] = math {
                let unit = self.math.unit(self.unit_names());
                let value = |v: f32| measure::with_prefix(f64::from(v), &unit);
                ui.separator();
                let text = format!("{}  1: {}   2: {}   Δ {}", self.math.name(), value(a), value(b), value(b - a));
                // Goes to the next line as a whole.
                ui.add(egui::Label::new(egui::RichText::new(text).color(MATH_COLOR)).extend());
            }
        });
    }

    /// Everything is drawn in divisions, so that each channel has its own scale:
    /// volts of CH1 on the left axis, volts of CH2 on the right axis.
    fn waveform_panel(&mut self, ui: &mut egui::Ui) {
        self.update_glow_images(ui.ctx());
        self.update_mask();
        let v_per_div = [0, 1].map(|ch| f64::from(self.volts_per_div(ch)));
        // Only moves the trace; the measurements stay at the real voltage.
        let offset = [self.ch1_offset, self.ch2_offset].map(f64::from);
        let enabled = [self.ch1_enabled, self.ch2_enabled];
        let to_volts = move |ch: usize, div: f64| (div - offset[ch]) * v_per_div[ch];
        let to_div = |ch: usize, volts: f32| f64::from(volts) / v_per_div[ch] + offset[ch];
        let timebase = &TIME_PER_DIV[self.timebase_idx];
        let rolling = timebase.average.is_some();
        let t_per_div = timebase.seconds;
        let x_divs = X_DIVS as f64;
        // Not from the chosen timebase: older samples keep their own time scale.
        let samples_per_div = t_per_div / self.sample_dt;

        let units = self.unit_names().map(str::to_string);
        let y_axes = [0, 1]
            .into_iter()
            .filter(|&ch| enabled[ch])
            .map(|ch| {
                let unit = units[ch].clone();
                let per_div = measure::short(v_per_div[ch], &unit);
                AxisHints::new_y()
                    .label(egui::RichText::new(format!("CH{}  {per_div}/div", ch + 1)).color(CH_COLORS[ch]))
                    .placement(if ch == 0 { HPlacement::Left } else { HPlacement::Right })
                    .formatter(move |mark, _| {
                        whole_division(mark.value)
                            .map(|div| measure::short(to_volts(ch, div), &unit))
                            .unwrap_or_default()
                    })
            })
            .collect();

        let x_axis = AxisHints::new_x()
            .label(format!("{}/div  (16 div total)", timebase.label))
            .label_spacing(egui::Rangef::new(30.0, 50.0))
            .formatter(move |mark, _| {
                whole_division(mark.value)
                    .map(|div| measure::short(div * t_per_div, "s"))
                    .unwrap_or_default()
            });

        let math_per_div = f64::from(self.math_per_div());
        let math_name = self.math.name();
        let (hover_name, math_unit) = (math_name.clone(), self.math.unit(self.unit_names()));
        let mut cursors = self.cursors;
        let mut hovered = None;
        let mut dragged = self.cursor_dragged;
        let on_cursor = self.cursors_on && (self.cursor_hovered.is_some() || dragged.is_some());

        let plot = Plot::new("oscilloscope")
            .allow_drag(!on_cursor) // drag the cursor, not the view
            .allow_scroll(false) // loses the signal too easily; Ctrl+scroll zooms
            .height(ui.available_height())
            .width(ui.available_width() - 10.0) // room for the CH2 axis label
            .allow_double_click_reset(false) // it would fit the signal instead
            .default_x_bounds(0.0, x_divs)
            .default_y_bounds(-Y_HALF_DIVS, Y_HALF_DIVS)
            .x_grid_spacer(uniform_grid_spacer(|_| [0.2, 1.0, 8.0]))
            .y_grid_spacer(uniform_grid_spacer(|_| [0.2, 1.0, 4.0]))
            .custom_x_axes(vec![x_axis])
            .custom_y_axes(y_axes)
            .label_formatter(move |name, point| {
                let mut text = measure::with_prefix(point.x * t_per_div, "s");
                if name == hover_name {
                    let value = measure::with_prefix(point.y * math_per_div, &math_unit);
                    return format!("{text}\n{name}: {value}");
                }
                for ch in 0..2 {
                    let label = CH_NAMES[ch];
                    // On a trace only its own voltage, elsewhere both.
                    let own = [label, REFERENCE_NAMES[ch]].contains(&name);
                    let other = [CH_NAMES[1 - ch], REFERENCE_NAMES[1 - ch]].contains(&name);
                    if enabled[ch] && !other {
                        let label = if own { name } else { label };
                        let volts = measure::with_prefix(to_volts(ch, point.y), &units[ch]);
                        text += &format!("\n{label}: {volts}");
                    }
                }
                text
            })
            .show(ui, |plot_ui| {
                if plot_ui.response().double_clicked() {
                    plot_ui.set_plot_bounds(PlotBounds::from_min_max(
                        [0.0, -Y_HALF_DIVS],
                        [x_divs, Y_HALF_DIVS],
                    ));
                }
                if self.persistence != Persistence::Off {
                    let middle = (traces::LOWEST + traces::HIGHEST) / 2.0;
                    let size = [x_divs as f32, (traces::HIGHEST - traces::LOWEST) as f32];
                    for ch in [0, 1].into_iter().filter(|&ch| enabled[ch]) {
                        if let Some(image) = &self.glow_images[ch] {
                            let center = [x_divs / 2.0, middle + offset[ch]].into();
                            plot_ui.image(PlotImage::new("", image, center, size).allow_hover(false));
                        }
                    }
                }
                if self.trig_mode != TriggerMode::Off && !rolling {
                    let color = CH_COLORS[self.trig_channel].gamma_multiply(0.6);
                    plot_ui.hline(
                        HLine::new("Trigger level", to_div(self.trig_channel, self.trig_level))
                            .color(color)
                            .style(LineStyle::dashed_loose()),
                    );
                    if self.trig_kind == TriggerKind::Runt {
                        plot_ui.hline(
                            HLine::new("Second level", to_div(self.trig_channel, self.trig_second_level))
                                .color(color)
                                .style(LineStyle::dotted_loose()),
                        );
                    }
                    plot_ui.vline(
                        VLine::new("Trigger", x_divs / 2.0)
                            .color(color)
                            .style(LineStyle::dashed_loose()),
                    );
                }
                if self.cursors_on {
                    let response = plot_ui.response().clone();
                    let nearest = |pos: egui::Pos2| {
                        let distance = |i: usize| {
                            (plot_ui.screen_from_plot([cursors[i], 0.0].into()).x - pos.x).abs()
                        };
                        let i = usize::from(distance(1) < distance(0));
                        (distance(i) <= CURSOR_GRAB).then_some(i)
                    };
                    hovered = response.hover_pos().and_then(nearest);
                    if response.drag_started() {
                        let origin = plot_ui.ctx().input(|i| i.pointer.press_origin());
                        dragged = origin.and_then(nearest);
                    }
                    if !response.dragged() {
                        dragged = None;
                    }
                    if let (Some(i), Some(pos)) = (dragged, response.interact_pointer_pos()) {
                        cursors[i] = plot_ui.plot_from_screen(pos).x.clamp(0.0, x_divs);
                    }
                    if hovered.is_some() || dragged.is_some() {
                        plot_ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                    let top = plot_ui.plot_bounds().max()[1];
                    for (i, &x) in cursors.iter().enumerate() {
                        let number = (i + 1).to_string();
                        plot_ui.vline(VLine::new(format!("Cursor {number}"), x).color(CURSOR_COLOR).width(1.5_f32));
                        plot_ui.text(
                            Text::new("", [x, top].into(), egui::RichText::new(format!(" {number}")).size(16.0))
                                .color(CURSOR_COLOR)
                                .anchor(egui::Align2::LEFT_TOP),
                        );
                    }
                }
                if let Some(reference) = &self.reference {
                    for ch in [0, 1].into_iter().filter(|&ch| enabled[ch]) {
                        let points: PlotPoints =
                            reference.points(ch, t_per_div).map(|(x, volts)| [x, to_div(ch, volts)]).collect();
                        plot_ui.line(Line::new(REFERENCE_NAMES[ch], points).color(REFERENCE_COLORS[ch]).width(1.5_f32));
                    }
                }
                if let Some(mask) = &self.mask {
                    for ch in [0, 1].into_iter().filter(|&ch| enabled[ch]) {
                        let x = |seconds: f64| x_divs / 2.0 + seconds / t_per_div;
                        let low: PlotPoints = mask.limits(ch).map(|(t, low, _)| [x(t), to_div(ch, low)]).collect();
                        let high: PlotPoints = mask.limits(ch).map(|(t, _, high)| [x(t), to_div(ch, high)]).collect();
                        for points in [low, high] {
                            let color = REFERENCE_COLORS[ch].gamma_multiply(0.5);
                            plot_ui.line(Line::new("Mask", points).color(color).width(1.0_f32).allow_hover(false));
                        }
                    }
                }
                for ch in 0..2 {
                    if !enabled[ch] || self.shown.is_empty() {
                        continue;
                    }
                    let points: PlotPoints = self.shown.iter().enumerate()
                        .map(|(i, &(v1, v2))| {
                            [(i as f64 + self.shown_x0) / samples_per_div, to_div(ch, [v1, v2][ch])]
                        })
                        .collect();
                    plot_ui.line(Line::new(CH_NAMES[ch], points).color(CH_COLORS[ch]).width(1.5_f32));
                }
                let start = self.shown_start.unwrap_or(0);
                let with_text = |&ch: &usize| enabled[ch] && self.uart_on[ch] && self.shown_start.is_some();
                for ch in [0, 1].into_iter().filter(with_text) {
                    let end = start as f64 + self.shown.len() as f64;
                    let visible = |c: &&uart::Character| c.start + c.len > start as f64 && c.start < end;
                    let characters: Vec<_> = self.uart_logs[ch].recent.iter().rev()
                        .skip_while(|c| c.start >= end)
                        .take_while(visible)
                        .collect();
                    if characters.len() > UART_LABELS {
                        continue; // no room
                    }
                    let top = self.shown.iter().map(|s| [s.0, s.1][ch]).fold(f32::MIN, f32::max);
                    let y = to_div(ch, top) + 0.3;
                    for c in characters {
                        let x = |sample: f64| (sample - start as f64 + self.shown_x0) / samples_per_div;
                        let color = if c.wrong { egui::Color32::RED } else { CH_COLORS[ch] };
                        let bar = vec![[x(c.start), y - 0.15], [x(c.start + 0.93 * c.len), y - 0.15]];
                        plot_ui.line(Line::new("", bar).color(color).width(2.0_f32).allow_hover(false));
                        let text = egui::RichText::new(uart::label(c.value, self.uart_hex)).size(14.0);
                        plot_ui.text(
                            Text::new("", [x(c.start + c.len / 2.0), y].into(), text)
                                .color(color)
                                .anchor(egui::Align2::CENTER_BOTTOM)
                                .allow_hover(false),
                        );
                    }
                }
                if !self.outside.is_empty() {
                    let points: PlotPoints = self.outside.iter()
                        .filter_map(|&(ch, i)| {
                            let &(v1, v2) = self.shown.get(i)?;
                            Some([(i as f64 + self.shown_x0) / samples_per_div, to_div(ch, [v1, v2][ch])])
                        })
                        .collect();
                    plot_ui.points(Points::new("Outside the mask", points).color(egui::Color32::RED).radius(3.0_f32));
                }
                if !self.math_trace.is_empty() {
                    let points: PlotPoints = self.math_trace.iter().enumerate()
                        .map(|(i, &v)| [(i as f64 + self.shown_x0) / samples_per_div, f64::from(v) / math_per_div])
                        .collect();
                    plot_ui.line(Line::new(math_name, points).color(MATH_COLOR).width(1.5_f32));
                }
            });
        self.cursors = cursors;
        self.cursor_hovered = hovered;
        self.cursor_dragged = dragged;
        for ch in [0, 1].into_iter().filter(|&ch| enabled[ch]) {
            let offset = if ch == 0 { &mut self.ch1_offset } else { &mut self.ch2_offset };
            zero_marker(ui, ch, offset, &plot.transform);
        }
    }

    /// CH1 to the right and CH2 upwards, each in its own divisions. Shows both
    /// channels, also if they are not enabled in the normal view.
    fn xy_panel(&self, ui: &mut egui::Ui) {
        let v_per_div = [0, 1].map(|ch| f64::from(self.volts_per_div(ch)));
        let offset = [self.ch1_offset, self.ch2_offset].map(f64::from);
        let to_volts = move |ch: usize, div: f64| (div - offset[ch]) * v_per_div[ch];
        let to_div = |ch: usize, volts: f32| f64::from(volts) / v_per_div[ch] + offset[ch];
        let units = self.unit_names().map(str::to_string);
        let axis = |hints: AxisHints<'static>, ch: usize| {
            let unit = units[ch].clone();
            let per_div = measure::short(v_per_div[ch], &unit);
            hints
                .label(egui::RichText::new(format!("{}  {per_div}/div", CH_NAMES[ch])).color(CH_COLORS[ch]))
                .formatter(move |mark, _| {
                    whole_division(mark.value)
                        .map(|div| measure::short(to_volts(ch, div), &unit))
                        .unwrap_or_default()
                })
        };
        let hover_units = self.unit_names();
        Plot::new("xy")
            // V/DIV and offset do the same, and keep the divisions square.
            .allow_drag(false)
            .allow_scroll(false)
            .allow_zoom(false)
            .allow_boxed_zoom(false)
            .height(ui.available_height())
            .width(ui.available_width() - 10.0)
            .allow_double_click_reset(false)
            .x_grid_spacer(uniform_grid_spacer(|_| [0.2, 1.0, 4.0]))
            .y_grid_spacer(uniform_grid_spacer(|_| [0.2, 1.0, 4.0]))
            .custom_x_axes(vec![axis(AxisHints::new_x(), 0).label_spacing(egui::Rangef::new(30.0, 50.0))])
            .custom_y_axes(vec![axis(AxisHints::new_y(), 1)])
            .label_formatter(move |_, point| {
                let volts = |ch: usize, div| measure::with_prefix(to_volts(ch, div), hover_units[ch]);
                format!("CH1: {}\nCH2: {}", volts(0, point.x), volts(1, point.y))
            })
            .show(ui, |plot_ui| {
                // Square divisions, and at least 4 in every direction
                let size = plot_ui.response().rect.size();
                let ratio = f64::from(size.x / size.y.max(1.0)).clamp(0.1, 10.0);
                let x = Y_HALF_DIVS * ratio.max(1.0);
                let y = Y_HALF_DIVS / ratio.min(1.0);
                plot_ui.set_plot_bounds(PlotBounds::from_min_max([-x, -y], [x, y]));
                let points: PlotPoints =
                    self.shown.iter().map(|&(v1, v2)| [to_div(0, v1), to_div(1, v2)]).collect();
                plot_ui.line(Line::new("XY", points).color(XY_COLOR).width(1.5_f32));
            });
    }

    fn raw_log_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Raw Byte Log");
            if ui.button("Clear").clicked() {
                self.raw_log.clear();
            }
        });
        ui.label(
            "Undecoded stream bytes, one line per sector: sample pairs and FF 02 blocks.",
        );
        ui.separator();
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &self.raw_log {
                    ui.monospace(line);
                }
            });
    }
}

/// Part of the left panel that can be closed; remembered between sessions.
fn section(ui: &mut egui::Ui, id: &str, title: &str, close: bool, add: impl FnOnce(&mut egui::Ui)) {
    egui::CollapsingHeader::new(egui::RichText::new(title).heading())
        .id_salt(id)
        .open(close.then_some(false))
        .show_unindented(ui, add);
}

/// Shows where 0 V of a channel is, at the side of its axis: CH1 left, CH2
/// right. Dragging it moves the trace. Comes after the plot, so that it gets
/// the mouse first.
fn zero_marker(ui: &mut egui::Ui, channel: usize, offset: &mut f32, transform: &PlotTransform) {
    const SIZE: egui::Vec2 = egui::vec2(20.0, 16.0);
    let frame = transform.frame();
    // Stays at the edge when zoomed in elsewhere.
    let y = transform.position_from_point(&[0.0, f64::from(*offset)].into()).y.clamp(frame.top(), frame.bottom());
    let (edge, inwards) = if channel == 0 { (frame.left(), 1.0) } else { (frame.right(), -1.0) };
    let tip = egui::pos2(edge + inwards * SIZE.x, y);
    let rect = egui::Rect::from_two_pos(tip, egui::pos2(edge, y)).expand2(egui::vec2(0.0, SIZE.y / 2.0));

    let response = ui
        .interact(rect, ui.id().with(("zero marker", channel)), egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::ResizeVertical);
    if response.double_clicked() {
        *offset = 0.0;
    } else if response.dragged() && let Some(pos) = response.interact_pointer_pos() {
        // In steps of 0.1 division, half a minor grid line
        let divisions = transform.value_from_position(pos).y.clamp(-Y_HALF_DIVS, Y_HALF_DIVS);
        *offset = ((divisions * 10.0).round() / 10.0 + 0.0) as f32; // + 0.0: no "-0.0"
    }
    let active = response.hovered() || response.dragged();
    if !response.dragged() {
        response.on_hover_text(format!("0 V of {}. Drag to move, double-click for the middle", CH_NAMES[channel]));
    }

    let shoulder = tip.x - inwards * SIZE.y / 2.0;
    let half = SIZE.y / 2.0;
    let mut corners = vec![
        egui::pos2(edge, y - half),
        egui::pos2(shoulder, y - half),
        tip,
        egui::pos2(shoulder, y + half),
        egui::pos2(edge, y + half),
    ];
    if channel == 1 {
        corners.reverse(); // always clockwise
    }
    let color = CH_COLORS[channel];
    let border = if active { egui::Stroke::new(1.5_f32, egui::Color32::WHITE) } else { egui::Stroke::NONE };
    let painter = ui.painter().with_clip_rect(frame.expand2(egui::vec2(1.0, half)));
    painter.add(egui::Shape::convex_polygon(corners, color, border));
    painter.text(
        egui::pos2((edge + shoulder) / 2.0 + inwards, y),
        egui::Align2::CENTER_CENTER,
        channel + 1,
        egui::FontId::proportional(13.0),
        egui::Color32::BLACK,
    );
}

/// Halfway between the lowest and highest, `None` if those are too close
fn middle(samples: &[f32], min_vpp: f32) -> Option<f32> {
    let min = samples.iter().copied().fold(f32::INFINITY, f32::min);
    let max = samples.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    (max - min > min_vpp).then_some((min + max) / 2.0)
}

fn average_name(screens: usize) -> String {
    if screens > 1 { format!("{screens} screens") } else { "Off".into() }
}

/// Asks for a picture of the window, see `save_image`.
fn request_image(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
}

/// Only whole divisions get a number along the axis.
fn whole_division(value: f64) -> Option<f64> {
    ((value - value.round()).abs() < 1e-6).then(|| value.round())
}

/// Average of the newest `n` values.
fn average(buf: &VecDeque<f32>, n: usize) -> f32 {
    let n = n.min(buf.len());
    if n == 0 { 0.0 } else { buf.iter().rev().take(n).sum::<f32>() / n as f32 }
}

fn vpp(buf: &VecDeque<f32>) -> Option<f32> {
    if buf.is_empty() { return None; }
    let max = buf.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
    let min = buf.iter().cloned().fold(f32::INFINITY, f32::min);
    Some(max - min)
}
