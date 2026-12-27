//! Combines many triggered screens: their average, which removes noise, and
//! persistence, which keeps rare events visible for a while.

use crate::protocol::X_DIVS;
use egui::{Color32, ColorImage};
use serde::{Deserialize, Serialize};

/// Choices for the number of screens; 1 is off.
pub const AVERAGES: [usize; 5] = [1, 4, 16, 64, 256];

/// Average of screens with the trigger at the same place. Follows a changing
/// signal: old screens lose their weight.
#[derive(Default)]
pub struct Average {
    /// Per position on screen: both channels, and the number of screens so far
    points: Vec<([f64; 2], usize)>,
}

impl Average {
    /// Sample `k` belongs at position `k + x0`. `width` positions fit on screen.
    pub fn add(&mut self, samples: &[(f32, f32)], x0: f64, width: f64, limit: usize) {
        self.points.resize(width.ceil() as usize + 1, ([0.0; 2], 0));
        for (i, (mean, count)) in self.points.iter_mut().enumerate() {
            let Some(volts) = crate::measure::volts_at(samples, i as f64 - x0) else { continue };
            *count = (*count + 1).min(limit.max(1));
            for (mean, v) in mean.iter_mut().zip(volts) {
                *mean += (f64::from(v) - *mean) / *count as f64;
            }
        }
    }

    /// Screens in the average, up to the limit
    pub fn count(&self) -> usize {
        self.points.iter().map(|p| p.1).max().unwrap_or(0)
    }

    /// The samples and the position of the first one
    pub fn samples(&self) -> (Vec<(f32, f32)>, f64) {
        // Every screen contains the middle, so there are no holes.
        let start = self.points.iter().take_while(|p| p.1 == 0).count();
        let filled = self.points[start..].iter().take_while(|p| p.1 > 0);
        (filled.map(|&([a, b], _)| (a as f32, b as f32)).collect(), start as f64)
    }

    pub fn clear(&mut self) {
        self.points.clear();
    }
}

/// How long a trace stays visible
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Persistence {
    Off,
    OneSecond,
    FiveSeconds,
    Forever,
}

impl Persistence {
    pub const ALL: [(Self, &str); 4] = [
        (Self::Off, "Off"),
        (Self::OneSecond, "1 s"),
        (Self::FiveSeconds, "5 s"),
        (Self::Forever, "Forever"),
    ];

    fn seconds(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::OneSecond => 1.0,
            Self::FiveSeconds => 5.0,
            Self::Forever => f32::INFINITY,
        }
    }
}

const COLUMNS: usize = 800;
/// One row is one ADC step.
const ROWS_PER_DIV: usize = 25;
/// The ADC range fits at every V/DIV.
const ROWS: usize = 15 * ROWS_PER_DIV;
/// Edges of the picture in divisions, relative to 0 V. Whole divisions are in
/// the middle of a row.
pub const HIGHEST: f64 = 9.0 + 0.5 / ROWS_PER_DIV as f64;
pub const LOWEST: f64 = HIGHEST - (ROWS / ROWS_PER_DIV) as f64;

/// Remembers for every place on screen when a trace was last there. So the work
/// does not grow with the number of traces.
pub struct Afterglow {
    /// Seconds, row by row from the top; negative for never
    seen: Vec<f32>,
    newest: f32,
}

impl Default for Afterglow {
    fn default() -> Self {
        Self { seen: vec![-1.0; COLUMNS * ROWS], newest: 0.0 }
    }
}

impl Afterglow {
    /// Draws a line through points of (division from the left, division from
    /// 0 V), from left to right. `now` in seconds.
    pub fn add(&mut self, points: impl Iterator<Item = (f64, f64)>, now: f32) {
        self.newest = now;
        let per_column = X_DIVS as f64 / COLUMNS as f64;
        let mut previous: Option<(f64, f64)> = None;
        for (x, y) in points.map(|(x, y)| (x / per_column, y)) {
            if let Some((x0, y0)) = previous
                && x > 0.0
                && x0 < COLUMNS as f64
            {
                let at = |c: f64| y0 + (y - y0) * ((c - x0) / (x - x0)).clamp(0.0, 1.0);
                for column in x0.max(0.0) as usize..=(x as usize).min(COLUMNS - 1) {
                    self.fill(column, at(column as f64), at(column as f64 + 1.0));
                }
            }
            previous = Some((x, y));
        }
    }

    fn fill(&mut self, column: usize, a: f64, b: f64) {
        let row = |y: f64| ((HIGHEST - y) * ROWS_PER_DIV as f64).clamp(0.0, ROWS as f64 - 1.0) as usize;
        for row in row(a.max(b))..=row(a.min(b)) {
            self.seen[row * COLUMNS + column] = self.newest;
        }
    }

    /// Newer is brighter. Age counts from the newest trace, so that a stopped
    /// picture stays as it is.
    pub fn image(&self, color: Color32, persistence: Persistence) -> ColorImage {
        const LEVELS: usize = 32;
        let colors: Vec<Color32> = (0..=LEVELS)
            .map(|i| color.gamma_multiply(0.08 + 0.42 * i as f32 / LEVELS as f32))
            .collect();
        let seconds = persistence.seconds();
        let pixels = self.seen.iter().map(|&seen| {
            let left = 1.0 - (self.newest - seen) / seconds;
            if seen < 0.0 || left <= 0.0 {
                Color32::TRANSPARENT
            } else {
                colors[(left * LEVELS as f32) as usize]
            }
        });
        ColorImage::new([COLUMNS, ROWS], pixels.collect())
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn average_removes_noise_but_keeps_the_signal() {
        let mut average = Average::default();
        let mut random = 1u32;
        for screen in 0..64 {
            let x0 = f64::from(screen % 7) / 7.0 - 0.5; // never exactly on a sample
            let samples: Vec<(f32, f32)> = (0..200)
                .map(|k| {
                    random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let noise = (random >> 16) as f32 / 65_536.0 - 0.5;
                    ((k as f32 + x0 as f32) * 0.01 + noise, 2.0)
                })
                .collect();
            average.add(&samples, x0, 199.0, 64);
        }
        assert_eq!(average.count(), 64);
        let (samples, start) = average.samples();
        assert!(samples.len() >= 198 && start <= 1.0);
        for (i, &(a, b)) in samples.iter().enumerate() {
            let expected = (i as f64 + start) as f32 * 0.01;
            assert!((a - expected).abs() < 0.2, "{i}: {a} instead of {expected}");
            assert!((b - 2.0).abs() < 1e-6);
        }
    }

    #[test]
    fn average_follows_a_change_and_handles_partial_screens() {
        let mut average = Average::default();
        for _ in 0..10 {
            average.add(&[(0.0, 0.0); 11], 0.0, 10.0, 4);
        }
        for _ in 0..30 {
            average.add(&[(1.0, -1.0); 6], 5.0, 10.0, 4); // only the right half
        }
        let (samples, start) = average.samples();
        assert_eq!((samples.len(), start), (11, 0.0));
        assert_eq!(samples[2], (0.0, 0.0));
        assert!((samples[8].0 - 1.0).abs() < 0.001, "{:?}", samples[8]);

        average.clear();
        assert_eq!(average.count(), 0);
        assert!(average.samples().0.is_empty());
        average.add(&[(1.0, 1.0); 4], 3.0, 10.0, 4);
        assert_eq!(average.samples(), (vec![(1.0, 1.0); 4], 3.0));
    }

    fn lit(image: &ColorImage, division: f64, volts_division: f64) -> Color32 {
        let column = (division / X_DIVS as f64 * COLUMNS as f64) as usize;
        let row = ((HIGHEST - volts_division) * ROWS_PER_DIV as f64) as usize;
        image.pixels[row * COLUMNS + column]
    }

    #[test]
    fn afterglow_fades_and_disappears() {
        let mut glow = Afterglow::default();
        let flat = |y: f64| [(0.0, y), (16.0, y)].into_iter();
        glow.add(flat(1.0), 0.0);
        glow.add(flat(2.0), 0.7);
        let image = glow.image(Color32::WHITE, Persistence::OneSecond);
        let (old, new) = (lit(&image, 8.0, 1.0), lit(&image, 8.0, 2.0));
        assert!(old.a() > 0 && new.a() > old.a(), "{old:?} {new:?}");
        assert_eq!(lit(&image, 8.0, 0.0), Color32::TRANSPARENT);

        glow.add(flat(2.0), 1.5);
        assert_eq!(lit(&glow.image(Color32::WHITE, Persistence::OneSecond), 8.0, 1.0), Color32::TRANSPARENT);
        assert!(lit(&glow.image(Color32::WHITE, Persistence::Forever), 8.0, 1.0).a() > 0);
    }

    #[test]
    fn afterglow_draws_steep_edges_and_ignores_what_is_outside() {
        let mut glow = Afterglow::default();
        glow.add([(-3.0, 0.0), (8.01, 0.0), (8.012, 4.0), (30.0, 40.0)].into_iter(), 0.0);
        let image = glow.image(Color32::WHITE, Persistence::Forever);
        for y in [0.0, 1.0, 2.5, 3.9] {
            assert!(lit(&image, 8.011, y).a() > 0, "{y}");
        }
        assert!(lit(&image, 0.01, 0.0).a() > 0);
        assert_eq!(lit(&image, 7.0, 1.0), Color32::TRANSPARENT);
    }
}
