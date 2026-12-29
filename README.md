# Okiedocus Fosc21C1 Oscilloscope

A free, open replacement for the Windows software of the **FocusOscillograph Fosc21C1**, a small two-channel USB
oscilloscope. Written in Rust, for Windows and Linux.

This is an independent project. It is not made or supported by the manufacturer of the oscilloscope.

![Two signals with cursors and measurements](docs/main.png)

Do you like this program? You can support it on Ko-fi:

<a href="https://ko-fi.com/okiedocus"><img src="assets/support_me_on_kofi_badge_blue.png" alt="Support me on Ko-fi" width="200"></a>

## No oscilloscope? Try the simulation

Choose one of the simulations in the list at the top left and click **Connect**. The pictures on this page were
made that way, which is why they say "Not a real signal".

## What it can do

**Measure**
- Two channels, 2 mV to 10 V per division, 500 ns to 3 hours per division
- Average, RMS, peak-to-peak, frequency, period, duty cycle, pulse width, rise and fall time
- Statistics of those measurements, and a graph of how they change over time
- Cursors, and other units than volts for current clamps and temperature sensors

**Find faults**
- Trigger on edges, short or long pulses, pulses that are too low, and signals that stop
- History: look back at the last 1000 screens
- Mask test: stop, save or beep when the signal differs from a reference

**Analyse**
- Spectrum, harmonics and distortion (THD)
- Calculated trace: sum, difference, product, integral and filters
- XY view, averaging and persistence
- Serial text (UART) read from the signal
- Bode plot of a filter or amplifier, with an ESP32 as signal source

**Save**
- Pictures (PNG) and measurements (CSV), and recordings of hours or days that can be opened again in the app

| Harmonics and distortion | Bode plot |
|---|---|
| ![Harmonics](docs/harmonics.png) | ![Bode plot](docs/bode.png) |

## Install

Download the file for your computer from [Releases](https://github.com/okiedocus/fosc21c1/releases) and unpack it:

| Computer | File |
|---|---|
| Windows 10 or 11 | `windows-x64.zip` |
| Linux on a PC | `linux-x64.tar.gz` |
| Raspberry Pi with a 64-bit system | `linux-arm64.tar.gz` |

Then start `fosc21c1`. Windows can warn that it does not know the program, because it is not signed: choose
**More info** and **Run anyway**.

**Linux:** allow access to the oscilloscope once, then plug it in again. Your user must be in the group `plugdev`:

```bash
sudo cp linux/99-fosc21c1.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo udevadm trigger
```

A system with a desktop has everything else the program needs. On a bare Debian, Ubuntu or Raspberry Pi OS, install
`libxkbcommon-x11-0 libgl1 libegl1 libxcursor1 libxi6` first. For the ESP32, your user must be in the group `dialout`.

Differences on Linux: the mask test cannot beep, and the computer is not kept awake during long recordings, so turn
off its sleep mode yourself.

**Build it yourself:** install [Rust](https://rustup.rs), version 1.92 or newer, download this repository and run
`cargo run --release` in its folder. The first time takes a few minutes.

## Use

1. Close the original FocusOscillograph software: only one program can use the oscilloscope at a time.
2. Plug in the oscilloscope. It appears as a small USB drive; leave the files on it alone.
3. Choose it at the top left (**Refresh** if it is not there) and click **Connect**.
4. Set **Probe** to the same position as the switch on your probe: 1× or 10×.

Files are saved in the folder `Fosc21C1` in your home folder. The keyboard shortcuts are under **More**.

> **Warning:** never connect the oscilloscope directly to mains voltage. That can kill you, and the oscilloscope is
> made for 80 V at most.

## What has been tested

- **Windows 11** with one Fosc21C1 (USB ID `0483:572A`). Zero levels were measured on that one device, so yours can be
  slightly off.
- **Linux:** Debian 13 in WSL on a PC, with the same oscilloscope: reading, all settings and reconnecting work.
- **Raspberry Pi 500** with the 64-bit Raspberry Pi OS (Debian 13), built on the Pi itself, with one Fosc21C1:
  reading and all settings work. In the first of two runs, one time setting gave a wrong number of samples; in the second
  everything was right. A 10 kHz square wave of 3.3 V was measured from 10 µs to 0.5 ms per division: the frequency was
  at most 0.11 % off, and the duty cycle at most 0.07 percentage points.
- **Not tested yet:** the Bode plot on a real circuit.
- **Not supported:** the WiFi connection, and older Fosc21 models with a serial chip.

The program only writes the settings of the oscilloscope (time and volts per division), never its firmware.

Did it work on your system, or not? Please open an issue.

## For developers

The USB protocol, as far as it is known, is described in [docs/PROTOCOL.md](docs/PROTOCOL.md). `cargo test` runs the
tests; no oscilloscope is needed. The program for the ESP32 is in [tools/esp32-signal](tools/esp32-signal).

## License

Copyright (C) 2026 okiedocus

This program is free software: you can redistribute it and/or modify it under the terms of the
[GNU General Public License](LICENSE), version 3 or (at your option) any later version. If you distribute it, changed or
not, you must also make the source code available under this license. It comes without any warranty.

The Ko-fi badge in `assets` belongs to Ko-fi and is not covered by this license.
