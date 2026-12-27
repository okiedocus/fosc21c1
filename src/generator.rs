//! The signal source for a Bode plot: an ESP32 with the program in
//! `tools/esp32-signal`, over a serial port.

use std::io::{ErrorKind, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

const BAUD: u32 = 115_200;
/// Opening the port can restart the ESP32.
const START_TIME: Duration = Duration::from_millis(1500);
const REPLY_TIME: Duration = Duration::from_millis(800);
const ATTEMPTS: usize = 3;

/// Lowest and highest frequency of the program on the ESP32
pub const RANGE: (u32, u32) = (10, 100_000);

pub struct Generator {
    tx: Sender<u32>,
    rx: Receiver<Result<f64, String>>,
}

/// Names of the serial ports, those of USB first
pub fn ports() -> Vec<String> {
    let mut ports = serialport::available_ports().unwrap_or_default();
    ports.sort_by_key(|p| !matches!(p.port_type, serialport::SerialPortType::UsbPort(_)));
    ports.into_iter().map(|p| p.port_name).collect()
}

impl Generator {
    /// Opens the port in the background; errors come from `reply`.
    pub fn open(port: &str) -> Self {
        let (tx, commands) = mpsc::channel::<u32>();
        let (replies, rx) = mpsc::channel();
        let name = port.to_string();
        thread::spawn(move || {
            let mut port = match connect(&name) {
                Ok(port) => port,
                Err(e) => {
                    let _ = replies.send(Err(format!("{name}: {e}")));
                    return;
                }
            };
            // Ends when the other side is dropped.
            for hz in commands {
                let _ = replies.send(set(&mut port, hz).map_err(|e| format!("{name}: {e}")));
            }
        });
        Self { tx, rx }
    }

    /// Asks for a square wave. `reply` gives the frequency that it really became.
    pub fn set(&self, hz: u32) {
        let _ = self.tx.send(hz);
    }

    pub fn reply(&self) -> Option<Result<f64, String>> {
        self.rx.try_recv().ok()
    }
}

fn connect(name: &str) -> serialport::Result<Box<dyn serialport::SerialPort>> {
    let mut port = serialport::new(name, BAUD).timeout(Duration::from_millis(50)).dtr_on_open(false).open()?;
    // These two lines are the reset and boot buttons of the ESP32.
    port.write_data_terminal_ready(false)?;
    port.write_request_to_send(false)?;
    thread::sleep(START_TIME);
    Ok(port)
}

fn set(port: &mut Box<dyn serialport::SerialPort>, hz: u32) -> Result<f64, String> {
    let mut answer = String::new();
    for _ in 0..ATTEMPTS {
        let _ = port.clear(serialport::ClearBuffer::Input);
        port.write_all(format!("{hz} 50\n").as_bytes()).map_err(|e| e.to_string())?;
        answer = read_line(port).map_err(|e| e.to_string())?;
        if let Some(real) = parse(&answer) {
            return Ok(real);
        }
    }
    Err(match answer.trim() {
        "" => "no answer. Is the test signal program on the ESP32?".into(),
        other => format!("unexpected answer: {}", other.chars().take(60).collect::<String>()),
    })
}

fn read_line(port: &mut Box<dyn serialport::SerialPort>) -> std::io::Result<String> {
    let started = Instant::now();
    let mut line = Vec::new();
    while started.elapsed() < REPLY_TIME && !line.ends_with(b"\n") {
        let mut byte = [0];
        match port.read(&mut byte) {
            Ok(1) => line.push(byte[0]),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// `OK 1000.000 Hz, …`
fn parse(answer: &str) -> Option<f64> {
    let (hz, _) = answer.trim().strip_prefix("OK ")?.split_once(" Hz,")?;
    hz.parse().ok().filter(|&hz: &f64| hz > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_answers() {
        assert_eq!(parse("OK 1009.998 Hz, high 247.5 us of 990.1 us, GPIO 4\r\n"), Some(1009.998));
        assert_eq!(parse("OK 1 kHz with a fault every 20 ms, GPIO 4\r\n"), None);
        assert_eq!(parse("ERR use: …"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn missing_port_is_an_error() {
        let generator = Generator::open("no such port");
        let reply = generator.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(reply.unwrap_err().starts_with("no such port: "));
    }
}
