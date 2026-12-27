//! Reads serial text (UART) from the samples of a channel.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

pub const BAUD_RATES: [u32; 10] = [300, 600, 1200, 2400, 4800, 9600, 19_200, 38_400, 57_600, 115_200];
/// Fewer samples per bit give errors.
pub const MIN_SAMPLES_PER_BIT: f64 = 4.0;
/// Characters that must be right before a start in the middle of a text counts
const SYNC_CHARACTERS: usize = 10;
/// Bytes kept per channel
const LOG_MAX: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Parity {
    None,
    Even,
    Odd,
}

impl Parity {
    pub const ALL: [Self; 3] = [Self::None, Self::Even, Self::Odd];

    pub fn name(self) -> &'static str {
        match self {
            Self::None => "No parity",
            Self::Even => "Even parity",
            Self::Odd => "Odd parity",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Format {
    pub baud: u32,
    /// 7 or 8
    pub bits: u8,
    pub parity: Parity,
    /// The line is low when nothing is sent, as with RS-232
    pub inverted: bool,
}

impl Default for Format {
    fn default() -> Self {
        Self { baud: 9600, bits: 8, parity: Parity::None, inverted: false }
    }
}

impl Format {
    pub fn is_usable(&self) -> bool {
        BAUD_RATES.contains(&self.baud) && [7, 8].contains(&self.bits)
    }

    /// Of a character, with start and stop bit
    fn total_bits(&self) -> usize {
        2 + usize::from(self.bits) + usize::from(self.parity != Parity::None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Character {
    /// Number of the sample where the start bit begins
    pub start: f64,
    /// In samples
    pub len: f64,
    pub value: u8,
    /// Wrong parity or no stop bit
    pub wrong: bool,
}

enum Reading {
    /// The samples end before the character does.
    Incomplete,
    /// Too short for a start bit
    Glitch,
    /// `stop` tells whether there is a stop bit.
    Read { character: Character, stop: bool },
}

/// Works on a stream that arrives in pieces.
#[derive(Default)]
pub struct Decoder {
    samples: Vec<f32>,
    /// Number of the first of `samples`
    first: u64,
    /// Where to look for the next start bit, as an index in `samples`
    from: f64,
    /// Since when the line is idle, if it is, in the same way
    idle_from: Option<f64>,
    /// Whether it is known where characters start
    synced: bool,
}

impl Decoder {
    /// Call after lost samples or a change of settings.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// `first` is the number of the first sample. `complete`: a separate recording,
    /// nothing follows. `level` is between low and high.
    pub fn push(
        &mut self,
        first: u64,
        samples: &[f32],
        dt: f64,
        level: f32,
        format: Format,
        complete: bool,
    ) -> Vec<Character> {
        if self.samples.is_empty() || complete {
            self.reset();
            self.first = first;
        }
        // From here on the line is high when idle, and the level is 0.
        let sign = if format.inverted { -1.0 } else { 1.0 };
        self.samples.extend(samples.iter().map(|s| sign * (s - level)));
        let bit = 1.0 / (f64::from(format.baud) * dt);
        let character_len = format.total_bits() as f64 * bit;

        let mut found = Vec::new();
        while let Some((rise, start)) = self.next_start(self.from) {
            if rise.is_some() {
                self.idle_from = rise;
            }
            if !self.synced {
                let idle = self.idle_from.is_some_and(|i| start - i >= character_len);
                match if idle { Some(true) } else { self.try_start(start, bit, format, complete) } {
                    Some(true) => self.synced = true,
                    Some(false) => {
                        self.from = start;
                        self.idle_from = None;
                        continue;
                    }
                    None => break,
                }
            }
            match self.read(start, bit, format) {
                Reading::Incomplete => break,
                Reading::Glitch => {
                    self.from = start;
                    self.idle_from = None;
                }
                Reading::Read { character, stop } => {
                    self.synced = stop;
                    self.from = start + character_len - 0.5 * bit;
                    self.idle_from = stop.then_some(self.from);
                    found.push(Character { start: character.start + self.first as f64, ..character });
                }
            }
        }
        self.forget();
        found
    }

    /// Removes samples that are not needed any more.
    fn forget(&mut self) {
        // Without a start bit in sight everything but the last sample is done. The
        // line can be low there: the start bit must then still be looked for.
        if self.next_start(self.from).is_none() {
            let end = self.samples.len().saturating_sub(1) as f64;
            if self.samples.last().is_some_and(|&s| s >= 0.0) {
                if let Some(rise) = self.last_rise(self.from) {
                    self.idle_from = Some(rise);
                } else if self.idle_from.is_none() && self.first_is_high() {
                    self.idle_from = Some(self.from);
                }
            } else {
                self.idle_from = None;
            }
            self.from = self.from.max(end);
        }
        let done = (self.from.floor() as usize).min(self.samples.len().saturating_sub(1));
        self.samples.drain(..done);
        self.first += done as u64;
        self.from -= done as f64;
        self.idle_from = self.idle_from.map(|i| i - done as f64);
    }

    fn first_is_high(&self) -> bool {
        self.samples.get(self.from.ceil() as usize).is_some_and(|&s| s >= 0.0)
    }

    fn last_rise(&self, from: f64) -> Option<f64> {
        let from = from.ceil() as usize;
        (from + 1..self.samples.len()).rev().find(|&i| self.samples[i - 1] < 0.0 && self.samples[i] >= 0.0).map(|i| i as f64)
    }

    /// The first falling edge after `from`, and the last rising edge before that.
    /// At the very beginning a high line counts as a rising edge.
    fn next_start(&self, from: f64) -> Option<(Option<f64>, f64)> {
        let begin = from.floor() as usize;
        let mut rise = (begin == 0 && self.idle_from.is_none() && self.samples.first().is_some_and(|&s| s >= 0.0))
            .then_some(0.0);
        for i in begin + 1..self.samples.len() {
            let (before, after) = (f64::from(self.samples[i - 1]), f64::from(self.samples[i]));
            if (before >= 0.0) == (after >= 0.0) {
                continue;
            }
            let position = (i - 1) as f64 + before / (before - after);
            if after >= 0.0 {
                rise = Some(position);
            } else if position > from {
                return Some((rise, position));
            }
        }
        None
    }

    /// Whether the line is high at a position, `None` past the end
    fn high(&self, position: f64) -> Option<bool> {
        let i = position as usize;
        let (a, b) = (f64::from(*self.samples.get(i)?), f64::from(*self.samples.get(i + 1)?));
        Some(a + (b - a) * position.fract() >= 0.0)
    }

    fn read(&self, start: f64, bit: f64, format: Format) -> Reading {
        let middle = |n: usize| self.high(start + (n as f64 + 0.5) * bit);
        let total = format.total_bits();
        match middle(0) {
            Some(false) => {}
            Some(true) => return Reading::Glitch,
            None => return Reading::Incomplete,
        }
        let mut value = 0;
        for n in 0..usize::from(format.bits) {
            match middle(n + 1) {
                Some(high) => value |= u8::from(high) << n,
                None => return Reading::Incomplete,
            }
        }
        let Some(stop) = middle(total - 1) else {
            return Reading::Incomplete;
        };
        let odd = value.count_ones() % 2 == 1;
        let parity = middle(total - 2) == Some(true);
        let parity_right = match format.parity {
            Parity::None => true,
            Parity::Even => parity == odd,
            Parity::Odd => parity != odd,
        };
        let character = Character { start, len: total as f64 * bit, value, wrong: !stop || !parity_right };
        Reading::Read { character, stop }
    }

    /// Whether characters can start at `start`: then the next ones are right as
    /// well. `None` if there are not enough samples yet.
    fn try_start(&self, mut start: f64, bit: f64, format: Format, complete: bool) -> Option<bool> {
        let len = format.total_bits() as f64 * bit;
        for n in 0..SYNC_CHARACTERS {
            match self.read(start, bit, format) {
                Reading::Read { character, .. } if character.wrong => return Some(false),
                Reading::Read { .. } => {}
                Reading::Glitch => return Some(false),
                Reading::Incomplete => return if complete { Some(n > 0) } else { None },
            }
            let end = start + len - 0.5 * bit;
            match self.next_start(end) {
                Some((_, next)) if next - end < len => start = next,
                Some(_) => return Some(true), // a pause after it
                None if complete || self.samples.len() as f64 - end > len => return Some(true),
                None => return None,
            }
        }
        Some(true)
    }
}

/// The baud rate that fits the times between the edges, `None` when unclear
pub fn detect<'a>(samples: impl Iterator<Item = &'a f32>, dt: f64, level: f32) -> Option<u32> {
    let mut edges = Vec::new();
    let mut previous: Option<f64> = None;
    for (i, &sample) in samples.enumerate() {
        let value = f64::from(sample - level);
        if let Some(before) = previous && (before >= 0.0) != (value >= 0.0) {
            edges.push(i as f64 - 1.0 + before / (before - value));
        }
        previous = Some(value);
    }
    // The lowest: every signal also fits the double rate.
    BAUD_RATES.into_iter().find(|&baud| {
        let bit = 1.0 / (f64::from(baud) * dt);
        // Longer than a character is a pause.
        let times: Vec<f64> = edges.windows(2).map(|e| (e[1] - e[0]) / bit).filter(|&t| t < 10.0).collect();
        let fits = times.iter().filter(|&&t| {
            let bits = t.round();
            bits >= 1.0 && (t - bits).abs() < 0.1 + 0.7 / bit + 0.01 * bits
        });
        bit >= MIN_SAMPLES_PER_BIT * 0.7 && times.len() >= 10 && fits.count() * 100 >= times.len() * 95
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Entry {
    Byte(u8),
    Wrong(u8),
    /// Something can be missing here
    Gap,
}

/// Everything read from one channel
#[derive(Default)]
pub struct Log {
    entries: VecDeque<Entry>,
    /// Since the last change of settings
    pub characters: u64,
    pub wrong: u64,
    /// The newest ones, to draw them at the signal
    pub recent: VecDeque<Character>,
}

impl Log {
    pub fn add(&mut self, characters: Vec<Character>) {
        for c in characters {
            self.characters += 1;
            self.wrong += u64::from(c.wrong);
            self.entries.push_back(if c.wrong { Entry::Wrong(c.value) } else { Entry::Byte(c.value) });
            self.recent.push_back(c);
        }
        let too_many = self.entries.len().saturating_sub(LOG_MAX);
        self.entries.drain(..too_many);
        let too_many = self.recent.len().saturating_sub(5000);
        self.recent.drain(..too_many);
    }

    pub fn gap(&mut self) {
        if self.entries.back().is_some_and(|&e| e != Entry::Gap) {
            self.entries.push_back(Entry::Gap);
        }
    }

    /// For other settings; the text so far stays.
    pub fn restart(&mut self) {
        self.recent.clear();
        (self.characters, self.wrong) = (0, 0);
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The newest `max` bytes as text, or as numbers with 16 on a line
    pub fn text(&self, hex: bool, max: usize) -> String {
        let entries = self.entries.range(self.entries.len().saturating_sub(max)..);
        if hex { as_hex(entries) } else { as_text(entries) }
    }
}

fn as_hex<'a>(entries: impl Iterator<Item = &'a Entry>) -> String {
    let mut out = String::new();
    let mut column = 0;
    for entry in entries {
        let text = match entry {
            Entry::Byte(b) => format!("{b:02X}"),
            Entry::Wrong(b) => format!("{b:02X}?"),
            Entry::Gap => {
                out += if column > 0 { "\n…\n" } else { "…\n" };
                column = 0;
                continue;
            }
        };
        out += &text;
        column = (column + 1) % 16;
        out.push(if column == 0 { '\n' } else { ' ' });
    }
    out
}

fn as_text<'a>(entries: impl Iterator<Item = &'a Entry>) -> String {
    let mut out = String::new();
    // Together, because a character such as é takes several bytes
    let mut bytes = Vec::new();
    let flush = |bytes: &mut Vec<u8>, out: &mut String| {
        for chunk in bytes.utf8_chunks() {
            for c in chunk.valid().chars() {
                match c {
                    '\r' => {}
                    '\n' | '\t' => out.push(c),
                    c if c.is_control() => *out += &format!("<{:02X}>", c as u32),
                    c => out.push(c),
                }
            }
            for byte in chunk.invalid() {
                *out += &format!("<{byte:02X}>");
            }
        }
        bytes.clear();
    };
    for entry in entries {
        match entry {
            Entry::Byte(b) => bytes.push(*b),
            Entry::Wrong(_) => {
                flush(&mut bytes, &mut out);
                out += "[?]";
            }
            Entry::Gap => {
                flush(&mut bytes, &mut out);
                out += "\n…\n";
            }
        }
    }
    flush(&mut bytes, &mut out);
    out
}

/// One character for next to the signal
pub fn label(value: u8, hex: bool) -> String {
    match value {
        _ if hex => format!("{value:02X}"),
        b' ' => "SP".into(),
        b'\r' => "CR".into(),
        b'\n' => "LF".into(),
        0x21..=0x7E => (value as char).into(),
        _ => format!("{value:02X}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 1081.0 / 180e6; // 0.5 ms/DIV

    /// The line for a text, 3.3 V high, with `pause` bits after every character
    /// and noise of one ADC step.
    fn line(text: &[u8], format: Format, dt: f64, pause: usize, before: f64) -> Vec<f32> {
        let mut bits = Vec::new();
        for &c in text {
            bits.push(false);
            bits.extend((0..format.bits).map(|n| c >> n & 1 == 1));
            let ones = (c & (0xFFu16 >> (8 - format.bits)) as u8).count_ones() % 2 == 1;
            match format.parity {
                Parity::None => {}
                Parity::Even => bits.push(ones),
                Parity::Odd => bits.push(!ones),
            }
            bits.extend(std::iter::repeat_n(true, 1 + pause));
        }
        let bit = 1.0 / f64::from(format.baud);
        let len = ((bits.len() as f64 + before + 12.0) * bit / dt) as usize;
        (0..len)
            .map(|i| {
                let position = i as f64 * dt / bit - before;
                let high = position < 0.0 || bits.get(position as usize).copied().unwrap_or(true);
                let noise = ((i * 7919) % 5) as f32 * 0.02 - 0.04;
                (if high != format.inverted { 3.3 } else { 0.0 }) + noise
            })
            .collect()
    }

    fn decode(samples: &[f32], dt: f64, format: Format, piece: usize) -> Vec<Character> {
        let mut decoder = Decoder::default();
        let mut first = 1000;
        let mut found = Vec::new();
        for part in samples.chunks(piece) {
            found.extend(decoder.push(first, part, dt, 1.65, format, false));
            first += part.len() as u64;
        }
        found
    }

    fn values(characters: &[Character]) -> Vec<u8> {
        assert!(characters.iter().all(|c| !c.wrong));
        characters.iter().map(|c| c.value).collect()
    }

    #[test]
    fn every_format_in_pieces_of_any_size() {
        let all: Vec<u8> = (0..=255).collect();
        for baud in [2400, 9600, 19_200, 38_400] {
            for bits in [7, 8] {
                for parity in Parity::ALL {
                    for inverted in [false, true] {
                        let format = Format { baud, bits, parity, inverted };
                        let samples = line(&all, format, DT, 0, 15.0);
                        let expected: Vec<u8> = all.iter().map(|b| b & (0xFFu16 >> (8 - bits)) as u8).collect();
                        for piece in [1, 97, 2500, 1_000_000] {
                            if piece == 1 && baud < 38_400 {
                                continue; // slow
                            }
                            assert_eq!(values(&decode(&samples, DT, format, piece)), expected, "{format:?} {piece}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn position_of_the_characters() {
        let format = Format::default();
        let found = decode(&line(b"AB", format, DT, 5, 20.0), DT, format, 100);
        let bit = 1.0 / 9600.0 / DT;
        assert!((found[0].start - 1000.0 - 20.0 * bit).abs() < 1.0);
        assert!((found[1].start - found[0].start - 15.0 * bit).abs() < 1.0);
        assert!((found[0].len - 10.0 * bit).abs() < 1e-6);
    }

    #[test]
    fn starts_in_the_middle_of_a_text_without_pauses() {
        let format = Format { baud: 19_200, ..Default::default() };
        let text = "00012 Hello Fosc21C1!\r\n00013 Hello Fosc21C1!\r\n00014 Hello Fosc21C1!\r\n";
        let samples = line(text.as_bytes(), format, DT, 0, 15.0);
        for skip in (0..samples.len() / 2).step_by(37) {
            let found = decode(&samples[skip..], DT, format, 700);
            let found = values(&found);
            assert!(text.as_bytes().ends_with(&found), "skip {skip}: {:?}", String::from_utf8_lossy(&found));
            let expected = (samples.len() - skip) as f64 * DT * 1920.0;
            assert!(found.len() as f64 > expected - 8.0, "skip {skip}: only {} of {expected}", found.len());
        }
    }

    #[test]
    fn separate_recordings() {
        let format = Format { baud: 115_200, ..Default::default() };
        let dt = 1.5667e-6; // 50 µs/DIV
        let samples = line(b"Hello Fosc21C1!", format, dt, 0, 3.0);
        let mut decoder = Decoder::default();
        for first in [5, 9000] {
            let found = decoder.push(first, &samples[..512], dt, 1.65, format, true);
            assert_eq!(values(&found), b"Hello Fo");
        }
    }

    #[test]
    fn errors_are_marked() {
        let format = Format { parity: Parity::Even, ..Default::default() };
        let odd = Format { parity: Parity::Odd, ..format };
        let found = decode(&line(b"Hello", odd, DT, 20, 20.0), DT, format, 500);
        assert!(found.len() == 5 && found.iter().all(|c| c.wrong), "{found:?}");
        // The wrong speed gives errors or nothing, but not a clean text.
        let samples = line(&b"Hello Fosc21C1! ".repeat(10), Format::default(), DT, 0, 15.0);
        for baud in [4800, 19_200] {
            let found = decode(&samples, DT, Format { baud, ..Default::default() }, 500);
            let right = found.iter().filter(|c| !c.wrong).count();
            assert!(right < 130, "{baud}: {right}");
        }
    }

    #[test]
    fn short_spikes_are_no_characters() {
        let format = Format::default();
        let mut samples = line(b"AB", format, DT, 20, 20.0);
        samples[100] = 0.0;
        assert_eq!(values(&decode(&samples, DT, format, 64)), b"AB");
        assert!(decode(&[3.3; 5000], DT, format, 64).is_empty());
        assert!(decode(&[0.0; 5000], DT, format, 64).is_empty());
    }

    #[test]
    fn finds_the_baud_rate() {
        for baud in [1200, 2400, 4800, 9600, 19_200, 38_400] {
            for inverted in [false, true] {
                let format = Format { baud, inverted, ..Default::default() };
                let samples = line(b"00012 Hello Fosc21C1!\r\n", format, DT, 1, 15.0);
                assert_eq!(detect(samples.iter(), DT, 1.65), Some(baud));
            }
        }
        assert_eq!(detect([3.3; 5000].iter(), DT, 1.65), None);
        // A sine of 1 kHz
        let sine: Vec<f32> = (0..5000).map(|i| (i as f32 * 0.0377).sin()).collect();
        assert_ne!(detect(sine.iter(), DT, 0.0), Some(9600));
    }

    #[test]
    fn text_and_numbers() {
        let mut log = Log::default();
        let characters = |text: &[u8], wrong| {
            text.iter().map(|&value| Character { start: 0.0, len: 1.0, value, wrong }).collect::<Vec<_>>()
        };
        log.gap();
        assert!(log.is_empty());
        log.add(characters("één\r\n\0".as_bytes(), false));
        log.add(characters(b"x", true));
        log.gap();
        log.gap();
        log.add(characters(b"y", false));
        assert_eq!(log.text(false, 100), "één\n<00>[?]\n…\ny");
        assert_eq!(log.text(true, 100), "C3 A9 C3 A9 6E 0D 0A 00 78? \n…\n79 ");
        assert_eq!(log.text(false, 1), "y");
        assert_eq!((log.characters, log.wrong), (10, 1));
        log.restart();
        assert_eq!((log.characters, log.is_empty()), (0, false));
        let mut log = Log::default();
        log.add(characters(b"a\xE6b", false));
        assert_eq!(log.text(false, 100), "a<E6>b");
        assert_eq!((log.characters, log.wrong), (3, 0));
        assert_eq!([b'A', b' ', b'\n', 7].map(|c| label(c, false)), ["A", "SP", "LF", "07"]);
        assert_eq!(label(b'A', true), "41");
    }
}
