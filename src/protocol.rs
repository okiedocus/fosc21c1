//! Sector formats of the Fosc21C1, which presents itself as a USB disk.
//! Everything here was measured from USB captures.

pub const SECTOR_SIZE: usize = 512;
/// Sector that returns fresh measurement data on every read.
pub const DATA_LBA: u64 = 0x1000;
/// Contents of the hidden file `_Command`, where the host writes the settings.
/// Write-only: reading it from the device returns filler text.
#[cfg_attr(windows, allow(dead_code))] // Windows writes through the file system
pub const COMMAND_LBA: u64 = 0x211;

/// The data counter advances by this amount on every read.
pub const COUNTER_STEP: u32 = 480;
/// Horizontal divisions on one screen, also the unit the device counts in.
pub const X_DIVS: usize = 16;

const DATA_START: usize = 0x1C;
pub const DATA_MAX: usize = 480;
pub const HEADER_LEN: usize = 16;

/// V/DIV options. The device code is the index + 1.
pub const VOLTS_PER_DIV: &[(&str, f32)] = &[
    ("2mV",  0.002),
    ("5mV",  0.005),
    ("10mV", 0.010),
    ("20mV", 0.020),
    ("25mV", 0.025),
    ("40mV", 0.040),
    ("50mV", 0.050),
    ("80mV", 0.080),
    ("0.1V", 0.1),
    ("0.2V", 0.2),
    ("0.5V", 0.5),
    ("1V",   1.0),
    ("2V",   2.0),
    ("5V",   5.0),
    ("10V",  10.0),
];

pub struct Timebase {
    pub label: &'static str,
    pub seconds: f64,
    /// Data sectors to read per poll, as the vendor software does.
    pub sectors: usize,
    /// Slower than the scope: base values of 40 ms per point (see `slow.rs`)
    pub average: Option<usize>,
}

const fn tb(label: &'static str, seconds: f64, sectors: usize) -> Timebase {
    Timebase { label, seconds, sectors, average: None }
}

const fn slow(label: &'static str, seconds: u32) -> Timebase {
    Timebase { label, seconds: seconds as f64, sectors: 1, average: Some(seconds as usize / 4) }
}

/// The first entries of `TIME_PER_DIV` are settings of the scope itself.
pub const DEVICE_TIMEBASES: usize = 28;
/// Setting of the scope for the slower ones: 40 ms/DIV
pub const SLOW_SOURCE: usize = 19;

/// The setting of the scope for an entry of `TIME_PER_DIV`.
pub fn device_time_idx(idx: usize) -> usize {
    if TIME_PER_DIV[idx].average.is_some() { SLOW_SOURCE } else { idx }
}

/// Seconds between two samples of the scope. Its timer runs at 180 MHz and takes
/// one tick more than the round number, and never less than 1 µs. Derived from
/// measurements of known frequencies.
pub fn sample_step(time_idx: usize, pairs_per_screen: usize) -> f64 {
    const CLOCK: f64 = 180e6;
    const MIN_TICKS: f64 = 180.0;
    let nominal = X_DIVS as f64 * TIME_PER_DIV[time_idx].seconds / pairs_per_screen as f64;
    // The small addition is for rounding errors.
    ((nominal * CLOCK + 0.01).floor().max(MIN_TICKS) + 1.0) / CLOCK
}

/// Device code of the first entry in `TIME_PER_DIV`; the rest follow in order.
const FIRST_TIME_CODE: u8 = 0x0B;

/// Time/DIV options, the same as in the vendor software.
pub const TIME_PER_DIV: &[Timebase] = &[
    tb("500ns", 0.000_000_5, 16),
    tb("1µs",   0.000_001, 16),
    tb("2µs",   0.000_002, 16),
    tb("4µs",   0.000_004, 16),
    tb("5µs",   0.000_005, 16),
    tb("10µs",  0.000_010, 16),
    tb("20µs",  0.000_020, 16),
    tb("40µs",  0.000_040, 16),
    tb("50µs",  0.000_050, 16),
    tb("0.1ms", 0.000_1, 16),
    tb("0.2ms", 0.000_2, 16),
    tb("0.4ms", 0.000_4, 16),
    tb("0.5ms", 0.000_5, 16),
    tb("1ms",   0.001, 16),
    tb("2ms",   0.002, 9),
    tb("4ms",   0.004, 4),
    tb("5ms",   0.005, 3),
    tb("10ms",  0.010, 2),
    tb("20ms",  0.020, 1),
    tb("40ms",  0.040, 1),
    tb("50ms",  0.050, 1),
    tb("0.1s",  0.1, 1),
    tb("0.2s",  0.2, 1),
    tb("0.4s",  0.4, 1),
    tb("0.5s",  0.5, 1),
    tb("1s",    1.0, 1),
    tb("2s",    2.0, 1),
    tb("4s",    4.0, 1),
    slow("8s", 8),
    slow("16s", 16),
    slow("20s", 20),
    slow("40s", 40),
    slow("1min", 60),
    slow("100s", 100),
    slow("200s", 200),
    slow("400s", 400),
    slow("500s", 500),
    slow("15min", 900),
    slow("30min", 1800),
    slow("1h", 3600),
    slow("2h", 7200),
    slow("3h", 10800),
];

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// Useful part of one data sector.
#[derive(Debug, PartialEq)]
pub struct DataSector<'a> {
    pub counter: u32,
    /// Changes whenever the device has accepted different settings.
    pub settings_tag: [u8; 4],
    pub data: &'a [u8],
}

/// The trailer at 0x1FC looks like a checksum but is not decoded yet, so only
/// the length can be validated. It can be odd: a pair then continues in the
/// next sector.
pub fn parse_data_sector(sector: &[u8; SECTOR_SIZE]) -> Option<DataSector<'_>> {
    let len = word(sector, 0x18) as usize;
    if len > DATA_MAX {
        return None;
    }
    Some(DataSector {
        counter: word(sector, 0x08),
        settings_tag: sector[4..8].try_into().unwrap(),
        data: &sector[DATA_START..DATA_START + len],
    })
}

/// The opposite of `parse_data_sector`, for the simulator.
pub fn build_data_sector(counter: u32, settings_tag: [u8; 4], data: &[u8]) -> [u8; SECTOR_SIZE] {
    let mut sector = [0; SECTOR_SIZE];
    sector[4..8].copy_from_slice(&settings_tag);
    sector[0x08..0x0C].copy_from_slice(&counter.to_le_bytes());
    sector[0x18..0x1C].copy_from_slice(&(data.len() as u32).to_le_bytes());
    sector[DATA_START..DATA_START + data.len()].copy_from_slice(data);
    sector
}

/// The opposite of `parse_header`, for the simulator. `len` is in pairs.
pub fn build_header(len: usize, pairs_per_screen: usize, burst: bool, sequence: u8) -> [u8; HEADER_LEN] {
    let bytes = len * 2;
    let screen = (pairs_per_screen * 2) as u16 | if burst { 0x8000 } else { 0 };
    let mut h = [0; HEADER_LEN];
    h[..4].copy_from_slice(&[0xFF, 0x02, (bytes & 0x7F) as u8, (bytes >> 7) as u8]);
    h[6] = sequence;
    h[7] = 0x43;
    h[8..10].copy_from_slice(&screen.to_le_bytes());
    h
}

/// Samples as (CH1, CH2).
#[derive(Debug, PartialEq)]
pub struct Chunk {
    /// Number of pairs that spans `X_DIVS` divisions.
    pub pairs_per_screen: usize,
    /// True when this is one complete, separate recording (fast timebases).
    /// Otherwise the samples continue where the previous chunk ended.
    pub burst: bool,
    pub samples: Vec<(u8, u8)>,
}

struct Frame {
    remaining: usize, // bytes
    chunk: Chunk,
}

/// Decodes the stream, which consists of frames: a 16-byte header
/// (`FF 02 len len ? ? seq 43 screen screen …`) followed by `len` data bytes.
/// Frames continue over sector boundaries.
#[derive(Default)]
pub struct StreamParser {
    buf: Vec<u8>,
    frame: Option<Frame>,
}

impl StreamParser {
    /// Continuous samples are returned as soon as they arrive. Of the bursts
    /// only the newest complete one is returned.
    pub fn push(&mut self, data: &[u8]) -> Vec<Chunk> {
        self.buf.extend_from_slice(data);
        let mut out: Vec<Chunk> = Vec::new();
        loop {
            let Some(frame) = self.frame.as_mut() else {
                // Normally the header is right at the start; skip data if we lost
                // track. The second byte of the marker may still have to come.
                let start = (0..self.buf.len())
                    .find(|&i| matches!(self.buf[i..], [0xFF] | [0xFF, 0x02, ..]))
                    .unwrap_or(self.buf.len());
                self.buf.drain(..start);
                if self.buf.len() < HEADER_LEN {
                    return out;
                }
                self.frame = parse_header(&self.buf[..HEADER_LEN]);
                // Not a header after all: step over the marker only.
                self.buf.drain(..if self.frame.is_some() { HEADER_LEN } else { 2 });
                continue;
            };

            let mut n = frame.remaining.min(self.buf.len() & !1);
            // Samples never reach 0xFF, so this is a new header: the scope cuts
            // frames short when settings change.
            let cut_short = self.buf[..n].iter().position(|&b| b == 0xFF);
            n = cut_short.map_or(n, |i| i & !1);
            frame.chunk.samples.extend(self.buf[..n].as_chunks::<2>().0.iter().map(|p| (p[0], p[1])));
            self.buf.drain(..n);
            frame.remaining -= n;
            let done = frame.remaining == 0;

            if (done || !frame.chunk.burst)
                && !frame.chunk.samples.is_empty() {
                let chunk = Chunk {
                    samples: std::mem::take(&mut frame.chunk.samples),
                    ..frame.chunk
                };
                match out.last_mut() {
                    Some(last) if last.burst && chunk.burst => *last = chunk,
                    Some(last)
                        if !last.burst
                            && !chunk.burst
                            && last.pairs_per_screen == chunk.pairs_per_screen =>
                    {
                        last.samples.extend(chunk.samples)
                    }
                    _ => out.push(chunk),
                }
            }
            if !done && cut_short.is_none() {
                return out;
            }
            self.frame = None;
        }
    }

    /// Call after lost data or changed settings: waits for the next header.
    pub fn reset(&mut self) {
        self.buf.clear();
        self.frame = None;
    }
}

fn parse_header(h: &[u8]) -> Option<Frame> {
    // The length is stored in groups of 7 bits.
    let len = h[2] as usize | (h[3] as usize) << 7;
    let screen = u16::from_le_bytes([h[8], h[9]]);
    let pairs_per_screen = (screen & 0x7FFF) as usize / 2;
    if h[2] > 0x7F || h[3] > 0x7F || h[7] != 0x43 || !len.is_multiple_of(2) || pairs_per_screen == 0 {
        return None;
    }
    Some(Frame {
        remaining: len,
        chunk: Chunk { pairs_per_screen, burst: screen & 0x8000 != 0, samples: Vec::new() },
    })
}

/// Root directory of the scope's disk.
pub const ROOT_DIR_LBA: u64 = 0x1F0;

/// Checks that `_Command` is where `COMMAND_LBA` expects it (cluster 3, one
/// sector), so that a different disk layout is never written to.
pub fn command_file_in_place(root_dir: &[u8; SECTOR_SIZE]) -> bool {
    root_dir.as_chunks::<32>().0.iter().any(|e| {
        &e[..11] == b"_COMMAND   " && e[26..28] == [3, 0] && word(e, 28) == SECTOR_SIZE as u32
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Index in `TIME_PER_DIV`, below `DEVICE_TIMEBASES`
    pub time_idx: usize,
    /// Indices in `VOLTS_PER_DIV`
    pub ch1_volt_idx: usize,
    pub ch2_volt_idx: usize,
    /// Channel whose range is being changed (0 or 1). The scope recalibrates
    /// that channel, during which it sends no usable data for about 2 s.
    pub selected: u8,
}

/// A sector written by the vendor software. Fields we do not understand are
/// always sent exactly as it sent them.
const COMMAND_TEMPLATE: &[u8; SECTOR_SIZE] = include_bytes!("../testdata/command_sector.bin");

/// Builds the contents of `_Command`. Returns `None` for an index outside the tables.
pub fn build_command_sector(s: &Settings) -> Option<[u8; SECTOR_SIZE]> {
    let valid = s.time_idx < DEVICE_TIMEBASES
        && s.ch1_volt_idx.max(s.ch2_volt_idx) < VOLTS_PER_DIV.len();
    if !valid {
        return None;
    }
    let mut sector = *COMMAND_TEMPLATE;
    sector[0x60] = s.ch1_volt_idx as u8 + 1;
    sector[0x74] = s.ch2_volt_idx as u8 + 1;
    sector[0x122] = s.selected.min(1);
    sector[0x123] = s.time_idx as u8 + FIRST_TIME_CODE;

    update_checksums(&mut sector);
    Some(sector)
}

fn update_checksums(sector: &mut [u8; SECTOR_SIZE]) {
    let words = || (0..0x1F0).step_by(4).map(|i| word(sector, i));
    let xor = words().fold(0, |a, w| a ^ w);
    let sum = words().fold(0u32, u32::wrapping_add);
    sector[0x1F0..0x1F4].copy_from_slice(&xor.to_le_bytes());
    sector[0x1F4..0x1F8].copy_from_slice(&sum.to_le_bytes());
}

/// ADC steps per vertical division, calibrated with a 3.23 V battery.
pub const COUNTS_PER_DIV: f32 = 25.0;
/// ADC value of 0 V, with the probe tip on its own ground clip.
///
/// Per channel and V/DIV, in the order of `VOLTS_PER_DIV`, measured with
/// `--zero` on one device. Other devices may differ, mostly below 0.1 V/DIV.
const ZERO: [[f32; 15]; 2] = [
    [
        50.7, 95.6, 110.7, 118.0, 119.3, 115.2, 117.3, 120.3, // 2 mV to 80 mV
        121.25, 121.25, 121.25, 121.25, 121.25, 121.25, 121.25,
    ],
    [
        64.2, 101.0, 113.4, 119.5, 120.5, 117.4, 119.0, 121.3, // 2 mV to 80 mV
        122.0, 122.0, 122.0, 122.0, 122.0, 122.0, 122.0,
    ],
];

/// The opposite of `adc_to_volts` with a 1× probe, for the simulator. `noise` is
/// in ADC steps.
pub fn volts_to_adc(volts: f32, channel: usize, volt_idx: usize, noise: f32) -> u8 {
    let steps = volts / VOLTS_PER_DIV[volt_idx].1 * COUNTS_PER_DIV;
    (ZERO[channel][volt_idx] + steps + noise).round().clamp(1.0, 254.0) as u8
}

/// Voltage at the probe tip. `channel` is 0 or 1, `probe` the attenuation (1 or 10).
pub fn adc_to_volts(sample: u8, channel: usize, volt_idx: usize, probe: f32) -> f32 {
    (f32::from(sample) - ZERO[channel][volt_idx]) / COUNTS_PER_DIV * VOLTS_PER_DIV[volt_idx].1 * probe
}

/// The scope was seen to stop at 254 when overloaded; the lower limit is assumed.
pub fn is_out_of_range(sample: u8) -> bool {
    !(2..254).contains(&sample)
}

/// For voltages from `adc_to_volts`: between these they are in range.
pub fn volts_in_range(channel: usize, volt_idx: usize, probe: f32) -> (f32, f32) {
    let between = |a, b| (adc_to_volts(a, channel, volt_idx, probe) + adc_to_volts(b, channel, volt_idx, probe)) / 2.0;
    (between(1, 2), between(253, 254))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How much too high the frequency was with the nominal step, in percent,
    /// measured with an ESP32 at 1 to 100 kHz
    #[test]
    fn sample_step_matches_known_frequencies() {
        for (label, pairs, percent) in [
            ("4µs", 64, 0.52),
            ("10µs", 161, 1.21),
            ("20µs", 323, 1.50),
            ("40µs", 512, 0.45),
            ("50µs", 512, 0.28),
            ("0.1ms", 512, 0.09),
            ("0.2ms", 533, 0.04),
            ("0.5ms", 1333, 0.07),
            ("1ms", 1600, 0.06),
            ("5ms", 1600, 0.02),
        ] {
            let idx = TIME_PER_DIV.iter().position(|t| t.label == label).unwrap();
            let nominal = 16.0 * TIME_PER_DIV[idx].seconds / pairs as f64;
            let error = 100.0 * (sample_step(idx, pairs) / nominal - 1.0);
            assert!((error - percent).abs() < 0.05, "{label}: {error} instead of {percent}");
        }
    }

    // Real sectors, cut from USB captures of the vendor software.
    const DATA: &[u8] = include_bytes!("../testdata/data_sectors.bin");

    fn sectors() -> impl Iterator<Item = &'static [u8; SECTOR_SIZE]> {
        DATA.as_chunks::<SECTOR_SIZE>().0.iter()
    }

    #[test]
    fn captured_sectors_are_consecutive() {
        let counters: Vec<u32> =
            sectors().map(|s| parse_data_sector(s).unwrap().counter).collect();
        assert!(counters.len() > 1);
        assert!(counters.windows(2).all(|w| w[1] - w[0] == COUNTER_STEP));
    }

    fn decode(sectors: &[u8]) -> Vec<Chunk> {
        let mut parser = StreamParser::default();
        sectors
            .as_chunks::<SECTOR_SIZE>()
            .0
            .iter()
            .flat_map(|s| parser.push(parse_data_sector(s).unwrap().data))
            .collect()
    }

    /// The inputs were open and quiet, so a misread header byte would stand out.
    fn assert_quiet(chunks: &[Chunk]) {
        assert!(chunks.iter().flat_map(|c| &c.samples).all(|&(a, b)| {
            (119..=126).contains(&a) && (119..=126).contains(&b)
        }));
    }

    #[test]
    fn captured_slow_stream() {
        let chunks = decode(DATA);
        assert_quiet(&chunks);
        assert!(chunks.iter().all(|c| !c.burst && c.pairs_per_screen == 1600));
        assert!(chunks.iter().map(|c| c.samples.len()).sum::<usize>() > 500);
    }

    #[test]
    fn captured_fast_stream() {
        let chunks = decode(include_bytes!("../testdata/stream_1ms.bin"));
        assert_quiet(&chunks);
        assert!(chunks.iter().all(|c| !c.burst && c.pairs_per_screen == 1600));
        assert!(chunks.iter().map(|c| c.samples.len()).sum::<usize>() > 1600);
    }

    #[test]
    fn captured_bursts() {
        let chunks = decode(include_bytes!("../testdata/burst_10us.bin"));
        assert_quiet(&chunks);
        assert!(chunks.len() > 10);
        assert!(chunks.iter().all(|c| c.burst && c.samples.len() == 161));
    }

    fn header(len: u8, screen: u16) -> Vec<u8> {
        let [lo, hi] = screen.to_le_bytes();
        vec![0xFF, 0x02, len, 0, 0, 0, 0, 0x43, lo, hi, 0, 0x20, 0x3E, 0x0C, 0, 0]
    }

    #[test]
    fn header_split_over_sectors_and_frame_cut_short() {
        let mut stream = vec![9, 9]; // tail of an unseen frame: skipped
        stream.extend(header(60, 3200));
        stream.extend([1, 2, 3, 4]); // 4 of the 60 bytes
        stream.extend(header(2, 3200));
        stream.extend([5, 6]);
        for split in 0..stream.len() {
            let mut parser = StreamParser::default();
            let mut chunks = parser.push(&stream[..split]);
            chunks.extend(parser.push(&stream[split..]));
            let samples: Vec<_> = chunks.into_iter().flat_map(|c| c.samples).collect();
            assert_eq!(samples, [(1, 2), (3, 4), (5, 6)], "split at {split}");
        }
    }

    #[test]
    fn recovers_after_reset() {
        let mut parser = StreamParser::default();
        parser.push(&header(100, 3200));
        parser.reset();
        let mut stream = vec![1, 2, 3, 4];
        stream.extend(header(2, 3200));
        stream.extend([7, 8]);
        assert_eq!(parser.push(&stream)[0].samples, [(7, 8)]);
    }

    #[test]
    fn finds_the_header_after_an_odd_number_of_bytes() {
        let mut stream = vec![1, 2, 3];
        stream.extend(header(2, 3200));
        stream.extend([7, 8]);
        for split in 0..stream.len() {
            let mut parser = StreamParser::default();
            let mut chunks = parser.push(&stream[..split]);
            chunks.extend(parser.push(&stream[split..]));
            assert_eq!(chunks.len(), 1, "split at {split}");
            assert_eq!(chunks[0].samples, [(7, 8)], "split at {split}");
        }
    }

    #[test]
    fn sectors_with_an_odd_length() {
        // As the scope sends them at 0.5 ms/DIV: two in a row
        let samples: Vec<u8> = (0..100).collect();
        let mut stream = header(100, 3200).to_vec();
        stream.extend(&samples);
        let mut parser = StreamParser::default();
        let mut found = Vec::new();
        for data in [&stream[..51], &stream[51..]] {
            let sector = build_data_sector(0, [0; 4], data);
            let data = parse_data_sector(&sector).unwrap().data;
            assert_eq!(data.len() % 2, 1);
            found.extend(parser.push(data).into_iter().flat_map(|c| c.samples));
        }
        assert_eq!(found.iter().flat_map(|&(a, b)| [a, b]).collect::<Vec<u8>>(), samples);
    }

    #[test]
    fn rejects_impossible_length() {
        let mut s = [0u8; SECTOR_SIZE];
        s[0x18..0x1C].copy_from_slice(&482u32.to_le_bytes());
        assert_eq!(parse_data_sector(&s), None);
    }

    #[test]
    fn rebuilds_every_vendor_command_exactly() {
        // Every Time/DIV and V/DIV position of the vendor software.
        let vendor = include_bytes!("../testdata/vendor_commands.bin").as_chunks::<SECTOR_SIZE>().0;
        let mut seen = std::collections::HashSet::new();
        for sector in vendor {
            let settings = Settings {
                time_idx: (sector[0x123] - FIRST_TIME_CODE) as usize,
                ch1_volt_idx: sector[0x60] as usize - 1,
                ch2_volt_idx: sector[0x74] as usize - 1,
                selected: sector[0x122],
            };
            let mut expected = *sector;
            update_checksums(&mut expected);
            assert!(expected == *sector, "vendor checksums differ from ours");
            // Differs per run of the vendor software, meaning unknown.
            expected[0x108..0x10C].copy_from_slice(&COMMAND_TEMPLATE[0x108..0x10C]);
            update_checksums(&mut expected);
            assert!(build_command_sector(&settings).unwrap() == expected, "{settings:?}");
            seen.extend([(0, settings.time_idx), (1, settings.ch1_volt_idx), (2, settings.ch2_volt_idx)]);
        }
        assert_eq!(seen.len(), DEVICE_TIMEBASES + 2 * VOLTS_PER_DIV.len());
    }

    #[test]
    fn codes_match_the_captured_labels() {
        let time = |code: u8| TIME_PER_DIV[(code - FIRST_TIME_CODE) as usize].label;
        assert_eq!([0x0B, 0x10, 0x18, 0x1C, 0x20, 0x26].map(time),
                   ["500ns", "10µs", "1ms", "10ms", "0.1s", "4s"]);
        assert!(TIME_PER_DIV.windows(2).all(|w| w[0].seconds < w[1].seconds));
        assert_eq!([1, 5, 9, 15].map(|code: usize| VOLTS_PER_DIV[code - 1].0),
                   ["2mV", "25mV", "0.1V", "10V"]);
    }

    #[test]
    fn refuses_settings_outside_the_tables() {
        let ok = Settings { time_idx: 21, ch1_volt_idx: 8, ch2_volt_idx: 8, selected: 0 };
        assert!(build_command_sector(&ok).is_some());
        assert!(build_command_sector(&Settings { time_idx: DEVICE_TIMEBASES, ..ok }).is_none());
        assert!(build_command_sector(&Settings { ch2_volt_idx: 15, ..ok }).is_none());
    }

    #[test]
    fn only_accepts_the_known_disk_layout() {
        let mut root = *include_bytes!("../testdata/root_dir.bin");
        assert!(command_file_in_place(&root));
        let entry = root.windows(11).position(|w| w == b"_COMMAND   ").unwrap();
        root[entry + 26] = 6; // where Update.bin lives
        assert!(!command_file_in_place(&root));
        assert!(!command_file_in_place(&[0; SECTOR_SIZE]));
    }

    #[test]
    fn calibration_with_battery() {
        // CR2016, 3.23 V according to a multimeter: (channel, V/DIV, probe, ADC value).
        let measured = [
            (0, 1.0, 1.0, 202), (0, 2.0, 1.0, 161), (0, 5.0, 1.0, 137), (0, 10.0, 1.0, 129),
            (0, 0.5, 10.0, 137), (0, 1.0, 10.0, 129), (0, 2.0, 10.0, 125),
            (1, 1.0, 1.0, 203), (1, 2.0, 1.0, 162), (1, 5.0, 1.0, 138), (1, 10.0, 1.0, 130),
        ];
        for (channel, v_per_div, probe, adc) in measured {
            let volt_idx = VOLTS_PER_DIV.iter().position(|v| v.1 == v_per_div).unwrap();
            let volts = adc_to_volts(adc, channel, volt_idx, probe);
            let one_step = v_per_div * probe / COUNTS_PER_DIV;
            assert!((volts - 3.23).abs() <= one_step, "CH{} {v_per_div} V/DIV {probe}x: {volts} V", channel + 1);
        }
        assert_eq!(adc_to_volts(122, 1, 11, 1.0), 0.0);
        // Grounded input at 2 mV/DIV: zero far below the middle of the ADC range
        assert!(adc_to_volts(51, 0, 0, 1.0).abs() < 0.0001);
        assert!(adc_to_volts(64, 1, 0, 1.0).abs() < 0.0001);
        assert_eq!(ZERO[0].len(), VOLTS_PER_DIV.len());
        assert!(is_out_of_range(254) && !is_out_of_range(202));
        let (low, high) = volts_in_range(1, 8, 10.0);
        for adc in 0..=255 {
            let volts = adc_to_volts(adc, 1, 8, 10.0);
            assert_eq!(is_out_of_range(adc), volts < low || volts > high);
        }
    }
}
