//! Known signals to test the oscilloscope app: a square wave or serial text.
//!
//! Output: GPIO 4 (3.3 V). Starts at 1000 Hz, 25 % high.
//! Over USB serial (115200 baud), one of these and Enter changes it:
//! - `<Hz> <percent high>`, e.g. `10000 50`
//! - `uart <baud> <8N1, 8E1 or 8O1> <pause>`, e.g. `uart 9600 8N1 20`: numbered lines
//!   of text with a pause in ms between them
//! - `fault <short, runt or stop> <every>`, e.g. `fault runt 1000`: 1 kHz, 50 % high,
//!   with a fault every so many ms: a high pulse of 100 instead of 500 µs, one of about
//!   half the voltage, or 50 ms without pulses
//!
//! The reply gives the values really made: a period is a whole number of 0.1 µs,
//! or of 1.6 µs below 153 Hz.

#![no_std]
#![no_main]

use core::fmt::Write;

use esp_hal::{
    Blocking,
    delay::Delay,
    gpio::Flex,
    main,
    mcpwm::{
        McPwm, PeripheralClockConfig,
        operator::PwmPinConfig,
        timer::PwmWorkingMode,
    },
    uart::{Config, Parity, Uart, UartTx},
};

esp_bootloader_esp_idf::esp_app_desc!();

/// 160 MHz / 16
const TICKS_PER_SECOND: u32 = 10_000_000;
const PRESCALER: u8 = 15;
/// Below this the period does not fit in 16 bits: then the ticks are 16 times as long.
const MIN_FAST_HZ: u32 = 153;
const SLOW_FACTOR: u32 = 16;
const MIN_HZ: u32 = 10;
const MAX_HZ: u32 = 100_000;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

#[derive(Clone, Copy)]
enum Signal {
    /// Period and high time in ticks, which take `factor` times 0.1 µs
    Square { period: u32, high: u32, factor: u32 },
    Text { baud: u32, parity: Parity, pause_ms: u32 },
    Faults { fault: Fault, every_ms: u32 },
}

#[derive(Clone, Copy)]
enum Fault {
    Short,
    Runt,
    Stop,
}

/// Both internal resistors of GPIO 4 at once: half the voltage when the pin is not
/// driven. For this pin they are in the register of touch pad 0.
fn set_both_pulls(on: bool) {
    const TOUCH_PAD0: *mut u32 = 0x3FF4_8494 as *mut u32;
    const PULL_UP_AND_DOWN: u32 = 1 << 27 | 1 << 28;
    // SAFETY: a register of the ESP32; nothing else uses this pin meanwhile.
    unsafe {
        let value = TOUCH_PAD0.read_volatile() & !PULL_UP_AND_DOWN;
        TOUCH_PAD0.write_volatile(if on { value | PULL_UP_AND_DOWN } else { value });
    }
}

fn parse(line: &[u8]) -> Option<Signal> {
    let mut words = core::str::from_utf8(line).ok()?.split_ascii_whitespace();
    let first = words.next()?;
    let signal = if first == "uart" {
        let baud = words.next()?.parse().ok()?;
        let parity = match words.next()? {
            "8N1" => Parity::None,
            "8E1" => Parity::Even,
            "8O1" => Parity::Odd,
            _ => return None,
        };
        let pause_ms = words.next()?.parse().ok()?;
        if !(300..=1_000_000).contains(&baud) || pause_ms > 10_000 {
            return None;
        }
        Signal::Text { baud, parity, pause_ms }
    } else if first == "fault" {
        let fault = match words.next()? {
            "short" => Fault::Short,
            "runt" => Fault::Runt,
            "stop" => Fault::Stop,
            _ => return None,
        };
        let every_ms = words.next()?.parse().ok()?;
        if !(2..=1_000_000).contains(&every_ms) {
            return None;
        }
        Signal::Faults { fault, every_ms }
    } else {
        let hz: u32 = first.parse().ok()?;
        let percent: u32 = words.next()?.parse().ok()?;
        if !(MIN_HZ..=MAX_HZ).contains(&hz) || !(1..=99).contains(&percent) {
            return None;
        }
        let factor = if hz < MIN_FAST_HZ { SLOW_FACTOR } else { 1 };
        let period = (TICKS_PER_SECOND / factor + hz / 2) / hz;
        Signal::Square { period, high: (period * percent + 50) / 100, factor }
    };
    words.next().is_none().then_some(signal)
}

/// Collects a line; an overlong one is refused as a whole.
#[derive(Default)]
struct Line {
    text: [u8; 32],
    len: usize,
}

impl Line {
    /// The next command if a line is complete: `Some(None)` is a wrong one.
    fn poll(&mut self, uart: &mut Uart<'_, Blocking>) -> Option<Option<Signal>> {
        while uart.read_ready() {
            let mut byte = [0u8];
            if !matches!(uart.read(&mut byte), Ok(1)) {
                continue;
            }
            match byte[0] {
                b'\r' | b'\n' if self.len == 0 => {}
                b'\r' | b'\n' => {
                    let result = self.text.get(..self.len).and_then(parse);
                    self.len = 0;
                    return Some(result);
                }
                b => {
                    if let Some(slot) = self.text.get_mut(self.len) {
                        *slot = b;
                    }
                    self.len = (self.len + 1).min(self.text.len() + 1);
                }
            }
        }
        None
    }
}

#[main]
fn main() -> ! {
    let mut p = esp_hal::init(esp_hal::Config::default());
    // The USB chip on the board is connected to GPIO 1 and 3.
    let mut uart = Uart::new(p.UART0, Config::default())
        .unwrap()
        .with_tx(p.GPIO1)
        .with_rx(p.GPIO3);

    let mut line = Line::default();
    let mut wanted = parse(b"1000 25");
    loop {
        wanted = match wanted {
            Some(Signal::Square { period, high, factor }) => {
                let clock = PeripheralClockConfig::with_prescaler(PRESCALER);
                let mut pwm = McPwm::new(p.MCPWM0.reborrow(), clock);
                pwm.operator0.set_timer(&pwm.timer0);
                let mut pin = pwm
                    .operator0
                    .with_pin_a(p.GPIO4.reborrow(), PwmPinConfig::UP_ACTIVE_HIGH);
                pin.set_timestamp(high as u16);
                pwm.timer0.start(clock.timer_clock_with_prescaler(
                    (period - 1) as u16,
                    PwmWorkingMode::Increase,
                    (factor - 1) as u8,
                ));
                let (period, high) = (period * factor, high * factor);
                let mhz = TICKS_PER_SECOND as u64 * 1000 / period as u64;
                let _ = write!(
                    uart,
                    "OK {}.{:03} Hz, high {}.{} us of {}.{} us, GPIO 4\r\n",
                    mhz / 1000,
                    mhz % 1000,
                    high / 10,
                    high % 10,
                    period / 10,
                    period % 10,
                );
                loop {
                    if let Some(next) = line.poll(&mut uart) {
                        break next;
                    }
                }
            }
            Some(Signal::Text { baud, parity, pause_ms }) => {
                let config = Config::default().with_baudrate(baud).with_parity(parity);
                match UartTx::new(p.UART1.reborrow(), config) {
                    Ok(tx) => {
                        let mut tx = tx.with_tx(p.GPIO4.reborrow());
                        let _ = write!(uart, "OK text at {baud} baud, pause {pause_ms} ms, GPIO 4\r\n");
                        let mut number = 0u32;
                        loop {
                            if let Some(next) = line.poll(&mut uart) {
                                break next;
                            }
                            let _ = write!(tx, "{number:05} Hello Fosc21C1!\r\n");
                            number = (number + 1) % 100_000;
                            if pause_ms > 0 {
                                let _ = tx.flush();
                                Delay::new().delay_millis(pause_ms);
                            }
                        }
                    }
                    Err(_) => None,
                }
            }
            Some(Signal::Faults { fault, every_ms }) => {
                let mut pin = Flex::new(p.GPIO4.reborrow());
                pin.set_low();
                pin.set_output_enable(true);
                set_both_pulls(true);
                let _ = write!(uart, "OK 1 kHz with a fault every {every_ms} ms, GPIO 4\r\n");
                let delay = Delay::new();
                let mut count = 0;
                let next = loop {
                    count += 1;
                    let now = count >= every_ms;
                    if now {
                        count = 0;
                    }
                    match fault {
                        Fault::Runt if now => {
                            pin.set_output_enable(false);
                            delay.delay_micros(500);
                            pin.set_output_enable(true);
                        }
                        Fault::Stop if now => delay.delay_millis(50),
                        _ => {
                            pin.set_high();
                            delay.delay_micros(if now { 100 } else { 500 });
                            pin.set_low();
                        }
                    }
                    // During the low half, so that it does not disturb the pulses
                    if let Some(next) = line.poll(&mut uart) {
                        break next;
                    }
                    delay.delay_micros(500);
                };
                set_both_pulls(false);
                next
            }
            None => {
                let _ = write!(
                    uart,
                    "ERR use: <{MIN_HZ}-{MAX_HZ} Hz> <1-99 %>, uart <baud> <8N1|8E1|8O1> <pause ms>, fault <short|runt|stop> <every ms>\r\n"
                );
                loop {
                    if let Some(next) = line.poll(&mut uart) {
                        break next;
                    }
                }
            }
        };
    }
}
