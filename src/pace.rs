//! Tells whether the computer reads too slowly. The scope then drops samples
//! without any sign of it in the data, so this follows from the time.

use std::time::Instant;

use crate::protocol;

/// What the scope keeps at least, in bytes of the stream. Measured at 0.5 ms to
/// 0.1 s/DIV: nothing lost up to 10 100 bytes, at most 11 200 bytes kept.
const CAPACITY: f64 = 10_400.0;

/// Follows how much is waiting in the scope, only for the continuous stream.
#[derive(Default)]
pub struct Pace {
    /// When the scope had nothing left
    empty: Option<Instant>,
    /// Since `empty` was first known, to know how many bytes a sample takes: at slow
    /// timebases the frames are short and the headers count.
    bytes: usize,
    pairs: usize,
    /// Seconds between two samples
    step: f64,
    /// Seconds of signal read since `empty`
    read: f64,
}

impl Pace {
    /// Call when the settings change or the stream is interrupted.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Seconds of signal that fit in the scope, `None` when not known yet
    fn capacity(&self) -> Option<f64> {
        (self.pairs > 0).then_some(CAPACITY * self.pairs as f64 / self.bytes as f64 * self.step)
    }

    /// Call after a read that took from `start` to `end`, before `add`.
    pub fn too_slow(&self, start: Instant, end: Instant) -> bool {
        let (Some(empty), Some(capacity)) = (self.empty, self.capacity()) else {
            return false;
        };
        let waiting = start.saturating_duration_since(empty).as_secs_f64() - self.read;
        waiting > capacity || (end - start).as_secs_f64() > capacity
    }

    /// `bytes` of the stream gave `pairs` samples. `emptied`: the last sector was
    /// not full, so the scope had no more at `end`.
    pub fn add(&mut self, bytes: usize, pairs: usize, step: f64, emptied: bool, end: Instant) {
        // The first time, part of the bytes came before the first header.
        if self.empty.is_some() {
            self.bytes += bytes;
            self.pairs += pairs;
            self.step = step;
            self.read += pairs as f64 * step;
        }
        if emptied {
            self.empty = Some(end);
            self.read = 0.0;
        }
    }
}

/// Whether a sector was the last one the scope had
pub fn emptied(len: usize) -> bool {
    len < protocol::DATA_MAX
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const STEP: f64 = 6e-6; // 0.5 ms/DIV

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Read until empty at `t`
    fn started(t: Instant) -> Pace {
        let mut pace = Pace::default();
        // Mostly the end of a frame that is skipped
        pace.add(3216, 10, STEP, true, t);
        assert!(!pace.too_slow(t + ms(9000), t + ms(9001)), "not known yet");
        pace.add(3216, 1600, STEP, true, t);
        pace
    }

    #[test]
    fn a_pause_that_is_too_long() {
        let t = Instant::now();
        let pace = started(t);
        // Measured: nothing lost after 30 ms, some after 35 ms
        assert!(!pace.too_slow(t + ms(30), t + ms(42)));
        assert!(pace.too_slow(t + ms(35), t + ms(47)));
        // The read itself hangs
        assert!(pace.too_slow(t + ms(3), t + ms(50)));
    }

    #[test]
    fn slowly_falling_behind() {
        let t = Instant::now();
        let mut pace = started(t);
        // Every 25 ms only full sectors with 15 ms of signal: 10 ms more each time
        let pairs = 2500;
        let late: Vec<bool> = (1..=4)
            .map(|i| {
                let start = t + ms(25 * i);
                let late = pace.too_slow(start, start + ms(1));
                pace.add(pairs * 2, pairs, STEP, false, start + ms(1));
                late
            })
            .collect();
        assert_eq!(late, [false, true, true, true]);
    }

    #[test]
    fn unknown_or_long_ago_is_no_loss() {
        let t = Instant::now();
        assert!(!Pace::default().too_slow(t + ms(9000), t + ms(9010)));
        let mut pace = started(t);
        pace.reset();
        assert!(!pace.too_slow(t + ms(9000), t + ms(9010)));
        // Normal reading for a long time
        let mut pace = started(t);
        for i in 1..10_000 {
            let start = t + ms(15 * i);
            assert!(!pace.too_slow(start, start + ms(12)));
            pace.add(5025, 2500, STEP, true, start + ms(12));
        }
    }

    #[test]
    fn short_frames_leave_less_room() {
        // 0.1 s/DIV: 60 bytes of samples after every header of 16 bytes, 1 ms per
        // sample. Measured: nothing lost after 4 s, much after 6 s
        let t = Instant::now();
        let mut pace = Pace::default();
        pace.add(76, 30, 1e-3, true, t);
        pace.add(76, 30, 1e-3, true, t);
        assert!(!pace.too_slow(t + ms(4000), t + ms(4001)));
        assert!(pace.too_slow(t + ms(4500), t + ms(4501)));
    }
}
