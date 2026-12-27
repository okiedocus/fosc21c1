//! Measurements as a graph over time: every whole screen gives one value.

use crate::clock;
use crate::measure::{with_prefix, with_step};
use crate::replay;
use crate::statistics::Values;
use egui_plot::{AxisHints, FilledArea, Line, Plot, PlotBounds, PlotPoints, Points, uniform_grid_spacer};
use std::fmt::Write;

/// CH1, CH2 and the math channel
pub const SERIES: usize = 3;
/// Seconds; 0 for everything
pub const WINDOWS: [f64; 5] = [0.0, 60.0, 600.0, 3600.0, 86_400.0];
/// At this number of points two become one, so that it never ends.
const MAX_POINTS: usize = 3000;
/// Seconds per point in the beginning
const FIRST_INTERVAL: f64 = 0.05;
/// Seconds without values, besides the time a screen takes, before the line is interrupted
const MAX_PAUSE: f64 = 3.0;
const Y_AXIS_WIDTH: f32 = 90.0;

/// The values of a measurement during one interval
#[derive(Debug, Clone, Copy, PartialEq)]
struct Span {
    count: u32,
    mean: f64,
    min: f64,
    max: f64,
}

impl Span {
    fn join(self, other: Self) -> Self {
        let count = self.count + other.count;
        Self {
            count,
            mean: self.mean + (other.mean - self.mean) * f64::from(other.count) / f64::from(count),
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

struct Point {
    /// Time in intervals since the start
    index: u64,
    /// Nothing was measured just before this one.
    after_break: bool,
    spans: [[Option<Span>; 9]; SERIES],
}

impl Point {
    fn join(&mut self, other: &Self) {
        self.after_break |= other.after_break;
        for (a, b) in self.spans.iter_mut().flatten().zip(other.spans.iter().flatten()) {
            *a = match (*a, *b) {
                (Some(a), Some(b)) => Some(a.join(b)),
                (a, b) => a.or(b),
            };
        }
    }
}

pub struct Trend {
    points: Vec<Point>,
    interval: f64,
    broken: bool,
}

impl Default for Trend {
    fn default() -> Self {
        Self { points: Vec::new(), interval: FIRST_INTERVAL, broken: true }
    }
}

/// What to show of a series
pub struct Series<'a> {
    pub index: usize,
    pub name: &'a str,
    /// Of the chosen measurement
    pub unit: String,
    pub color: egui::Color32,
}

impl Trend {
    /// Adds the measurements of a screen of `duration` seconds, at `time` seconds since the start.
    pub fn add(&mut self, time: f64, duration: f64, values: [Option<Values>; SERIES]) {
        // For example because the computer slept
        self.broken |= self.points.last().is_some_and(|last| time - self.time(last) > 2.0 * duration + MAX_PAUSE.max(self.interval));
        let single = |v: f64| Span { count: 1, mean: v, min: v, max: v };
        let point = Point {
            index: (time / self.interval) as u64,
            after_break: std::mem::take(&mut self.broken),
            spans: values.map(|series| series.map_or([None; 9], |v| v.map(|v| v.map(single)))),
        };
        match self.points.last_mut() {
            Some(last) if last.index >= point.index => last.join(&point),
            _ => self.points.push(point),
        }
        if self.points.len() > MAX_POINTS {
            self.interval *= 2.0;
            let mut joined: Vec<Point> = Vec::with_capacity(MAX_POINTS);
            for mut point in self.points.drain(..) {
                point.index /= 2;
                match joined.last_mut() {
                    Some(last) if last.index == point.index => last.join(&point),
                    _ => joined.push(point),
                }
            }
            self.points = joined;
        }
    }

    /// The next point is not connected to the previous one.
    pub fn interrupt(&mut self) {
        self.broken = true;
    }

    /// Removes the values of one series, when they have got another meaning.
    pub fn clear_series(&mut self, series: usize) {
        for point in &mut self.points {
            point.spans[series] = [None; 9];
        }
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    fn time(&self, point: &Point) -> f64 {
        (point.index as f64 + 0.5) * self.interval
    }

    /// The visible part in seconds: the last `window` seconds, or everything if that is 0
    fn view(&self, window: f64) -> (f64, f64) {
        let (Some(first), Some(last)) = (self.points.first(), self.points.last()) else {
            return (0.0, 1.0);
        };
        let (first, last) = (self.time(first), self.time(last));
        let from = if window > 0.0 { last - window } else { first };
        (from.max(first), last.max(from.max(first) + 1.0))
    }

    /// Connected pieces of a measurement: (time, values)
    fn pieces(&self, series: usize, measurement: usize, from: f64) -> Vec<Vec<(f64, Span)>> {
        let mut pieces: Vec<Vec<(f64, Span)>> = Vec::new();
        let mut connected = false;
        let first = self.points.partition_point(|p| self.time(p) < from);
        for point in &self.points[first..] {
            let Some(span) = point.spans[series][measurement] else {
                connected = false;
                continue;
            };
            if !connected || point.after_break {
                pieces.push(Vec::new());
            }
            connected = true;
            pieces.last_mut().expect("just added").push((self.time(point), span));
        }
        pieces
    }

    /// In the form that `replay.rs` can open. Series without values are left out.
    pub fn to_csv(&self, measurement: usize, series: &[Series], start: i64, decimal_comma: bool) -> String {
        let separator = if decimal_comma { ';' } else { ',' };
        let used = |s: &&Series| self.points.iter().any(|p| p.spans[s.index][measurement].is_some());
        let series: Vec<&Series> = series.iter().filter(used).collect();
        let mut csv = String::from("Time (s)");
        for s in &series {
            for what in ["average", "min", "max"] {
                let _ = write!(csv, "{separator}{} {what} ({})", s.name, s.unit);
            }
        }
        let _ = writeln!(csv, "{separator}Clock");
        for point in &self.points {
            if series.iter().all(|s| point.spans[s.index][measurement].is_none()) {
                continue;
            }
            let mut line = format!("{:.3}", self.time(point));
            for s in &series {
                let _ = match point.spans[s.index][measurement] {
                    Some(v) => write!(line, "{separator}{:.9}{separator}{:.9}{separator}{:.9}", v.mean, v.min, v.max),
                    None => write!(line, "{separator}{separator}{separator}"),
                };
            }
            if decimal_comma {
                line = line.replace('.', ",");
            }
            let clock = clock::text(start + self.time(point) as i64);
            let _ = writeln!(csv, "{line}{separator}{clock}");
        }
        csv
    }

    /// `start` is the local time at time 0.
    pub fn show(&self, ui: &mut egui::Ui, measurement: usize, series: &[Series], window: f64, start: i64) {
        let height = ui.available_height() / series.len().max(1) as f32 - ui.spacing().item_spacing.y;
        for s in series {
            ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| {
                self.graph(ui, measurement, s, window, start as f64);
            });
        }
    }

    fn graph(&self, ui: &mut egui::Ui, measurement: usize, series: &Series, window: f64, start: f64) {
        let (from, to) = self.view(window);
        let pieces = self.pieces(series.index, measurement, from);
        let total = pieces.iter().flatten().map(|p| p.1).reduce(Span::join);
        let unit = &series.unit[..];
        let value = |v: f64| with_prefix(v, unit);
        let newest = self.points.last().and_then(|p| p.spans[series.index][measurement]);
        let text = match total {
            Some(t) => format!(
                "{}now {}   average {}   min {}   max {}",
                if t.count > 1 { "" } else { "one screen so far:  " },
                newest.map_or_else(|| "–".into(), |n| value(n.mean)),
                value(t.mean),
                value(t.min),
                value(t.max)
            ),
            None => "no values".into(),
        };
        ui.colored_label(series.color, format!("{}  {text}", series.name));
        let (bottom, top) = total.map_or((-1.0, 1.0), |t| y_range(t.min, t.max));
        let largest = bottom.abs().max(top.abs());

        let time_axis = AxisHints::new_x()
            .label_spacing(egui::Rangef::new(45.0, 65.0))
            .formatter(move |mark, _| clock::label(start + mark.value, mark.step_size));
        Plot::new(("trend", series.index))
            .height(ui.available_height() - ui.spacing().item_spacing.y)
            .width(ui.available_width() - 10.0)
            .allow_drag(false)
            .allow_scroll(false)
            .allow_zoom(false)
            .allow_boxed_zoom(false)
            .allow_double_click_reset(false)
            .y_axis_min_width(Y_AXIS_WIDTH)
            .x_grid_spacer(move |input| replay::grid(input, start))
            .y_grid_spacer(uniform_grid_spacer(|input| {
                let step = 10f64.powf(input.base_step_size.log10().ceil());
                [step, step * 5.0, step * 10.0]
            }))
            .custom_x_axes(vec![time_axis])
            .y_axis_formatter(|mark, _| with_step(mark.value, mark.step_size, largest, unit))
            .label_formatter(|_, point| {
                let all = pieces.iter().flatten();
                let nearest = all.min_by(|a, b| (a.0 - point.x).abs().total_cmp(&(b.0 - point.x).abs()));
                nearest.map_or_else(String::new, |(time, v)| {
                    let mut text = format!("{}\n{}", clock::text((start + time) as i64), value(v.mean));
                    if v.count > 1 {
                        text += &format!("\n{} … {}", value(v.min), value(v.max));
                    }
                    text
                })
            })
            .show(ui, |plot_ui| {
                plot_ui.set_plot_bounds(PlotBounds::from_min_max([from, bottom], [to, top]));
                for piece in &pieces {
                    if let [(time, v)] = piece[..] {
                        plot_ui.points(Points::new("", [time, v.mean]).color(series.color).radius(2.0_f32));
                        continue;
                    }
                    let column = |f: fn(&Span) -> f64| piece.iter().map(|p| f(&p.1)).collect::<Vec<_>>();
                    let times: Vec<f64> = piece.iter().map(|p| p.0).collect();
                    plot_ui.add(
                        FilledArea::new("", &times, &column(|v| v.min), &column(|v| v.max))
                            .fill_color(series.color.gamma_multiply(0.35))
                            .allow_hover(false),
                    );
                    let line: PlotPoints = piece.iter().map(|p| [p.0, p.1.mean]).collect();
                    plot_ui.line(Line::new("", line).color(series.color).width(1.5_f32).allow_hover(false));
                }
            });
    }
}

/// With some space above and below. A constant value is not blown up to noise.
fn y_range(min: f64, max: f64) -> (f64, f64) {
    let middle = (min + max) / 2.0;
    let half = (0.6 * (max - min)).max(1e-4 * middle.abs()).max(1e-9);
    (middle - half, middle + half)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(v: f64) -> [Option<Values>; SERIES] {
        let mut one = [None; 9];
        one[3] = Some(v);
        [Some(one), None, None]
    }

    #[test]
    fn stays_small_and_keeps_every_value() {
        let mut trend = Trend::default();
        // Four hours, 10 screens per second, with one outlier
        for i in 0..144_000 {
            trend.add(f64::from(i) * 0.1, 0.1, values(if i == 70_000 { 99.0 } else { 50.0 }));
        }
        assert!(trend.points.len() <= MAX_POINTS && trend.points.len() > MAX_POINTS / 3);
        let pieces = trend.pieces(0, 3, 0.0);
        assert_eq!(pieces.len(), 1);
        let total = pieces[0].iter().map(|p| p.1).reduce(Span::join).unwrap();
        assert_eq!((total.count, total.min, total.max), (144_000, 50.0, 99.0));
        assert!((total.mean - (50.0 + 49.0 / 144_000.0)).abs() < 1e-9);
        let (time, _) = pieces[0].iter().find(|p| p.1.max == 99.0).unwrap();
        assert!((time - 7000.0).abs() <= trend.interval);
        let (from, to) = trend.view(600.0);
        assert!((to - from - 600.0).abs() < 1e-6 && (to - 14_400.0).abs() <= trend.interval);
    }

    #[test]
    fn pieces_end_where_nothing_was_measured() {
        let mut trend = Trend::default();
        trend.add(0.0, 1.0, values(1.0));
        trend.add(1.0, 1.0, values(2.0));
        trend.interrupt();
        trend.add(5.0, 1.0, values(3.0));
        trend.add(6.0, 1.0, [Some([None; 9]), None, None]); // no frequency
        trend.add(7.0, 1.0, values(4.0));
        let lengths = |t: &Trend| t.pieces(0, 3, 0.0).iter().map(Vec::len).collect::<Vec<_>>();
        assert_eq!(lengths(&trend), [2, 1, 1]);
        trend.add(100.0, 1.0, values(5.0)); // slept
        trend.add(164.0, 64.0, values(5.0)); // a long screen
        assert_eq!(lengths(&trend), [2, 1, 1, 2]);
        assert!(trend.pieces(1, 3, 0.0).is_empty());
        trend.clear_series(0);
        assert!(lengths(&trend).is_empty() && !trend.is_empty());
    }

    #[test]
    fn file_can_be_opened() {
        let mut trend = Trend::default();
        for i in 0..5 {
            trend.add(f64::from(i), 1.0, values(1000.0 + f64::from(i)));
        }
        let color = egui::Color32::WHITE;
        let series = |index, name| Series { index, name, unit: "Hz".into(), color };
        for decimal_comma in [false, true] {
            let csv = trend.to_csv(3, &[series(0, "CH1"), series(1, "CH2")], 1_000_000, decimal_comma);
            let header = "Time (s),CH1 average (Hz),CH1 min (Hz),CH1 max (Hz),Clock";
            assert_eq!(csv.lines().next().unwrap().replace(';', ","), header);
            assert_eq!(csv.lines().count(), 6);
            replay::check(&csv, &[1000.0, 1001.0, 1002.0, 1003.0, 1004.0], "Hz");
        }
    }

    #[test]
    fn range_for_a_constant_value() {
        let (bottom, top) = y_range(1000.0, 1000.0);
        assert!(bottom < 1000.0 && top > 1000.0);
        let (bottom, top) = y_range(0.0, 0.0);
        assert!(bottom < top);
    }
}
