//! Background thread that polls the scope's data sector and writes settings.
//! The only thing ever written to the scope is the 512-byte file `_Command`.
//! Also feeds long recordings on the computer itself.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crate::pace::{self, Pace};
use crate::protocol::{self, Chunk, Settings, StreamParser, SECTOR_SIZE};
use crate::record::{self, Recorder};
use crate::simulator::{self, Simulator};

/// Same pace as the vendor software (~63 reads per second).
const POLL_INTERVAL: Duration = Duration::from_millis(15);
const MAX_SECTORS: usize = 16;

/// Old samples can arrive until the scope confirms new settings.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(1);

/// After a change of range the scope recalibrates: old data, a pause, a stray
/// frame after about 1 s, and good data from about 1.85 s.
const RANGE_SETTLE: Duration = Duration::from_millis(1600);

/// If the computer reads too slowly, the scope keeps 40 frames of 3216 bytes and
/// sends those first, also after new settings. This is slightly more than that.
const SCOPE_BUFFER: usize = 140_000;

/// The same samples after a change to a slow timebase: the scope then packs them
/// in short frames, at 4 s/DIV with 16 bytes of header for every 4 of data.
const SCOPE_BUFFER_SHORT_FRAMES: usize = 5 * SCOPE_BUFFER;

/// Time between attempts to find the scope again
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// Messages flowing from the device thread to the UI.
#[derive(Debug)]
pub enum DeviceMsg {
    Connected { path: String },
    /// `error` is `None` when the user asked for it.
    Disconnected { error: Option<String> },
    /// The connection was lost. `Connected` follows when the scope is back.
    Reconnecting { error: String },
    /// With the settings they were measured with; `None` right after connecting
    Samples(Chunk, Option<Settings>),
    /// Samples were missed: the counter jumped, or the computer read too slowly.
    Gap { too_slow: bool },
    /// Undecoded stream bytes, for the raw log view.
    RawBytes(Vec<u8>),
    DeviceList(Vec<String>),
    /// Samples from here on use the new settings. `confirmed` is false when the
    /// scope showed no change, which is normal if it already had them.
    Applied { confirmed: bool },
    WriteFailed(String),
    /// About once per second during a long recording
    Recording { path: PathBuf, seconds: f64 },
    /// The recording ended: the file, or what went wrong
    Recorded(Result<PathBuf, String>),
}

/// Commands flowing from the UI to the device thread.
#[derive(Debug)]
pub enum DeviceCmd {
    Connect(String),
    Disconnect,
    ListDevices,
    Apply(Settings),
    /// Only for a simulation
    SetFrequency(f64),
    StartRecording(record::Options),
    StopRecording,
    /// As if the cable was pulled out
    #[cfg(test)]
    LoseConnection,
}

pub struct DeviceHandle {
    pub tx: Sender<DeviceCmd>,
    pub rx: Receiver<DeviceMsg>,
}

impl DeviceHandle {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::channel();
        thread::spawn(move || {
            // An error only means that the UI is gone.
            let _ = device_loop(cmd_rx, msg_tx);
        });
        Self { tx: cmd_tx, rx: msg_rx }
    }
}

fn device_loop(
    cmd_rx: Receiver<DeviceCmd>,
    msg_tx: Sender<DeviceMsg>,
) -> Result<(), mpsc::SendError<DeviceMsg>> {
    let mut scope: Option<Source> = None;
    let mut parser = StreamParser::default();
    let mut pace = Pace::default();
    let mut last_counter: Option<u32> = None;
    let mut sectors = MAX_SECTORS; // enough for any setting
    let mut pending: Option<([u8; 4], Instant)> = None;
    let mut applied: Option<Settings> = None;
    let mut ignore_until: Option<Instant> = None;
    // After the scope confirmed new settings: how much of what it sends can still
    // be older than that, in bytes
    let mut catching_up: Option<usize> = None;
    // Stays open when the connection is lost, and continues after reconnecting
    let mut recorder: Option<Recorder> = None;
    let mut simulation = None;
    let mut device = String::new();
    // From losing the connection until the scope has its settings again
    let mut recovering = false;
    let mut next_try = Instant::now();

    loop {
        let started = Instant::now();
        let mut lost: Option<String> = None;
        let mut retry = None;
        if recovering && scope.is_none() && started >= next_try {
            next_try = started + RETRY_INTERVAL;
            retry = find_again(&device, list_devices()).map(DeviceCmd::Connect);
        }

        loop {
            match retry.take().map_or_else(|| cmd_rx.try_recv(), Ok) {
                Ok(DeviceCmd::Connect(path)) => {
                    parser.reset();
                    pace.reset();
                    last_counter = None;
                    pending = None;
                    applied = None;
                    ignore_until = None;
                    catching_up = None;
                    sectors = MAX_SECTORS;
                    scope = None; // close first, in case it is the same disk
                    match Source::open(&path) {
                        Ok(s) => {
                            scope = Some(s);
                            device.clone_from(&path);
                            // Never mix real and simulated signals in one file.
                            let previous = std::mem::replace(&mut simulation, simulator::simulation(&path));
                            if previous != simulation && let Some(r) = recorder.take() {
                                keep_awake(false);
                                let result = r.finish().map_err(|e| e.to_string());
                                msg_tx.send(DeviceMsg::Recorded(result))?;
                            }
                            msg_tx.send(DeviceMsg::Connected { path })?;
                        }
                        Err(e) if recovering => lost = Some(describe(&e)),
                        Err(e) => msg_tx.send(DeviceMsg::Disconnected {
                            error: Some(describe(&e)),
                        })?,
                    }
                }
                Ok(DeviceCmd::Disconnect) => {
                    scope = None;
                    recovering = false;
                    lost = None;
                    msg_tx.send(DeviceMsg::Disconnected { error: None })?;
                }
                Ok(DeviceCmd::ListDevices) => {
                    let devices = list_devices().into_iter().chain(simulator::names()).collect();
                    msg_tx.send(DeviceMsg::DeviceList(devices))?;
                }
                Ok(DeviceCmd::Apply(settings)) => {
                    if let Some(s) = scope.as_mut() {
                        // Read the tag now: right after connecting there is none yet.
                        let result = s.settings_tag().and_then(|tag| {
                            s.write_settings(&settings)?;
                            Ok(tag)
                        });
                        match result {
                            Ok(tag) => {
                                pending = Some((tag, Instant::now()));
                                pace.reset();
                                sectors = protocol::TIME_PER_DIV[settings.time_idx].sectors;
                                let only_time_changed = applied
                                    .is_some_and(|a| Settings { time_idx: settings.time_idx, ..a } == settings);
                                if !only_time_changed {
                                    ignore_until = Some(Instant::now() + RANGE_SETTLE);
                                }
                                applied = Some(settings);
                                recovering = false;
                                if let Some(r) = &mut recorder {
                                    r.interrupt();
                                }
                            }
                            // The scope may not be ready yet. Without settings
                            // the samples have no scale, so start again.
                            Err(e) if recovering => lost = Some(describe(&e)),
                            Err(e) => msg_tx.send(DeviceMsg::WriteFailed(describe(&e)))?,
                        }
                    }
                }
                Ok(DeviceCmd::SetFrequency(hz)) => {
                    if let Some(Source::Simulator(s)) = &mut scope {
                        s.set_frequency(hz);
                    }
                }
                Ok(DeviceCmd::StartRecording(options)) => match Recorder::start(options) {
                    Ok(r) => {
                        msg_tx.send(DeviceMsg::Recording { path: r.path().into(), seconds: 0.0 })?;
                        recorder = Some(r);
                        keep_awake(true);
                    }
                    Err(e) => msg_tx.send(DeviceMsg::Recorded(Err(e.to_string())))?,
                },
                Ok(DeviceCmd::StopRecording) => {
                    keep_awake(false);
                    if let Some(r) = recorder.take() {
                        let result = r.finish().map_err(|e| e.to_string());
                        msg_tx.send(DeviceMsg::Recorded(result))?;
                    }
                }
                #[cfg(test)]
                Ok(DeviceCmd::LoseConnection) => lost = Some("test".into()),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if let Some(r) = recorder.take() {
                        let _ = r.finish(); // the window is gone, nobody to tell
                    }
                    return Ok(());
                }
            }
        }

        if lost.is_none() && let Some(s) = scope.as_mut() {
            let start = Instant::now();
            match s.read_data(if catching_up.is_some() { MAX_SECTORS } else { sectors }) {
                Ok(raw) => {
                    let end = Instant::now();
                    let mut data = Vec::new();
                    let mut emptied = false;
                    // The lost part is somewhere in what the scope still had, so
                    // skip all of that.
                    if simulation.is_none() && pace.too_slow(start, end) {
                        pace.reset();
                        parser.reset();
                        catching_up = Some(scope_buffer(applied.as_ref()));
                        if let Some(r) = &mut recorder {
                            r.interrupt();
                        }
                        msg_tx.send(DeviceMsg::Gap { too_slow: true })?;
                    }
                    for sector in raw.iter().filter_map(protocol::parse_data_sector) {
                        if last_counter == Some(sector.counter) {
                            continue;
                        }
                        if last_counter.is_some_and(|c| {
                            sector.counter.wrapping_sub(c) != protocol::COUNTER_STEP
                        }) {
                            data.clear();
                            parser.reset();
                            pace.reset();
                            if let Some(r) = &mut recorder {
                                r.interrupt();
                            }
                            msg_tx.send(DeviceMsg::Gap { too_slow: false })?;
                        }
                        last_counter = Some(sector.counter);
                        if let Some((old_tag, since)) = pending {
                            let confirmed = sector.settings_tag != old_tag;
                            if confirmed || since.elapsed() > CONFIRM_TIMEOUT {
                                pending = None;
                                data.clear();
                                parser.reset();
                                catching_up = Some(scope_buffer(applied.as_ref()));
                                msg_tx.send(DeviceMsg::Applied { confirmed })?;
                            }
                        }
                        if let Some(left) = catching_up {
                            catching_up = still_old(left, sector.data.len());
                            if catching_up.is_none() {
                                parser.reset();
                            }
                            continue;
                        }
                        if ignore_until.is_some_and(|t| Instant::now() >= t) {
                            ignore_until = None;
                            parser.reset();
                        }
                        if pending.is_none() && ignore_until.is_none() {
                            data.extend_from_slice(sector.data);
                            emptied = pace::emptied(sector.data.len());
                        }
                    }
                    if !data.is_empty() {
                        let chunks = parser.push(&data);
                        if let (Some(settings), Some(chunk)) = (&applied, chunks.last()) {
                            if chunk.burst {
                                pace.reset(); // separate recordings: always time in between
                            } else {
                                let step = protocol::sample_step(settings.time_idx, chunk.pairs_per_screen);
                                let pairs = chunks.iter().map(|c| c.samples.len()).sum();
                                pace.add(data.len(), pairs, step, emptied, end);
                            }
                        }
                        for chunk in chunks {
                            if let (Some(r), Some(settings)) = (&mut recorder, &applied) {
                                match record_chunk(r, &chunk, settings) {
                                    Ok(false) => {}
                                    Ok(true) => msg_tx.send(DeviceMsg::Recording {
                                        path: r.path().into(),
                                        seconds: r.time(),
                                    })?,
                                    Err(e) => {
                                        recorder = None;
                                        keep_awake(false);
                                        msg_tx.send(DeviceMsg::Recorded(Err(e.to_string())))?;
                                    }
                                }
                            }
                            msg_tx.send(DeviceMsg::Samples(chunk, applied))?;
                        }
                        msg_tx.send(DeviceMsg::RawBytes(data))?;
                    }
                }
                Err(e) => lost = Some(describe(&e)),
            }
        }

        if let Some(error) = lost {
            scope = None;
            recovering = true;
            next_try = Instant::now() + RETRY_INTERVAL;
            msg_tx.send(DeviceMsg::Reconnecting { error })?;
        }

        thread::sleep(POLL_INTERVAL.saturating_sub(started.elapsed()));
    }
}

/// How much the scope can still send from before a change to `settings`
fn scope_buffer(settings: Option<&Settings>) -> usize {
    // The separate recordings have no sign that the old samples are over, and
    // from 0.2 to 0.5 ms/DIV catching up takes long. There the frames are long,
    // so the limit must not be higher than needed.
    if settings.is_some_and(|s| protocol::TIME_PER_DIV[s.time_idx].seconds < 0.000_9) {
        SCOPE_BUFFER
    } else {
        SCOPE_BUFFER_SHORT_FRAMES
    }
}

/// How many old bytes can follow after a sector with `len` bytes, if there were
/// at most `left`. `None` when the next sector is new.
fn still_old(left: usize, len: usize) -> Option<usize> {
    // A sector that is not full: the scope has no more. The separate recordings
    // at fast timebases always fill the sectors.
    if len < protocol::DATA_MAX { None } else { left.checked_sub(len).filter(|&left| left > 0) }
}

/// Windows can give the scope another drive letter when it comes back. With
/// several scopes it must be the same one.
fn find_again(device: &str, found: Vec<String>) -> Option<String> {
    if simulator::simulation(device).is_some() || found.iter().any(|d| d == device) {
        return Some(device.into());
    }
    <[String; 1]>::try_from(found).ok().map(|[only]| only)
}

/// Stops the computer from going to sleep by itself during a recording. The
/// screen may still turn off. Ends with this thread at the latest.
#[cfg(windows)]
fn keep_awake(on: bool) {
    unsafe extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }
    const CONTINUOUS: u32 = 0x8000_0000;
    const SYSTEM_REQUIRED: u32 = 1;
    // SAFETY: takes flags only.
    unsafe { SetThreadExecutionState(CONTINUOUS | if on { SYSTEM_REQUIRED } else { 0 }) };
}

/// A Raspberry Pi does not go to sleep by itself.
#[cfg(not(windows))]
fn keep_awake(_on: bool) {}

/// Separate recordings at the fast timebases have unknown gaps between them, so
/// only the continuous stream is recorded.
fn record_chunk(recorder: &mut Recorder, chunk: &Chunk, settings: &Settings) -> io::Result<bool> {
    if chunk.burst {
        recorder.interrupt();
        return Ok(false);
    }
    let [(p1, u1), (p2, u2)] = [0, 1].map(|ch| recorder.scale(ch));
    let volts: Vec<[f32; 2]> = chunk
        .samples
        .iter()
        .map(|&(a, b)| {
            [
                u1.of_volts(protocol::adc_to_volts(a, 0, settings.ch1_volt_idx, p1)),
                u2.of_volts(protocol::adc_to_volts(b, 1, settings.ch2_volt_idx, p2)),
            ]
        })
        .collect();
    recorder.push(&volts, protocol::sample_step(settings.time_idx, chunk.pairs_per_screen))
}

/// Unbuffered disk access requires an aligned buffer.
#[repr(align(4096))]
struct Aligned<const N: usize>([u8; N]);

/// Where the data comes from
enum Source {
    Scope(Scope),
    Simulator(Box<Simulator>),
}

impl Source {
    fn open(path: &str) -> io::Result<Self> {
        if let Some(simulator) = Simulator::open(path) {
            return Ok(Self::Simulator(Box::new(simulator)));
        }
        Scope::open(path).map(Self::Scope)
    }

    fn settings_tag(&mut self) -> io::Result<[u8; 4]> {
        match self {
            Self::Scope(s) => s.settings_tag(),
            Self::Simulator(s) => Ok(s.settings_tag()),
        }
    }

    fn write_settings(&mut self, settings: &Settings) -> io::Result<()> {
        match self {
            Self::Scope(s) => s.write_settings(settings),
            Self::Simulator(s) => s
                .write_settings(settings)
                .then_some(())
                .ok_or_else(|| io::Error::other("Settings not supported yet")),
        }
    }

    fn read_data(&mut self, sectors: usize) -> io::Result<&[[u8; SECTOR_SIZE]]> {
        match self {
            Self::Scope(s) => s.read_sectors(protocol::DATA_LBA, sectors),
            Self::Simulator(s) => Ok(s.read_sectors(sectors)),
        }
    }
}

struct Scope {
    path: String,
    file: File,
    buf: Box<Aligned<{ MAX_SECTORS * SECTOR_SIZE }>>,
}

impl Scope {
    fn open(path: &str) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true);
        Self::unbuffered(&mut options);
        Ok(Self {
            path: path.into(),
            file: options.open(path)?,
            buf: Box::new(Aligned([0; MAX_SECTORS * SECTOR_SIZE])),
        })
    }

    fn unbuffered(options: &mut OpenOptions) {
        // Bypass the OS cache, otherwise every read returns the same sector.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
            options.custom_flags(FILE_FLAG_NO_BUFFERING);
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_DIRECT);
        }
    }

    fn settings_tag(&mut self) -> io::Result<[u8; 4]> {
        protocol::parse_data_sector(self.read_sector(protocol::DATA_LBA)?)
            .map(|s| s.settings_tag)
            .ok_or_else(|| io::Error::other("Unexpected data from the scope"))
    }

    fn write_settings(&mut self, settings: &Settings) -> io::Result<()> {
        let sector = protocol::build_command_sector(settings)
            .ok_or_else(|| io::Error::other("Settings not supported yet"))?;
        if !protocol::command_file_in_place(self.read_sector(protocol::ROOT_DIR_LBA)?) {
            return Err(io::Error::other("Unknown disk layout, nothing written"));
        }

        let mut options = OpenOptions::new();
        options.write(true); // never create or truncate
        Self::unbuffered(&mut options);
        // Windows refuses raw writes to a mounted disk, so use the file there.
        #[cfg(windows)]
        let mut file = {
            let file = options.open(format!("{}\\_Command", self.path.trim_start_matches(r"\\.\")))?;
            if file.metadata()?.len() != SECTOR_SIZE as u64 {
                return Err(io::Error::other("Unexpected size of _Command, nothing written"));
            }
            file
        };
        #[cfg(not(windows))]
        let mut file = {
            let mut file = options.open(&self.path)?;
            file.seek(SeekFrom::Start(protocol::COMMAND_LBA * SECTOR_SIZE as u64))?;
            file
        };
        let buf = Aligned(sector);
        file.write_all(&buf.0)?;
        file.sync_all()
    }

    fn read_sector(&mut self, lba: u64) -> io::Result<&[u8; SECTOR_SIZE]> {
        Ok(&self.read_sectors(lba, 1)?[0])
    }

    fn read_sectors(&mut self, lba: u64, count: usize) -> io::Result<&[[u8; SECTOR_SIZE]]> {
        let buf = &mut self.buf.0[..count * SECTOR_SIZE];
        self.file.seek(SeekFrom::Start(lba * SECTOR_SIZE as u64))?;
        self.file.read_exact(buf)?;
        Ok(buf.as_chunks().0)
    }
}

fn describe(e: &io::Error) -> String {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    if cfg!(windows) && e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
        "Scope is in use: close the original FocusOscillograph software".into()
    } else if e.kind() == io::ErrorKind::PermissionDenied {
        "No permission to read the scope (on Linux: install linux/99-fosc21c1.rules)".into()
    } else {
        e.to_string()
    }
}

/// Removable drives that contain the scope's control files.
#[cfg(windows)]
pub fn list_devices() -> Vec<String> {
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_REMOVABLE: u32 = 2;

    ('A'..='Z')
        .filter(|letter| {
            let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
            // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call.
            unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOVABLE }
        })
        .filter(|letter| {
            ["_Command", "_Data_TR"]
                .iter()
                .all(|f| std::path::Path::new(&format!("{letter}:\\{f}")).exists())
        })
        .map(|letter| format!("\\\\.\\{letter}:"))
        .collect()
}

#[cfg(not(windows))]
pub fn list_devices() -> Vec<String> {
    let path = "/dev/disk/by-label/Fosc21C";
    if std::path::Path::new(path).exists() { vec![path.into()] } else { Vec::new() }
}

/// `--probe`: read for a few seconds and print statistics, without a UI.
pub fn probe() -> Result<(), String> {
    let devices = list_devices();
    println!("Devices: {devices:?}");
    let path = devices.into_iter().next().ok_or("No scope found")?;

    let handle = DeviceHandle::spawn();
    handle.tx.send(DeviceCmd::Connect(path)).map_err(|e| e.to_string())?;

    let (mut messages, mut samples, mut gaps) = (0, 0usize, 0);
    let (mut min, mut max) = ((255, 255), (0, 0));
    let end = Instant::now() + Duration::from_secs(5);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match handle.rx.recv_timeout(left) {
            Ok(DeviceMsg::Connected { path }) => println!("Opened {path}"),
            Ok(DeviceMsg::Disconnected { error }) => return Err(error.unwrap_or_default()),
            Ok(DeviceMsg::Reconnecting { error }) => return Err(error),
            Ok(DeviceMsg::Samples(s, _)) => {
                messages += 1;
                samples += s.samples.len();
                for (a, b) in s.samples {
                    min = (a.min(min.0), b.min(min.1));
                    max = (a.max(max.0), b.max(max.1));
                }
            }
            Ok(DeviceMsg::Gap { .. }) => gaps += 1,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    println!("5 s: {messages} chunks, {samples} sample pairs, {gaps} gaps");
    if samples == 0 {
        return Err("The scope sent no samples".into());
    }
    println!("Range: first byte {}..{}, second byte {}..{}", min.0, max.0, min.1, max.1);
    Ok(())
}

/// `--write-test`: step through every setting and check that the scope follows.
/// Leaves it at 0.1 s/DIV and 0.5 V/DIV, the defaults of the UI.
pub fn write_test() -> Result<(), String> {
    let path = list_devices().into_iter().next().ok_or("No scope found")?;
    let handle = DeviceHandle::spawn();
    let send = |cmd| handle.tx.send(cmd).map_err(|e| e.to_string());
    send(DeviceCmd::Connect(path))?;

    let apply = |s: Settings| -> Result<bool, String> {
        send(DeviceCmd::Apply(s))?;
        loop {
            match handle.rx.recv_timeout(Duration::from_secs(3)).map_err(|e| e.to_string())? {
                DeviceMsg::Applied { confirmed } => return Ok(confirmed),
                DeviceMsg::WriteFailed(e) => return Err(e),
                DeviceMsg::Disconnected { error } => return Err(error.unwrap_or_default()),
                DeviceMsg::Reconnecting { error } => return Err(error),
                _ => {}
            }
        }
    };
    let collect = |time: Duration| {
        let (start, mut chunks) = (Instant::now(), Vec::new());
        while let Some(left) = time.checked_sub(start.elapsed()) {
            if let Ok(DeviceMsg::Samples(c, _)) = handle.rx.recv_timeout(left) {
                chunks.push(c);
            }
        }
        chunks
    };

    let base = Settings { time_idx: 21, ch1_volt_idx: 10, ch2_volt_idx: 10, selected: 0 };
    let mut failures = 0;

    for idx in 0..protocol::VOLTS_PER_DIV.len() {
        // Both channels change in every step, so each write must be confirmed.
        let other = protocol::VOLTS_PER_DIV.len() - 1 - idx;
        let ok = apply(Settings { ch1_volt_idx: idx, ch2_volt_idx: other, ..base })?;
        failures += u32::from(!ok);
        println!(
            "{} CH1 {:>4}  CH2 {:>4}",
            if ok { "ok  " } else { "FAIL" },
            protocol::VOLTS_PER_DIV[idx].0,
            protocol::VOLTS_PER_DIV[other].0
        );
    }
    apply(base)?;
    collect(Duration::from_millis(2500)); // data pauses after a V/DIV change

    for (time_idx, t) in protocol::TIME_PER_DIV[..protocol::DEVICE_TIMEBASES].iter().enumerate() {
        let confirmed = apply(Settings { time_idx, ..base })?;
        // The first header can take 0.8 s and the scope may first send a backlog,
        // so allow the rate a few seconds to settle.
        collect(Duration::from_millis(300));
        let (mut ok, mut seconds, mut pairs, mut last) = (false, 0, 0, None);
        while !ok && seconds < 4 {
            seconds += 1;
            let chunks = collect(Duration::from_secs(1));
            pairs = chunks.iter().map(|c| c.samples.len()).sum::<usize>();
            last = chunks.into_iter().last();
            ok = confirmed
                && last.as_ref().is_some_and(|c| {
                    let expected = expected_rate(c, t.seconds);
                    if c.burst {
                        c.samples.len() == c.pairs_per_screen
                    } else {
                        (pairs as f64 - expected).abs() < expected * 0.1 + 5.0
                    }
                });
        }
        let Some(last) = last else {
            println!("FAIL {:>5}/DIV  no samples", t.label);
            failures += 1;
            continue;
        };
        failures += u32::from(!ok);
        println!(
            "{} {:>5}/DIV  {:>4} pairs/screen  {}",
            if ok { "ok  " } else { "FAIL" },
            t.label,
            last.pairs_per_screen,
            if last.burst {
                "separate recordings".into()
            } else {
                let expected = expected_rate(&last, t.seconds);
                format!("{pairs} pairs/s (expected {expected:.0}) in second {seconds}")
            }
        );
    }
    apply(base)?;
    if failures == 0 { Ok(()) } else { Err(format!("{failures} steps failed")) }
}

fn expected_rate(chunk: &Chunk, seconds_per_div: f64) -> f64 {
    chunk.pairs_per_screen as f64 / (protocol::X_DIVS as f64 * seconds_per_div)
}

/// `--measure`: print the raw ADC averages at several V/DIV settings, for
/// calibration with a known voltage. Ends at the defaults of the UI.
pub fn measure() -> Result<(), String> {
    // 1 V, 2 V, 5 V, 10 V, 0.5 V, each recalibrating CH2 and then CH1
    let steps = [1, 0].into_iter().flat_map(|ch| [11, 12, 13, 14, 10].map(|volt| (ch, volt)));
    average_levels(steps.map(|(selected, volt_idx)| Settings {
        time_idx: 21,
        ch1_volt_idx: volt_idx,
        ch2_volt_idx: volt_idx,
        selected,
    }))
}

/// Raw ADC averages of one channel (`--zero 1` or `--zero 2`) at every V/DIV,
/// with the probe tip on its own ground clip. The other channel stays at 0.5 V.
pub fn measure_zero() -> Result<(), String> {
    let selected = match std::env::args().nth(2).as_deref() {
        Some("1") => 0,
        Some("2") => 1,
        _ => return Err("give the channel: --zero 1 or --zero 2".into()),
    };
    average_levels((0..protocol::VOLTS_PER_DIV.len()).map(|volt_idx| {
        let (ch1_volt_idx, ch2_volt_idx) =
            if selected == 0 { (volt_idx, 10) } else { (10, volt_idx) };
        // 20 ms/DIV: 5000 samples per second, enough to average out mains hum
        Settings { time_idx: 18, ch1_volt_idx, ch2_volt_idx, selected }
    }))
}

/// Applies each setting and prints the average ADC values once they settled.
fn average_levels(steps: impl Iterator<Item = Settings>) -> Result<(), String> {
    let path = list_devices().into_iter().next().ok_or("No scope found")?;
    let handle = DeviceHandle::spawn();
    let send = |cmd| handle.tx.send(cmd).map_err(|e| e.to_string());
    send(DeviceCmd::Connect(path))?;

    for settings in steps {
        send(DeviceCmd::Apply(settings))?;
        let start = Instant::now();
        let mut samples = Vec::new();
        while let Some(left) = Duration::from_millis(3500).checked_sub(start.elapsed()) {
            match handle.rx.recv_timeout(left) {
                Ok(DeviceMsg::WriteFailed(e)) => return Err(e),
                Ok(DeviceMsg::Disconnected { error }) => return Err(error.unwrap_or_default()),
                Ok(DeviceMsg::Reconnecting { error }) => return Err(error),
                // Skip the pause and the settling after a V/DIV change.
                Ok(DeviceMsg::Samples(c, _)) if start.elapsed() > Duration::from_millis(2300) => {
                    samples.extend(c.samples)
                }
                _ => {}
            }
        }
        let stats = |values: Vec<u8>| {
            let mean = values.iter().map(|&v| f64::from(v)).sum::<f64>() / values.len() as f64;
            let min = values.iter().min().copied().unwrap_or(0);
            let max = values.iter().max().copied().unwrap_or(0);
            format!("mean {mean:7.2} (min {min:3}, max {max:3})")
        };
        let volts = |idx: usize| protocol::VOLTS_PER_DIV[idx].0;
        println!(
            "CH{} calibrated  CH1 {:>5} {}  CH2 {:>5} {}  n={}",
            settings.selected + 1,
            volts(settings.ch1_volt_idx),
            stats(samples.iter().map(|s| s.0).collect()),
            volts(settings.ch2_volt_idx),
            stats(samples.iter().map(|s| s.1).collect()),
            samples.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_samples_end_with_a_part_of_a_sector_or_the_buffer() {
        assert_eq!(still_old(SCOPE_BUFFER, 0), None);
        assert_eq!(still_old(SCOPE_BUFFER, protocol::DATA_MAX - 2), None);
        let mut left = Some(SCOPE_BUFFER);
        let mut sectors = 0;
        while let Some(l) = left {
            left = still_old(l, protocol::DATA_MAX);
            sectors += 1;
        }
        assert!(sectors * protocol::DATA_MAX >= SCOPE_BUFFER && sectors < 300, "{sectors}");
    }

    #[test]
    fn old_samples_in_short_frames_take_more_room() {
        let limit = |label| {
            let time_idx = protocol::TIME_PER_DIV.iter().position(|t| t.label == label).unwrap();
            scope_buffer(Some(&Settings { time_idx, ch1_volt_idx: 0, ch2_volt_idx: 0, selected: 0 }))
        };
        // No longer than needed
        assert_eq!(limit("0.1ms"), SCOPE_BUFFER);
        assert_eq!(limit("0.5ms"), SCOPE_BUFFER);
        assert_eq!(limit("1ms"), SCOPE_BUFFER_SHORT_FRAMES);
        // 40 frames of 1600 pairs, sent again as 2 pairs with a header
        assert!(limit("4s") >= 40 * 1600 / 2 * (protocol::HEADER_LEN + 4));
        assert!(limit("4s") < 800_000, "takes too long");
    }

    #[test]
    fn finds_the_scope_again() {
        let found = |list: &[&str]| find_again("F", list.iter().map(|s| s.to_string()).collect());
        assert_eq!(found(&[]), None);
        assert_eq!(found(&["E", "F"]).as_deref(), Some("F"));
        assert_eq!(found(&["G"]).as_deref(), Some("G"));
        assert_eq!(found(&["G", "H"]), None); // which one?
    }

    #[test]
    fn a_lost_connection_comes_back_until_disconnect() {
        let handle = DeviceHandle::spawn();
        let send = |cmd| handle.tx.send(cmd).unwrap();
        // Waits for a message, but not longer than two attempts take.
        let wait = |wanted: fn(&DeviceMsg) -> bool| {
            let end = Instant::now() + RETRY_INTERVAL * 2 + Duration::from_millis(500);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                if handle.rx.recv_timeout(left).is_ok_and(|m| wanted(&m)) {
                    return true;
                }
            }
            false
        };
        let connected = |m: &DeviceMsg| matches!(m, DeviceMsg::Connected { .. });
        let reconnecting = |m: &DeviceMsg| matches!(m, DeviceMsg::Reconnecting { .. });
        let settings = Settings { time_idx: 14, ch1_volt_idx: 10, ch2_volt_idx: 10, selected: 0 };

        send(DeviceCmd::Connect("Simulation 50 Hz".into()));
        assert!(wait(connected));
        send(DeviceCmd::Apply(settings));
        send(DeviceCmd::LoseConnection);
        assert!(wait(reconnecting));
        assert!(wait(connected));

        // Settings that cannot be written yet: another attempt
        send(DeviceCmd::Apply(Settings { time_idx: protocol::DEVICE_TIMEBASES, ..settings }));
        assert!(wait(reconnecting));
        assert!(wait(connected));
        send(DeviceCmd::Apply(settings));
        assert!(wait(|m| matches!(m, DeviceMsg::Samples(..))));

        send(DeviceCmd::LoseConnection);
        assert!(wait(reconnecting));
        send(DeviceCmd::Disconnect);
        assert!(!wait(connected));
    }

    #[test]
    fn a_recording_ends_when_the_source_changes() {
        let folder = std::env::temp_dir().join(format!("fosc21c1-device-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (tx, cmd_rx) = mpsc::channel();
        let (msg_tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || {
            let _ = device_loop(cmd_rx, msg_tx);
        });
        let connect = |name: &str| tx.send(DeviceCmd::Connect(name.into())).unwrap();
        let recorded = |time| {
            let end = Instant::now() + Duration::from_millis(time);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                if let Ok(DeviceMsg::Recorded(result)) = rx.recv_timeout(left) {
                    return Some(result.unwrap());
                }
            }
            None
        };

        connect("Simulation 50 Hz");
        let settings = Settings { time_idx: 14, ch1_volt_idx: 10, ch2_volt_idx: 10, selected: 0 };
        tx.send(DeviceCmd::Apply(settings)).unwrap();
        tx.send(DeviceCmd::StartRecording(record::Options {
            folder: folder.clone(),
            prefix: "sim_rec",
            interval: 0.1,
            enabled: [true; 2],
            probe: [1.0; 2],
            units: Default::default(),
            decimal_comma: false,
        }))
        .unwrap();
        // The samples right after the settings are ignored.
        assert_eq!(recorded(RANGE_SETTLE.as_millis() as u64 + 700), None);
        connect("Simulation 50 Hz"); // the same one: continues
        assert_eq!(recorded(400), None);
        connect("Simulation 1 kHz");
        let path = recorded(3000).expect("still recording");
        assert!(std::fs::read_to_string(path).unwrap().lines().count() > 4);

        drop(tx);
        thread.join().unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
