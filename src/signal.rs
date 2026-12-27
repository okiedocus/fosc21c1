//! `--signal <Hz> <percent high>`: measures a known square wave on CH1 at every
//! suitable Time/DIV, with the measurement and trigger code of the UI, and
//! compares. The signal comes from `tools/esp32-signal`, 0 to 3.3 V.

use std::time::{Duration, Instant};

use crate::device::{self, DeviceCmd, DeviceHandle, DeviceMsg};
use crate::measure::{Cycles, EdgeTimes};
use crate::protocol::{self, Chunk, Settings, TIME_PER_DIV, VOLTS_PER_DIV};
use crate::trigger::{Edge, Kind, Trigger};

const HIGH: f32 = 3.3;
/// Same as in the UI
const SCREENS: usize = 8;

fn volt_idx(volts: f32) -> usize {
    VOLTS_PER_DIV.iter().position(|v| v.1 == volts).expect("in the table")
}

/// Good data starts about 1.9 s after a change of V/DIV.
const RANGE_SETTLE: Duration = Duration::from_millis(2300);

struct Scope(DeviceHandle);

impl Scope {
    fn apply(&self, settings: Settings) -> Result<(), String> {
        self.0.tx.send(DeviceCmd::Apply(settings)).map_err(|e| e.to_string())?;
        while !matches!(self.next(Duration::from_secs(4))?, Some(DeviceMsg::Applied { .. })) {}
        Ok(())
    }

    /// `None` when nothing came in time
    fn next(&self, time: Duration) -> Result<Option<DeviceMsg>, String> {
        match self.0.rx.recv_timeout(time) {
            Ok(DeviceMsg::WriteFailed(error) | DeviceMsg::Reconnecting { error }) => Err(error),
            Ok(DeviceMsg::Disconnected { error }) => Err(error.unwrap_or_default()),
            Ok(message) => Ok(Some(message)),
            Err(_) => Ok(None),
        }
    }

    /// Recordings without missing samples in between; a burst is always separate.
    fn collect(&self, time: Duration) -> Result<Vec<Chunk>, String> {
        let start = Instant::now();
        let mut parts: Vec<Chunk> = Vec::new();
        let mut gap = true;
        while let Some(left) = time.checked_sub(start.elapsed()) {
            match self.next(left)? {
                Some(DeviceMsg::Gap { .. }) => gap = true,
                Some(DeviceMsg::Samples(c, _)) => match parts.last_mut() {
                    Some(last) if !gap && !c.burst && last.pairs_per_screen == c.pairs_per_screen => {
                        last.samples.extend(c.samples)
                    }
                    _ => {
                        gap = false;
                        parts.push(c);
                    }
                },
                _ => {}
            }
        }
        Ok(parts)
    }
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

pub fn test() -> Result<(), String> {
    let arg = |n| std::env::args().nth(n).and_then(|a| a.parse::<f64>().ok());
    let (Some(hz), Some(percent)) = (arg(2), arg(3)) else {
        return Err("give the signal: --signal <Hz> <percent high>".into());
    };
    let path = device::list_devices().into_iter().next().ok_or("No scope found")?;
    let scope = Scope(DeviceHandle::spawn());
    scope.0.tx.send(DeviceCmd::Connect(path)).map_err(|e| e.to_string())?;

    // The first look, at 1 V/DIV, tells whether the probe is at 1x or 10x.
    let one = volt_idx(1.0);
    let mut settings = Settings { time_idx: 13, ch1_volt_idx: one, ch2_volt_idx: one, selected: 0 };
    scope.apply(settings)?;
    scope.collect(RANGE_SETTLE)?;
    let first = scope.collect(Duration::from_millis(700))?;
    let raw = || first.iter().flat_map(|c| &c.samples).map(|s| s.0);
    let (Some(min), Some(max)) = (raw().min(), raw().max()) else {
        return Err("no samples".into());
    };
    let probe = if max - min > 40 { 1.0 } else { 10.0 };
    if probe == 10.0 {
        settings.ch1_volt_idx = volt_idx(0.1);
        scope.apply(settings)?;
        scope.collect(RANGE_SETTLE)?;
    }
    println!("{hz} Hz, {percent} % high. ADC {min}..{max} at 1 V/DIV: probe at {probe}x");

    println!(
        "{:>6} {:>6} {:>8} {:>4} {:>11} {:>7} {:>7} {:>6} {:>6} {:>10} {:>10} {:>6} {:>8}",
        "T/DIV", "pairs", "step", "recs", "Hz", "error", "duty", "low", "high", "rise", "fall", "trig", "jitter"
    );
    for (time_idx, t) in TIME_PER_DIV[..protocol::DEVICE_TIMEBASES].iter().enumerate() {
        let periods = hz * t.seconds * protocol::X_DIVS as f64;
        if !(1.0..=100.0).contains(&periods) {
            continue;
        }
        scope.apply(Settings { time_idx, ..settings })?;
        scope.collect(Duration::from_millis(400))?;
        let parts = scope.collect(Duration::from_millis(1000))?;
        report(time_idx, &parts, hz, settings.ch1_volt_idx, probe);
    }
    Ok(())
}

fn report(time_idx: usize, parts: &[Chunk], hz: f64, volt_idx: usize, probe: f32) {
    let label = TIME_PER_DIV[time_idx].label;
    let Some(pairs) = parts.last().map(|c| c.pairs_per_screen) else {
        println!("{label:>6} no samples");
        return;
    };
    let dt = protocol::sample_step(time_idx, pairs);
    let per_div = VOLTS_PER_DIV[volt_idx].1 * probe;
    let trigger = Trigger { kind: Kind::Edge, level: HIGH / 2.0, hysteresis: 0.15 * per_div, edge: Edge::Rising };

    let (mut frequency, mut duty) = (Vec::new(), Vec::new());
    let (mut rise, mut fall) = (Vec::new(), Vec::new());
    let (mut low, mut high) = (f32::MAX, f32::MIN);
    let (mut screens, mut triggered, mut jitter) = (0, 0, 0f64);
    let mut clipped = false;
    for part in parts.iter().filter(|p| p.pairs_per_screen == pairs) {
        clipped |= part.samples.iter().any(|s| protocol::is_out_of_range(s.0));
        let volts: Vec<f32> =
            part.samples.iter().map(|s| protocol::adc_to_volts(s.0, 0, volt_idx, probe)).collect();
        low = volts.iter().copied().fold(low, f32::min);
        high = volts.iter().copied().fold(high, f32::max);
        let newest = &volts[volts.len().saturating_sub(SCREENS * pairs)..];
        if let Some(c) = Cycles::find(newest, dt, 0.32 * per_div) {
            frequency.push(c.frequency());
            duty.push(100.0 * c.duty);
        }
        let edges = EdgeTimes::find(newest, dt, 0.32 * per_div);
        rise.extend(edges.rise);
        fall.extend(edges.fall);

        // What the screen would show for every new screenful
        let window = if part.burst { pairs } else { 3 * pairs };
        for samples in volts.windows(window).step_by(pairs) {
            screens += 1;
            let view = if part.burst {
                trigger.view_burst(samples)
            } else {
                trigger.views_stream(samples, pairs).last()
            };
            let Some(view) = view else { continue };
            triggered += 1;
            // Crossings in the picture belong whole periods from the middle.
            for p in trigger.crossings(&samples[view.start..view.start + view.len]) {
                let cycles = (p + view.x0 - pairs as f64 / 2.0) * dt * hz;
                jitter = jitter.max((cycles - cycles.round()).abs() / hz);
            }
        }
    }
    let edge = |times: &[f64]| {
        if times.is_empty() { "-".into() } else { EdgeTimes::show(mean(times), dt) }
    };
    let (f, d) = (mean(&frequency), mean(&duty));
    println!(
        "{label:>6} {pairs:>6} {:>6.1}us {:>4} {f:>11.2} {:>6.2}% {d:>6.2}% {low:>6.2} {high:>6.2} {:>10} {:>10} {:>5.0}% {:>6.1}us{}",
        dt * 1e6,
        parts.len(),
        100.0 * (f / hz - 1.0),
        edge(&rise),
        edge(&fall),
        100.0 * triggered as f64 / screens as f64,
        jitter * 1e6,
        if clipped { " OUT OF RANGE" } else { "" }
    );
}
