//! Software trigger: finds where a signal crosses a level, so that repeating
//! signals stand still on screen. The scope itself is not involved.

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Edge {
    Rising,
    Falling,
}

/// What to look for. High pulses with a rising edge, low ones with a falling edge.
/// Times are in samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// The signal crosses the level.
    Edge,
    /// The end of a pulse that is shorter or longer than this
    Pulse { shorter: bool, than: f64 },
    /// The end of a pulse that crosses the level but not this second one
    Runt { other: f32 },
    /// The signal has not crossed the level, in any direction, for this long.
    Timeout { after: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trigger {
    pub kind: Kind,
    pub level: f32,
    /// The signal must first be this far on the other side of the level, so
    /// that noise around the level does not trigger.
    pub hysteresis: f32,
    pub edge: Edge,
}

/// Which samples to draw: sample `start + k` belongs at position `k + x0`,
/// counted in samples from the left edge of the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub start: usize,
    pub len: usize,
    pub x0: f64,
}

impl View {
    /// The newest screenful, without trigger.
    pub fn newest(available: usize, screen: usize) -> Self {
        let len = available.min(screen);
        Self { start: available - len, len, x0: 0.0 }
    }
}

impl Trigger {
    /// Positions of all crossings, interpolated between samples.
    pub fn crossings(self, samples: &[f32]) -> impl Iterator<Item = f64> {
        // A falling edge is a rising edge of the inverted signal.
        let sign = if self.edge == Edge::Rising { 1.0 } else { -1.0 };
        let level = self.level * sign;
        let mut armed = false;
        let mut previous = 0.0;
        samples.iter().enumerate().filter_map(move |(i, &sample)| {
            let value = sample * sign;
            let before = std::mem::replace(&mut previous, value);
            if armed && value >= level {
                armed = false;
                let fraction = (level - before) / (value - before);
                return Some((i - 1) as f64 + f64::from(fraction));
            }
            armed |= value < level - self.hysteresis;
            None
        })
    }

    /// Where the signal has really gone to the other side of `level`: (position,
    /// whether it goes up). Always up and down in turn.
    fn sides(self, samples: &[f32], level: f32) -> Vec<(f64, bool)> {
        let mut found = Vec::new();
        let mut side = None;
        // The last crossing in every direction; the signal can still turn back.
        let mut crossed = 0.0;
        let mut before = None;
        for (i, &sample) in samples.iter().enumerate() {
            let value = sample - level;
            if let Some(b) = before && (b >= 0.0) != (value >= 0.0) {
                crossed = (i - 1) as f64 + f64::from(b / (b - value));
            }
            before = Some(value);
            let now = if value > self.hysteresis {
                true
            } else if value < -self.hysteresis {
                false
            } else {
                continue;
            };
            if side.is_some_and(|s| s != now) {
                found.push((crossed, now));
            }
            side = Some(now);
        }
        found
    }

    /// Positions of everything to trigger on, in order
    pub fn events(self, samples: &[f32]) -> Vec<f64> {
        let high = self.edge == Edge::Rising;
        // (start, end) of the pulses above or below a level
        let pulses = |level: f32| {
            let sides = self.sides(samples, level);
            let pairs = sides.windows(2).filter(|s| s[0].1 == high).map(|s| (s[0].0, s[1].0));
            pairs.collect::<Vec<_>>()
        };
        match self.kind {
            Kind::Edge => self.crossings(samples).collect(),
            Kind::Pulse { shorter: true, than } => {
                pulses(self.level).into_iter().filter(|(start, end)| end - start < than).map(|p| p.1).collect()
            }
            Kind::Pulse { shorter: false, than } => {
                // Of the first pulse the start can be missing. It is at least this long.
                let mut start = 0.0;
                let mut ends = Vec::new();
                for (position, up) in self.sides(samples, self.level) {
                    if up != high && position - start > than {
                        ends.push(position);
                    }
                    start = position;
                }
                ends
            }
            Kind::Runt { other } => {
                let (low, high_level) = (self.level.min(other), self.level.max(other));
                let (first, second) = if high { (low, high_level) } else { (high_level, low) };
                pulses(first)
                    .into_iter()
                    .filter(|&(start, end)| {
                        let inside = &samples[start.ceil() as usize..=end as usize];
                        !inside.iter().any(|&s| if high { s >= second } else { s <= second })
                    })
                    .map(|(_, end)| end)
                    .collect()
            }
            Kind::Timeout { after } => {
                let sides = self.sides(samples, self.level);
                let ends = sides.iter().skip(1).map(|s| s.0).chain([samples.len() as f64]);
                sides.iter().zip(ends).filter(|(s, end)| s.0 + after < *end).map(|(s, _)| s.0 + after).collect()
            }
        }
    }

    /// Samples needed before an event to recognise it
    pub fn history(self) -> usize {
        match self.kind {
            Kind::Edge | Kind::Runt { .. } => 0,
            Kind::Pulse { than, .. } => than.ceil() as usize,
            Kind::Timeout { after } => after.ceil() as usize,
        }
    }

    /// All events with half a screen of samples on both sides, placed in the
    /// middle of the screen. The newest is the last.
    pub fn views_stream(self, samples: &[f32], screen: usize) -> impl Iterator<Item = View> {
        let half = screen as f64 / 2.0;
        let available = samples.len();
        self.events(samples)
            .into_iter()
            .filter(move |p| *p >= half && p + half <= available as f64)
            .map(move |position| {
                let left = position - half;
                let start = left.ceil() as usize;
                View { start, len: screen.min(available - start), x0: start as f64 - left }
            })
    }

    #[cfg(test)]
    fn view_stream(self, samples: &[f32], screen: usize) -> Option<View> {
        self.views_stream(samples, screen).last()
    }

    /// For a separate recording of one screen there are no more samples, so
    /// the event nearest to the middle is used and one side stays empty.
    pub fn view_burst(self, samples: &[f32]) -> Option<View> {
        let half = samples.len() as f64 / 2.0;
        let position = self
            .events(samples)
            .into_iter()
            .min_by(|a, b| (a - half).abs().total_cmp(&(b - half).abs()))?;
        Some(View { start: 0, len: samples.len(), x0: half - position })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const SCREEN: usize = 1600;

    fn sine(len: usize, period: f32, phase: f32) -> Vec<f32> {
        (0..len).map(|i| (TAU * (i as f32 / period + phase)).sin()).collect()
    }

    fn trigger(level: f32, edge: Edge) -> Trigger {
        Trigger { kind: Kind::Edge, level, hysteresis: 0.1, edge }
    }

    /// Signal value drawn at the middle of the screen, and the next one.
    fn at_middle(samples: &[f32], view: View, screen: usize) -> (f32, f32) {
        let k = (screen as f64 / 2.0 - view.x0).floor() as usize;
        (samples[view.start + k], samples[view.start + k + 1])
    }

    #[test]
    fn stream_stands_still_for_any_phase() {
        for step in 0..50 {
            let samples = sine(4000, 333.3, step as f32 / 50.0);
            for (edge, rising) in [(Edge::Rising, true), (Edge::Falling, false)] {
                let view = trigger(0.5, edge).view_stream(&samples, SCREEN).unwrap();
                assert_eq!(view.len, SCREEN);
                assert!((0.0..1.0).contains(&view.x0));
                let (a, b) = at_middle(&samples, view, SCREEN);
                assert!((a - 0.5).abs() < 0.03 && (b - 0.5).abs() < 0.03, "{a} {b}");
                assert_eq!(b > a, rising);
            }
        }
    }

    #[test]
    fn burst_is_aligned_with_little_empty_space() {
        for step in 0..50 {
            let samples = sine(512, 100.0, step as f32 / 50.0);
            let view = trigger(0.0, Edge::Rising).view_burst(&samples).unwrap();
            let (a, b) = at_middle(&samples, view, 512);
            assert!(a <= 0.001 && b >= -0.001, "{a} {b}");
            assert!(view.x0.abs() <= 51.0); // about half a period
        }
    }

    #[test]
    fn crossing_is_interpolated() {
        let t = Trigger { kind: Kind::Edge, level: 0.25, hysteresis: 0.0, edge: Edge::Rising };
        assert_eq!(t.crossings(&[0.0, 1.0]).collect::<Vec<_>>(), [0.25]);
    }

    #[test]
    fn needs_a_real_edge() {
        let t = trigger(0.5, Edge::Rising);
        let noise: Vec<f32> = (0..4000).map(|i| if i % 2 == 0 { 0.45 } else { 0.55 }).collect();
        assert_eq!(t.view_stream(&noise, SCREEN), None);
        assert_eq!(t.view_stream(&[3.0; 4000], SCREEN), None);
        assert_eq!(t.view_burst(&[]), None);
    }

    #[test]
    fn waits_for_half_a_screen_on_both_sides() {
        let t = trigger(0.5, Edge::Rising);
        let step = |before: usize, after: usize| {
            let mut s = vec![0.0; before];
            s.resize(before + after, 1.0);
            s
        };
        assert!(t.view_stream(&step(850, 850), SCREEN).is_some());
        assert!(t.view_stream(&step(700, 1000), SCREEN).is_none());
        assert!(t.view_stream(&step(1000, 700), SCREEN).is_none());
    }

    /// Pulses of (samples, height), 100 samples low after each
    fn pulses(list: &[(usize, f32)]) -> Vec<f32> {
        let mut s = vec![0.0; 100];
        for &(len, height) in list {
            s.extend(std::iter::repeat_n(height, len));
            s.extend([0.0; 100]);
        }
        // Noise of less than the hysteresis
        s.iter().enumerate().map(|(i, v)| v + ((i * 7919) % 5) as f32 * 0.02 - 0.04).collect()
    }

    fn events(kind: Kind, edge: Edge, samples: &[f32]) -> Vec<usize> {
        let t = Trigger { kind, level: 1.0, hysteresis: 0.1, edge };
        t.events(samples).into_iter().map(|p| p.round() as usize).collect()
    }

    #[test]
    fn pulse_width() {
        let samples = pulses(&[(50, 3.0), (10, 3.0), (1, 3.0), (80, 3.0)]);
        let (up, down) = (Edge::Rising, Edge::Falling);
        let shorter = |than| Kind::Pulse { shorter: true, than };
        let longer = |than| Kind::Pulse { shorter: false, than };
        // They end at 150, 260, 361 and 541.
        assert_eq!(events(shorter(20.0), up, &samples), [260, 361]);
        assert_eq!(events(shorter(5.0), up, &samples), [361]);
        assert_eq!(events(longer(60.0), up, &samples), [541]);
        // The low times in between are about 100 samples.
        assert_eq!(events(shorter(120.0), down, &samples), [249, 359, 460]);
        assert_eq!(events(longer(120.0), down, &samples), []);
        let upside_down: Vec<f32> = samples.iter().map(|s| 3.0 - s).collect();
        assert_eq!(events(shorter(20.0), down, &upside_down), [259, 360]);
    }

    #[test]
    fn a_pulse_cut_off_by_the_window_is_not_short() {
        let samples = [vec![3.0; 10], vec![0.0; 50], vec![3.0; 10]].concat();
        assert_eq!(events(Kind::Pulse { shorter: true, than: 20.0 }, Edge::Rising, &samples), []);
    }

    #[test]
    fn a_long_pulse_counts_without_its_start() {
        let samples = [vec![3.0; 90], vec![0.0; 50], vec![3.0; 10], vec![0.0; 50]].concat();
        let kind = Kind::Pulse { shorter: false, than: 60.0 };
        assert_eq!(events(kind, Edge::Rising, &samples), [90]);
        assert_eq!(events(kind, Edge::Falling, &samples), []);
    }

    #[test]
    fn runt() {
        let samples = pulses(&[(50, 3.0), (50, 1.6), (50, 3.0), (50, 0.5)]);
        let kind = Kind::Runt { other: 2.0 };
        assert_eq!(events(kind, Edge::Rising, &samples), [299]);
        assert_eq!(events(kind, Edge::Falling, &samples), []);
        // Low pulses that do not go far enough
        let upside_down: Vec<f32> = samples.iter().map(|s| 3.0 - s).collect();
        assert_eq!(events(kind, Edge::Falling, &upside_down), [299]);
        assert_eq!(events(kind, Edge::Rising, &upside_down), []);
    }

    #[test]
    fn timeout() {
        let mut samples = pulses(&[(50, 3.0); 10]);
        let end = samples.len() - 100; // the last edge
        let kind = Kind::Timeout { after: 150.0 };
        assert_eq!(events(kind, Edge::Rising, &samples), []);
        samples.extend([0.0; 500]);
        assert_eq!(events(kind, Edge::Rising, &samples), [end + 150]);
        // Once per silence, and it does not matter whether it stays high or low
        samples.extend(pulses(&[(50, 3.0), (300, 3.0)]));
        assert_eq!(events(kind, Edge::Falling, &samples).len(), 2);
    }

    #[test]
    fn newest_screenful() {
        assert_eq!(View::newest(10, 4), View { start: 6, len: 4, x0: 0.0 });
        assert_eq!(View::newest(3, 4), View { start: 0, len: 3, x0: 0.0 });
    }
}
