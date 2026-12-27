//! Long recordings: writes a line to a CSV file at a fixed interval.
//!
//! Runs in the device thread, so that a minimised or busy window does not
//! matter.

use crate::clock;
use crate::export;
use crate::units::Unit;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Seconds per line that the app offers
pub const INTERVALS: [f64; 5] = [0.1, 1.0, 10.0, 60.0, 600.0];

/// After a crash of the app at most this much is lost …
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
/// … and after a power failure this much.
const SYNC_INTERVAL: Duration = Duration::from_secs(10);
/// Seconds
const MAX_LAG_JUMP: f64 = 5.0;

#[derive(Debug, Clone)]
pub struct Options {
    pub folder: PathBuf,
    /// Start of the file name
    pub prefix: &'static str,
    /// Seconds per line
    pub interval: f64,
    pub enabled: [bool; 2],
    pub probe: [f32; 2],
    pub units: [Unit; 2],
    pub decimal_comma: bool,
}

#[derive(Clone, Copy)]
struct Range {
    sum: f64,
    min: f32,
    max: f32,
}

const EMPTY: Range = Range { sum: 0.0, min: f32::INFINITY, max: f32::NEG_INFINITY };

/// The samples of the line that is being filled
struct Line {
    /// Line number since the start, also for intervals without samples
    index: u64,
    count: u32,
    channels: [Range; 2],
}

pub struct Recorder {
    out: BufWriter<File>,
    path: PathBuf,
    options: Options,
    started: SystemTime,
    /// Uninterrupted samples: start in seconds, and samples since then
    /// How far the newest sample was behind the clock at the last `push`
    lag: f64,
    segment: Option<(f64, u64)>,
    /// Time of the newest sample in seconds
    time: f64,
    line: Line,
    flushed: Instant,
    synced: Instant,
}

impl Recorder {
    pub fn start(options: Options) -> io::Result<Self> {
        let (file, path) = export::create(&options.folder, options.prefix, "csv")?;
        let mut out = BufWriter::new(file);
        let separator = if options.decimal_comma { ';' } else { ',' };
        write!(out, "Time (s)")?;
        for ch in (0..2).filter(|&ch| options.enabled[ch]) {
            for what in ["average", "min", "max"] {
                write!(out, "{separator}CH{} {what} ({})", ch + 1, options.units[ch].name)?;
            }
        }
        writeln!(out, "{separator}Clock")?;
        out.flush()?;
        Ok(Self {
            out,
            path,
            options,
            started: SystemTime::now(),
            segment: None,
            lag: 0.0,
            time: 0.0,
            line: Line { index: 0, count: 0, channels: [EMPTY; 2] },
            flushed: Instant::now(),
            synced: Instant::now(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Attenuation of the probe and unit of a channel
    pub fn scale(&self, channel: usize) -> (f32, &Unit) {
        (self.options.probe[channel], &self.options.units[channel])
    }

    /// Seconds since the start, up to the newest sample
    pub fn time(&self) -> f64 {
        self.time
    }

    /// Samples were lost: take the time of the next ones from the clock.
    pub fn interrupt(&mut self) {
        self.segment = None;
    }

    /// Adds samples in the unit of the channel, `dt` seconds apart. Returns true when the file
    /// was brought up to date, about once per second.
    pub fn push(&mut self, samples: &[[f32; 2]], dt: f64) -> io::Result<bool> {
        let now = self.started.elapsed().unwrap_or_default().as_secs_f64();
        self.push_at(samples, dt, now)?;
        if self.flushed.elapsed() < FLUSH_INTERVAL {
            return Ok(false);
        }
        self.flushed = Instant::now();
        self.out.flush()?;
        if self.synced.elapsed() >= SYNC_INTERVAL {
            self.synced = Instant::now();
            self.out.get_ref().sync_data()?;
        }
        Ok(true)
    }

    fn push_at(&mut self, samples: &[[f32; 2]], dt: f64, now: f64) -> io::Result<()> {
        let lag = |(start, count)| now - (start + (count as f64 + samples.len() as f64) * dt);
        // Suddenly far behind: the computer was asleep, which the numbering of
        // the data does not always show. Slow drift is left alone.
        if self.segment.is_some_and(|s| lag(s) > self.lag + MAX_LAG_JUMP) {
            self.segment = None;
        }
        let (start, mut count) = self.segment.unwrap_or_else(|| {
            // The newest of these samples was measured just now.
            ((now - samples.len() as f64 * dt).max(self.time), 0)
        });
        self.lag = lag((start, count));
        for sample in samples {
            self.time = start + count as f64 * dt;
            count += 1;
            let index = (self.time / self.options.interval) as u64;
            if index != self.line.index {
                self.write_line()?;
                self.line = Line { index, count: 0, channels: [EMPTY; 2] };
            }
            self.line.count += 1;
            for (range, &volts) in self.line.channels.iter_mut().zip(sample) {
                range.sum += f64::from(volts);
                range.min = range.min.min(volts);
                range.max = range.max.max(volts);
            }
        }
        self.segment = Some((start, count));
        Ok(())
    }

    fn write_line(&mut self) -> io::Result<()> {
        if self.line.count == 0 {
            return Ok(());
        }
        let separator = if self.options.decimal_comma { ';' } else { ',' };
        let mut text = format!("{:.1}", self.line.index as f64 * self.options.interval);
        for (range, _) in self.line.channels.iter().zip(self.options.enabled).filter(|(_, on)| *on) {
            let average = range.sum / f64::from(self.line.count);
            text += &format!("{separator}{average:.6}{separator}{:.6}{separator}{:.6}", range.min, range.max);
        }
        if self.options.decimal_comma {
            text = text.replace('.', ",");
        }
        // Asked again for every line: the clock can change to summer time.
        let since_start = Duration::from_secs_f64(self.line.index as f64 * self.options.interval);
        writeln!(self.out, "{text}{separator}{}", clock::text(clock::local(self.started + since_start)))
    }

    /// Writes the last, partly filled line and closes the file.
    pub fn finish(mut self) -> io::Result<PathBuf> {
        self.write_line()?;
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        Ok(self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, enabled: [bool; 2], decimal_comma: bool, f: impl FnOnce(&mut Recorder)) -> String {
        let folder = std::env::temp_dir().join(format!("fosc21c1-{name}-{}", std::process::id()));
        let options = Options { folder: folder.clone(), prefix: "rec", interval: 1.0, enabled, probe: [1.0; 2], units: Default::default(), decimal_comma };
        let mut recorder = Recorder::start(options).unwrap();
        f(&mut recorder);
        let path = recorder.finish().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(folder).unwrap();
        // The clock depends on when and where the test runs.
        let separator = if decimal_comma { ';' } else { ',' };
        let mut lines = text.lines().map(|l| l.rsplit_once(separator).unwrap());
        let (header, clock) = lines.next().unwrap();
        assert_eq!(clock, "Clock");
        let mut start = None;
        lines.fold(format!("{header}\n"), |text, (line, clock)| {
            let time: f64 = line.split(separator).next().unwrap().replace(',', ".").parse().unwrap();
            let clock = clock::parse(clock).unwrap() - time as i64;
            // Whole quarters: summer time can start or end during the test.
            assert_eq!((clock - *start.get_or_insert(clock)) % 900, 0);
            text + line + "\n"
        })
    }

    #[test]
    fn a_short_peak_is_kept() {
        let text = record("peak", [true, true], false, |r| {
            let mut samples = [[1.0, -2.0]; 25];
            samples[3] = [3.5, -2.0];
            // In parts, as they arrive
            r.push_at(&samples[..7], 0.1, 0.7).unwrap();
            r.push_at(&samples[7..], 0.1, 4.0).unwrap(); // a bit late: no gap
        });
        assert_eq!(
            text,
            "Time (s),CH1 average (V),CH1 min (V),CH1 max (V),CH2 average (V),CH2 min (V),CH2 max (V)\n\
             0.0,1.250000,1.000000,3.500000,-2.000000,-2.000000,-2.000000\n\
             1.0,1.000000,1.000000,1.000000,-2.000000,-2.000000,-2.000000\n\
             2.0,1.000000,1.000000,1.000000,-2.000000,-2.000000,-2.000000\n"
        );
    }

    #[test]
    fn continues_at_the_right_time_after_an_interruption() {
        let text = record("gap", [false, true], true, |r| {
            r.push_at(&[[0.0, 1.0]; 10], 0.1, 1.0).unwrap();
            r.interrupt();
            r.push_at(&[[0.0, 2.0]; 5], 0.1, 7200.75).unwrap();
            r.interrupt();
            // The clock was set back: time must not
            r.push_at(&[[0.0, 3.0]; 5], 0.1, 10.0).unwrap();
        });
        assert_eq!(
            text,
            "Time (s);CH2 average (V);CH2 min (V);CH2 max (V)\n\
             0,0;1,000000;1,000000;1,000000\n\
             7200,0;2,444444;2,000000;3,000000\n\
             7201,0;3,000000;3,000000;3,000000\n"
        );
    }

    #[test]
    fn right_time_after_sleep_but_no_gap_from_drift() {
        let text = record("sleep", [true, false], false, |r| {
            // The scope runs 1 % slow: 10 s behind after 1000 s
            for i in 1..=1000 {
                r.push_at(&[[1.0, 0.0]; 10], 0.1, f64::from(i) * 1.01).unwrap();
            }
            // The computer slept for 80 s; nothing reported lost samples.
            r.push_at(&[[1.0, 0.0]; 10], 0.1, 1091.0).unwrap();
            r.push_at(&[[1.0, 0.0]; 10], 0.1, 1092.0).unwrap();
        });
        let times: Vec<&str> = text.lines().skip(1).map(|l| l.split(',').next().unwrap()).collect();
        assert_eq!(times.len(), 1002);
        assert_eq!(times[998..], ["998.0", "999.0", "1090.0", "1091.0"]);
    }

    #[test]
    fn many_hours_without_drift() {
        let text = record("long", [true, false], false, |r| {
            // 100 hours at 25 samples per second
            for _ in 0..100 {
                r.push_at(&vec![[0.5, 0.0]; 90_000], 0.04, 0.0).unwrap();
            }
        });
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(lines.len(), 360_000);
        assert!(lines.iter().enumerate().all(|(i, l)| l.starts_with(&format!("{i}.0,"))));
    }
}
