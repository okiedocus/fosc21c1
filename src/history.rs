//! The last screens, to look back at when the measurement is stopped.

use std::collections::VecDeque;
use std::time::SystemTime;

/// Screens kept: at most 13 MB
pub const MAX: usize = 1000;

#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    /// Number of the first sample. Only comparable within a run.
    pub start: u64,
    pub samples: Vec<(f32, f32)>,
    /// Position of the first sample on screen, in samples
    pub x0: f64,
    /// Sample numbers start again with every run.
    pub run: u32,
    /// Within a part no samples are missing.
    pub part: u32,
    pub at: SystemTime,
}

impl Screen {
    fn end(&self) -> u64 {
        self.start + self.samples.len() as u64
    }
}

/// `S` is what the scale of the samples depends on: all screens have the same.
pub struct History<S> {
    screens: VecDeque<Screen>,
    scale: Option<S>,
}

impl<S> Default for History<S> {
    fn default() -> Self {
        Self { screens: VecDeque::new(), scale: None }
    }
}

impl<S: PartialEq> History<S> {
    /// Call before `add`; screens with another scale are removed.
    pub fn set_scale(&mut self, scale: S) {
        if self.scale.as_ref() != Some(&scale) {
            self.screens.clear();
            self.scale = Some(scale);
        }
    }

    pub fn has_scale(&self, scale: &S) -> bool {
        self.scale.as_ref() == Some(scale)
    }

    pub fn add(&mut self, screen: Screen) {
        if self.screens.len() >= MAX {
            self.screens.pop_front();
        }
        self.screens.push_back(screen);
    }

    pub fn clear(&mut self) {
        self.screens.clear();
    }

    pub fn len(&self) -> usize {
        self.screens.len()
    }

    pub fn get(&self, index: usize) -> Option<&Screen> {
        self.screens.get(index)
    }

    /// First sample after the newest screen, 0 if that is not of this run
    pub fn end(&self, run: u32) -> u64 {
        self.screens.back().filter(|s| s.run == run).map_or(0, Screen::end)
    }

    /// Whether the newest screen is this one
    pub fn ends_with(&self, run: u32, start: u64) -> bool {
        self.screens.back().is_some_and(|s| (s.run, s.start) == (run, start))
    }

    /// Samples between the trigger of a screen and that of the one before it;
    /// `None` if that is not known exactly
    pub fn distance(&self, index: usize) -> Option<f64> {
        let (before, screen) = (self.get(index.checked_sub(1)?)?, self.get(index)?);
        let same = (before.run, before.part) == (screen.run, screen.part);
        same.then_some((screen.start as f64 - screen.x0) - (before.start as f64 - before.x0))
    }
}

/// Starts of the whole screens without trigger that follow each other from `end`,
/// as far as the samples `first..total` go
pub fn successive(end: u64, first: u64, total: u64, screen: usize) -> impl Iterator<Item = u64> {
    let screen = screen.max(1);
    (end.max(first)..).step_by(screen).take_while(move |start| start + screen as u64 <= total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(start: u64, x0: f64, run: u32, part: u32) -> Screen {
        Screen { start, samples: vec![(0.0, 0.0); 100], x0, run, part, at: SystemTime::UNIX_EPOCH }
    }

    #[test]
    fn keeps_the_newest() {
        let mut history = History::default();
        history.set_scale(1);
        for i in 0..MAX as u64 + 5 {
            history.add(screen(i * 100, 0.0, 0, 0));
        }
        assert_eq!(history.len(), MAX);
        assert_eq!(history.get(0).unwrap().start, 500);
        assert_eq!(history.end(0), (MAX as u64 + 5) * 100);
        assert_eq!(history.end(1), 0);
        assert!(history.ends_with(0, (MAX as u64 + 4) * 100));
        assert!(!history.ends_with(1, (MAX as u64 + 4) * 100));
        assert_eq!(history.get(MAX), None);
    }

    #[test]
    fn another_scale_starts_again() {
        let mut history = History::default();
        history.set_scale(1);
        history.add(screen(0, 0.0, 0, 0));
        history.set_scale(1);
        assert_eq!(history.len(), 1);
        history.set_scale(2);
        assert_eq!(history.len(), 0);
        assert!(history.has_scale(&2));
    }

    #[test]
    fn time_between_triggers() {
        let mut history = History::<()>::default();
        for s in [screen(100, 0.25, 0, 0), screen(350, 0.75, 0, 0), screen(600, 0.0, 0, 1), screen(700, 0.0, 1, 1)] {
            history.add(s);
        }
        assert_eq!(history.distance(0), None);
        assert_eq!(history.distance(1), Some(249.5));
        assert_eq!(history.distance(2), None); // samples are missing
        assert_eq!(history.distance(3), None); // another run
        assert_eq!(history.distance(4), None);
    }

    #[test]
    fn screens_without_trigger_join_up() {
        let starts = |end, first, total| successive(end, first, total, 100).collect::<Vec<_>>();
        assert_eq!(starts(200, 50, 430), [200, 300]);
        assert_eq!(starts(200, 250, 430), [250]);
        assert_eq!(starts(400, 50, 430), []);
        assert_eq!(starts(0, 500, 600), [500]); // a separate recording
    }
}
