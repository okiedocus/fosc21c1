//! Looking back at recordings from CSV files: those of the screen as well as
//! long ones.

use crate::clock;
use crate::measure::{short, with_prefix};
use egui_plot::{AxisHints, FilledArea, GridInput, GridMark, Line, Plot, PlotBounds, PlotPoints, Points, uniform_grid_spacer};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Space for the numbers, so that the time axes are aligned
const Y_AXIS_WIDTH: f32 = 70.0;
/// Fewest samples on screen when zoomed in
const MIN_SAMPLES: f64 = 10.0;

struct Trace {
    average: Vec<f32>,
    /// Lowest and highest value per line, in long recordings
    range: Option<(Vec<f32>, Vec<f32>)>,
}

/// One or more consecutive samples
#[derive(Debug, Clone, Copy, PartialEq)]
struct Point {
    time: f64,
    average: f64,
    min: f32,
    max: f32,
    count: usize,
}

pub struct Replay {
    name: String,
    /// In seconds, increasing
    times: Vec<f64>,
    traces: [Option<Trace>; 2],
    units: [String; 2],
    /// Normal time between two samples
    interval: f64,
    /// Local time at time zero, see `clock`; not in recordings of the screen
    start: Option<f64>,
    show_clock: bool,
    /// Lines that could not be read, for example after a power failure
    skipped: usize,
    /// Visible part, in seconds
    view: (f64, f64),
    drawn: [Option<Drawn>; 2],
}

/// Calculated points, kept until the view changes: a large file takes time
struct Drawn {
    view: (f64, f64),
    columns: usize,
    pieces: Vec<Vec<Point>>,
}

/// CSV files in the folder, newest first
pub fn files(folder: &Path) -> Vec<PathBuf> {
    let mut files: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e.eq_ignore_ascii_case("csv")))
        // Not over time
        .filter(|f| !f.file_name().to_string_lossy().contains("_bode_"))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path())))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    files.into_iter().map(|f| f.1).collect()
}

impl Replay {
    pub fn open(path: &Path) -> Result<Self, String> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let bytes = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
        Self::parse(&name, &String::from_utf8_lossy(&bytes)).map_err(|e| format!("{name}: {e}"))
    }

    fn parse(name: &str, text: &str) -> Result<Self, String> {
        let mut lines = text.split_inclusive('\n');
        let header = lines.next().unwrap_or_default().trim_end();
        let decimal_comma = header.contains(';');
        let separator = if decimal_comma { ';' } else { ',' };
        let mut names = header.split(separator);
        if names.next() != Some("Time (s)") {
            return Err("not a recording of this app".into());
        }
        let mut names: Vec<&str> = names.collect();
        let has_clock = names.last() == Some(&"Clock");
        if has_clock {
            names.pop();
        }
        // Channel, and average, lowest or highest. Others are skipped, such as the math channel.
        let mut units: [String; 2] = Default::default();
        let columns: Vec<Option<(usize, usize)>> = names
            .into_iter()
            .map(|name| {
                let (what, unit) = name.strip_suffix(')')?.rsplit_once(" (")?;
                let column = match what {
                    "CH1" | "CH1 average" => (0, 0),
                    "CH1 min" => (0, 1),
                    "CH1 max" => (0, 2),
                    "CH2" | "CH2 average" => (1, 0),
                    "CH2 min" => (1, 1),
                    "CH2 max" => (1, 2),
                    _ => return None,
                };
                units[column.0] = unit.into();
                Some(column)
            })
            .collect();

        let mut times: Vec<f64> = Vec::new();
        let mut values: [[Vec<f32>; 3]; 2] = Default::default();
        let mut skipped = 0;
        let mut start = None;
        let mut row = Vec::new();
        // The last line is incomplete while recording or after a crash.
        for line in lines.filter(|l| l.ends_with('\n')) {
            let mut line = line.trim_end();
            let mut time_of_day = None;
            if has_clock && let Some((rest, clock)) = line.rsplit_once(separator) {
                line = rest;
                time_of_day = clock::parse(clock);
            }
            row.clear();
            row.extend(line.split(separator).map_while(|field| {
                let number = if decimal_comma { field.replace(',', ".").parse() } else { field.parse() };
                number.ok().filter(|v: &f64| v.is_finite())
            }));
            let complete = row.len() == columns.len() + 1 && time_of_day.is_some() == has_clock;
            if !complete || times.last().is_some_and(|&t| row[0] <= t) {
                skipped += 1;
                continue;
            }
            times.push(row[0]);
            if start.is_none() {
                start = time_of_day.map(|t| t as f64 - row[0]);
            }
            for (column, &v) in columns.iter().zip(&row[1..]) {
                if let Some((channel, kind)) = *column {
                    values[channel][kind].push(v as f32);
                }
            }
        }
        if times.len() < 2 {
            return Err("no measurements".into());
        }

        let count = times.len();
        let traces = values.map(|[average, min, max]| {
            let range = (min.len() == count && max.len() == count).then_some((min, max));
            (average.len() == count).then_some(Trace { average, range })
        });
        if traces.iter().all(Option::is_none) {
            return Err("unknown columns".into());
        }
        let mut steps: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
        let middle = steps.len() / 2;
        let interval = *steps.select_nth_unstable_by(middle, f64::total_cmp).1;
        let view = (times[0], times[count - 1]);
        Ok(Self { name: name.into(), times, traces, units, interval, start, show_clock: true, skipped, view, drawn: [None, None] })
    }

    fn whole(&self) -> (f64, f64) {
        (self.times[0], self.times[self.times.len() - 1])
    }

    /// Keeps the width and stays within the recording.
    fn shift(&mut self, seconds: f64) {
        let (start, end) = self.whole();
        let seconds = seconds.min(end - self.view.1).max(start - self.view.0);
        self.view = (self.view.0 + seconds, self.view.1 + seconds);
    }

    /// Below 1 zooms in. The time `around` stays where it is.
    fn zoom(&mut self, factor: f64, around: f64) {
        let (start, end) = self.whole();
        let width = self.view.1 - self.view.0;
        let smallest = (MIN_SAMPLES * self.interval).min(end - start);
        let new_width = (width * factor).clamp(smallest, end - start);
        let from = around - (around - self.view.0) * new_width / width;
        let from = from.min(end - new_width).max(start);
        self.view = (from, from + new_width);
    }

    /// What to draw between two times: pieces without gaps, together at most
    /// about `columns` points unless there are many gaps.
    fn points(&self, trace: &Trace, (from, to): (f64, f64), columns: usize) -> Vec<Vec<Point>> {
        // One more on both sides, for the lines to the edges
        let first = self.times.partition_point(|&t| t < from).saturating_sub(1);
        let last = (self.times.partition_point(|&t| t <= to) + 1).min(self.times.len());
        // Steps and starts that do not depend on the exact position: otherwise
        // the picture flickers while moving.
        let step = (last - first).div_ceil(columns.max(1)).next_power_of_two();
        let first = first / step * step;

        let mut pieces: Vec<Vec<Point>> = Vec::new();
        for i in first..last {
            let time = self.times[i];
            let average = trace.average[i];
            let (min, max) = trace.range.as_ref().map_or((average, average), |r| (r.0[i], r.1[i]));
            let gap = i == first || time - self.times[i - 1] > 1.5 * self.interval;
            if gap {
                pieces.push(Vec::new());
            }
            let piece = pieces.last_mut().expect("starts with a gap");
            match piece.last_mut() {
                Some(p) if i % step != 0 => {
                    p.count += 1;
                    let weight = 1.0 / p.count as f64;
                    p.time += (time - p.time) * weight;
                    p.average += (f64::from(average) - p.average) * weight;
                    p.min = p.min.min(min);
                    p.max = p.max.max(max);
                }
                _ => piece.push(Point { time, average: average.into(), min, max, count: 1 }),
            }
        }
        pieces
    }

    /// The local time at time zero, if that is what the user wants to see
    fn clock(&self) -> Option<f64> {
        self.start.filter(|_| self.show_clock)
    }

    /// The sample at a time, as text
    fn describe(&self, channel: usize, time: f64) -> String {
        let Some(trace) = &self.traces[channel] else { return String::new() };
        let after = self.times.partition_point(|&t| t < time).min(self.times.len() - 1);
        let before = after.saturating_sub(1);
        let i = if time - self.times[before] < self.times[after] - time { before } else { after };
        let label = |time: f64| {
            let since_start = time_label(time, self.interval);
            match self.clock() {
                Some(start) => format!("{}\n{since_start}", clock::text((start + time).floor() as i64)),
                None => since_start,
            }
        };
        if (self.times[i] - time).abs() > self.interval {
            return format!("{}\nno data", label(time));
        }
        let volts = |v: f32| with_prefix(v.into(), &self.units[channel]);
        let mut text = format!("{}\n{}", label(self.times[i]), volts(trace.average[i]));
        if let Some((min, max)) = &trace.range {
            text += &format!("\n{} … {}", volts(min[i]), volts(max[i]));
        }
        text
    }

    /// Returns false when the user closes the recording.
    pub fn show(&mut self, ui: &mut egui::Ui, names: [&str; 2], colors: [egui::Color32; 2]) -> bool {
        let mut open = true;
        ui.horizontal_wrapped(|ui| {
            if ui.button("✖ Close").clicked() {
                open = false;
            }
            if ui.button("Show all").clicked() {
                self.view = self.whole();
            }
            ui.strong(&self.name);
            if let Some(start) = self.start {
                ui.label(format!("started {}", clock::text(start.round() as i64)));
                ui.checkbox(&mut self.show_clock, "Clock time")
                    .on_hover_text("Time of day along the axis, instead of the time since the start");
            }
            if self.name.starts_with("sim") {
                ui.colored_label(egui::Color32::YELLOW, "⏺ Not a real signal");
            }
            if self.skipped > 0 {
                ui.colored_label(egui::Color32::YELLOW, format!("Unreadable lines skipped: {}", self.skipped));
            }
            ui.weak("Drag to move, scroll to zoom");
        });

        let channels: Vec<usize> = (0..2).filter(|&ch| self.traces[ch].is_some()).collect();
        let spacing = ui.spacing().item_spacing.y;
        let height = ui.available_height() / channels.len() as f32 - spacing;
        for ch in channels {
            ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| {
                self.channel(ui, ch, names[ch], colors[ch]);
            });
        }
        open
    }

    fn channel(&mut self, ui: &mut egui::Ui, ch: usize, name: &str, color: egui::Color32) {
        let Some(trace) = &self.traces[ch] else { return };
        let (from, to) = self.view;
        let columns = ui.available_width() as usize;
        let drawn = self.drawn[ch].take().filter(|d| d.view == self.view && d.columns == columns);
        let drawn = drawn.unwrap_or_else(|| Drawn {
            view: self.view,
            columns,
            pieces: self.points(trace, self.view, columns),
        });
        let pieces = &drawn.pieces;

        let visible = || pieces.iter().flatten().filter(|p| (from..=to).contains(&p.time));
        let min = visible().map(|p| p.min).fold(f32::INFINITY, f32::min);
        let max = visible().map(|p| p.max).fold(f32::NEG_INFINITY, f32::max);
        let count: usize = visible().map(|p| p.count).sum();
        let volts = |v: f64| with_prefix(v, &self.units[ch]);
        let text = if count == 0 {
            "no data".into()
        } else {
            let average = visible().map(|p| p.average * p.count as f64).sum::<f64>() / count as f64;
            format!("average {}   min {}   max {}", volts(average), volts(min.into()), volts(max.into()))
        };
        ui.colored_label(color, format!("{name}  {text}   in {}", with_prefix(to - from, "s")));
        let (bottom, top) = if count == 0 { (-1.0, 1.0) } else { y_range(min.into(), max.into()) };

        let start = self.clock();
        let time_axis = AxisHints::new_x()
            .label_spacing(egui::Rangef::new(45.0, 65.0))
            .formatter(move |mark, _| match start {
                Some(start) => clock::label(start + mark.value, mark.step_size),
                None => time_label(mark.value, mark.step_size),
            });
        // Only the time can be moved and zoomed, for both channels together.
        let shown = Plot::new(("replay", ch))
            .height(ui.available_height() - ui.spacing().item_spacing.y)
            .width(ui.available_width() - 10.0)
            .allow_drag(false)
            .allow_scroll(false)
            .allow_zoom(false)
            .allow_boxed_zoom(false)
            .allow_double_click_reset(false)
            .sense(egui::Sense::click_and_drag())
            .y_axis_min_width(Y_AXIS_WIDTH)
            .x_grid_spacer(move |input| grid(input, start.unwrap_or(0.0)))
            .custom_x_axes(vec![time_axis])
            .y_axis_formatter(|mark, _| short(mark.value, &self.units[ch]))
            .label_formatter(|_, point| self.describe(ch, point.x))
            .show(ui, |plot_ui| {
                plot_ui.set_plot_bounds(PlotBounds::from_min_max([from, bottom], [to, top]));
                for piece in pieces {
                    if let [single] = piece[..] {
                        plot_ui.points(Points::new("", [single.time, single.average]).color(color).radius(2.0_f32));
                        continue;
                    }
                    if piece.iter().any(|p| p.min < p.max) {
                        let times: Vec<f64> = piece.iter().map(|p| p.time).collect();
                        let min: Vec<f64> = piece.iter().map(|p| p.min.into()).collect();
                        let max: Vec<f64> = piece.iter().map(|p| p.max.into()).collect();
                        plot_ui.add(
                            FilledArea::new("", &times, &min, &max)
                                .fill_color(color.gamma_multiply(0.35))
                                // Keeps a single short peak visible
                                .stroke(egui::Stroke::new(1.0_f32, color.gamma_multiply(0.6)))
                                .allow_hover(false),
                        );
                    }
                    let line: PlotPoints = piece.iter().map(|p| [p.time, p.average]).collect();
                    plot_ui.line(Line::new("", line).color(color).width(1.5_f32).allow_hover(false));
                }
            });

        self.drawn[ch] = Some(drawn);
        let response = shown.response;
        let seconds_per_point = (to - from) / f64::from(response.rect.width().max(1.0));
        if response.dragged() {
            self.shift(-f64::from(response.drag_delta().x) * seconds_per_point);
        }
        if let Some(pos) = response.hover_pos() {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            if scroll != 0.0 || zoom != 1.0 {
                let around = shown.transform.value_from_position(pos).x.clamp(from, to);
                self.zoom((f64::from(-scroll) / 200.0).exp() / f64::from(zoom), around);
            }
        }
        if response.double_clicked() {
            self.view = self.whole();
        }
    }
}

/// With some space above and below, also for a constant voltage
fn y_range(min: f64, max: f64) -> (f64, f64) {
    let middle = (min + max) / 2.0;
    let half = (0.55 * (max - min)).max(0.01 * middle.abs()).max(1e-3);
    (middle - half, middle + half)
}

/// Grid lines at whole seconds, minutes and hours after adding `start`
pub fn grid(input: GridInput, start: f64) -> Vec<GridMark> {
    let (from, to) = input.bounds;
    let marks = uniform_grid_spacer(time_steps)(GridInput { bounds: (from + start, to + start), ..input });
    marks.into_iter().map(|m| GridMark { value: m.value - start, ..m }).collect()
}

fn time_steps(input: GridInput) -> [f64; 3] {
    const STEPS: [f64; 9] = [1.0, 10.0, 60.0, 600.0, 3600.0, 21_600.0, 86_400.0, 864_000.0, 8_640_000.0];
    let base = input.base_step_size;
    if base <= 0.1 {
        let step = 10f64.powi(base.log10().ceil() as i32);
        return [step, 10.0 * step, 100.0 * step];
    }
    let i = STEPS.iter().position(|&s| s >= base).unwrap_or(STEPS.len()).min(STEPS.len() - 3);
    [STEPS[i], STEPS[i + 1], STEPS[i + 2]]
}

/// Like the other times in the app, but with decimals if `step` needs them.
fn time_label(time: f64, step: f64) -> String {
    if time < 100.0 || step >= 1.0 {
        return short(time, "s");
    }
    let decimals = clock::decimals(step);
    // Rounded first: never 60.0 seconds
    let scale = 10f64.powi(decimals as i32);
    let units = (time * scale).round();
    let minutes = (units / (60.0 * scale)).floor();
    let seconds = (units - minutes * 60.0 * scale) / scale;
    let (hours, minutes) = (minutes as u64 / 60, minutes as u64 % 60);
    let width = decimals + 3;
    if hours > 0 {
        format!("{hours}h {minutes:02}m {seconds:0width$.decimals$}s")
    } else {
        format!("{minutes}m {seconds:0width$.decimals$}s")
    }
}

/// For the tests of other modules that write files
#[cfg(test)]
pub fn check(csv: &str, average: &[f32], unit: &str) {
    let replay = Replay::parse("test", csv).unwrap();
    assert_eq!(replay.traces[0].as_ref().unwrap().average, average);
    assert_eq!((replay.skipped, &replay.units[0][..]), (0, unit));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::Recording;
    use crate::record::{Options, Recorder};

    /// CH1 at one line per second
    fn seconds(lines: impl Iterator<Item = (f64, f32)>) -> Replay {
        let rows: String = lines.map(|(t, v)| format!("{t},{v}\n")).collect();
        Replay::parse("test", &format!("Time (s),CH1 (V)\n{rows}")).unwrap()
    }

    #[test]
    fn reads_what_the_app_saves() {
        for decimal_comma in [true, false] {
            let samples = [(0.5, -1.0), (0.25, 2.0), (0.125, 3.0)];
            // The math channel is not shown.
            let math = Some(("CH1 × CH2".into(), "V·V".into(), &[1.0, 2.0, 3.0][..]));
            let csv = Recording { samples: &samples, enabled: [true; 2], units: ["A", "°C"], start: 0.0, dt: 1e-6, math }.to_csv(decimal_comma);
            let replay = Replay::parse("a", &csv).unwrap();
            assert_eq!(replay.traces[0].as_ref().unwrap().average, [0.5, 0.25, 0.125]);
            assert_eq!(replay.traces[1].as_ref().unwrap().average, [-1.0, 2.0, 3.0]);
            assert_eq!(replay.units, ["A", "°C"]);
            assert!((replay.interval - 1e-6).abs() < 1e-12);

            let folder = std::env::temp_dir().join(format!("fosc21c1-replay-{}", std::process::id()));
            let mut recorder = Recorder::start(Options {
                folder: folder.clone(),
                prefix: "rec",
                interval: 1.0,
                enabled: [false, true],
                probe: [1.0; 2],
                units: Default::default(),
                decimal_comma,
            })
            .unwrap();
            recorder.push(&[[0.0, 1.0], [0.0, 3.0], [0.0, 2.0], [0.0, 2.0]], 0.5).unwrap();
            let path = recorder.finish().unwrap();
            assert_eq!(files(&folder), std::slice::from_ref(&path));
            let replay = Replay::open(&path).unwrap();
            std::fs::remove_dir_all(&folder).unwrap();
            let trace = replay.traces[1].as_ref().unwrap();
            assert!(replay.traces[0].is_none() && replay.skipped == 0);
            let age = clock::local(SystemTime::now()) as f64 - replay.start.unwrap();
            assert!((0.0..5.0).contains(&age), "{age}");
            assert_eq!(trace.average, [2.0, 2.0]);
            assert_eq!(trace.range, Some((vec![1.0, 2.0], vec![3.0, 2.0])));
        }
    }

    #[test]
    fn damaged_lines_are_skipped() {
        let text = "Time (s),CH1 (V)\n0,1\n1,2\n\0\0\0\n2,x\n1,5\n3,4,5\n4,6\n5,7";
        let replay = Replay::parse("test", text).unwrap();
        assert_eq!(replay.times, [0.0, 1.0, 4.0]); // the last line is incomplete
        assert_eq!(replay.skipped, 4);

        assert!(Replay::parse("test", "").is_err());
        assert!(Replay::parse("test", "Time (s),CH1 (V)\n0,1\n").is_err());
        assert!(Replay::parse("test", "Time (s),CH3 (V)\n0,1\n1,1\n").is_err());
        assert!(Replay::parse("test", "Name;Address\nA;B\n").is_err());
    }

    #[test]
    fn clock_column() {
        let text = "Time (s),CH1 average (V),CH1 min (V),CH1 max (V),Clock\n\
                    1.0,2,1,3,2026-12-26 23:15:03\n2.0,2,1,3,2026-1\n3.0,2,1,3\n4.0,2,1,3,2026-12-26 23:15:06\n";
        let replay = Replay::parse("test", text).unwrap();
        assert_eq!((replay.times.len(), replay.skipped), (2, 2));
        assert_eq!(clock::text(replay.start.unwrap() as i64), "2026-12-26 23:15:02");
        assert!(replay.describe(0, 4.0).starts_with("2026-12-26 23:15:06\n"));

        // Lines at whole hours of the clock
        let marks = grid(GridInput { bounds: (0.0, 20_000.0), base_step_size: 100.0 }, 3000.0);
        assert!(marks.iter().any(|m| m.value == 600.0 && m.step_size == 3600.0));
    }

    #[test]
    fn short_peaks_and_gaps_stay_visible() {
        let times = (0..100_000).filter(|i| !(50_000..50_100).contains(i));
        let replay = seconds(times.map(|i| (f64::from(i), if i == 70_001 { 9.0 } else { 1.0 })));
        let trace = replay.traces[0].as_ref().unwrap();
        let pieces = replay.points(trace, replay.whole(), 1000);
        assert_eq!(pieces.len(), 2);
        let points: Vec<Point> = pieces.concat();
        assert!((500..=1002).contains(&points.len()), "{}", points.len());
        assert_eq!(points.iter().map(|p| p.count).sum::<usize>(), 99_900);
        assert_eq!(points.iter().filter(|p| p.max == 9.0).count(), 1);
        assert!(pieces[0].last().unwrap().time < 50_000.0 && pieces[1][0].time >= 50_100.0);

        // Zoomed in: every sample, and one more on both sides
        let pieces = replay.points(trace, (99.5, 110.5), 1000);
        let times: Vec<f64> = pieces.concat().iter().map(|p| p.time).collect();
        assert_eq!(times, (99..=111).map(f64::from).collect::<Vec<_>>());
    }

    #[test]
    fn view_stays_within_the_recording() {
        let mut replay = seconds((0..=1000).map(|i| (f64::from(i), 0.0)));
        replay.zoom(0.1, 500.0);
        assert_eq!(replay.view, (450.0, 550.0));
        replay.shift(-1e6);
        assert_eq!(replay.view, (0.0, 100.0));
        replay.shift(30.0);
        assert_eq!(replay.view, (30.0, 130.0));
        replay.zoom(1e-9, 50.0);
        assert!((replay.view.1 - replay.view.0 - 10.0).abs() < 1e-9);
        replay.zoom(1e9, 50.0);
        assert_eq!(replay.view, (0.0, 1000.0));
        replay.shift(5.0);
        assert_eq!(replay.view, (0.0, 1000.0));
    }

    #[test]
    fn labels_have_the_decimals_they_need() {
        assert_eq!(time_label(3723.4, 0.1), "1h 02m 03.4s");
        assert_eq!(time_label(3599.999, 0.1), "1h 00m 00.0s");
        assert_eq!(time_label(120.05, 0.01), "2m 00.05s");
        assert_eq!(time_label(3600.0, 600.0), "1h");
        assert_eq!(time_label(0.5, 0.1), "500 ms");
    }
}
