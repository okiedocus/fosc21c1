# USB protocol of the Fosc21C1

How the FocusOscillograph Fosc21C1 talks to a computer over USB, for anyone who wants to write their own software for it.

This is not official documentation. It was worked out from USB captures and from measurements with known signals, on **one**
device with USB ID `0483:572A`. Where something is a guess or unknown, it says so. Corrections are welcome as an issue.

The older Fosc21 models have a serial chip and another protocol, see the
[sigrok wiki](https://sigrok.org/wiki/Focussz_Fosc21). The WiFi connection is not described here.

The code that goes with this document is [src/protocol.rs](../src/protocol.rs) (formats) and
[src/device.rs](../src/device.rs) (reading and writing).

## In short

- The oscilloscope is a USB **mass storage device**: a FAT16 disk with the label `Fosc21C` and sectors of 512 bytes.
- **Measurements:** read sector `0x1000` over and over. Every read gives new data.
- **Settings:** write one sector, the contents of the hidden file `_Command`.
- There is no trigger in the device. Software has to find it in the samples.
- All numbers are little-endian.

> **Warning:** write nothing except `_Command`. `Update.bin` on the same disk has to do with the firmware.

## Opening the device

Reads must bypass the cache of the operating system, otherwise every read returns the same sector:

| System | Path | Flag |
|---|---|---|
| Windows | `\\.\X:`, with the letter of the drive | `FILE_FLAG_NO_BUFFERING` |
| Linux | `/dev/disk/by-label/Fosc21C` | `O_DIRECT` |

Both need a buffer that is aligned to the sector size. On Linux, a udev rule gives access without root, see
[linux/99-fosc21c1.rules](../linux/99-fosc21c1.rules).

The files `_Command` and `_Data_TR` in the root folder are a good way to recognize the disk. Only one program can use the
oscilloscope at a time.

## Reading measurements: sector `0x1000`

| Offset | Meaning |
|---|---|
| `0x00` | 8 bytes, constant until the settings change; then bytes 4–7 change |
| `0x08` | u32 counter, 480 higher at every read |
| `0x18` | u32 number of stream bytes in this sector, 0 to 480 |
| `0x1C` | the stream bytes |
| `0x1FC` | 4 bytes, probably a checksum. Not decoded: not CRC32, STM32 CRC, XOR or sum |

The data keeps coming by itself; the computer does not have to send anything to keep it going.

At fast timebases, several sectors are read in one go, all starting at `0x1000`. Each has its own header, counter and
length. The vendor software reads 16 sectors up to 1 ms/DIV, then 9 (2 ms), 4 (4 ms), 3 (5 ms), 2 (10 ms) and 1 from
20 ms/DIV.

### The stream

Put the stream bytes of all sectors one after the other. They form frames, which continue across sector boundaries: a
header of 16 bytes, then the samples.

| Header byte | Meaning |
|---|---|
| 0–1 | `FF 02` |
| 2–3 | length of the samples in bytes, 7 bits per byte, lowest first: `b2 + 128 × b3` |
| 4–5 | unknown |
| 6 | sequence number, 7 bits |
| 7 | `43` |
| 8–9 | u16. Bits 0–14: bytes per screen of 16 divisions. Bit 15: separate recordings |
| 10–15 | unknown; 15 is probably a checksum |

The samples are pairs of bytes: CH1, CH2, CH1, CH2 and so on.

- A sample is never `FF`, so `FF` always starts a new header. When settings change, a frame can be cut short.
- The number of stream bytes in a sector is sometimes odd. The pair then continues in the next sector.

There are two kinds of data:

- **0.2 ms/DIV and slower:** a continuous stream. The frames join up without gaps.
- **0.1 ms/DIV and faster:** every frame is a separate recording, one screen wide. The time between them is unknown.

| Time/DIV | Pairs per screen |
|---|---|
| 500 ns | 8 |
| 1 µs, 2 µs, 4 µs, 5 µs | 16, 32, 64, 80 |
| 10 µs, 20 µs | 161, 323 |
| 40 µs to 0.1 ms | 512 |
| 0.2 ms, 0.4 ms, 0.5 ms | 533, 1066, 1333 |
| 1 ms to 4 s | 1600 |

### Time between samples

The simple formula, `16 × time per division / pairs per screen`, makes frequencies read up to 1.5 % too high. Everything
measured fits a timer of 180 MHz that takes one tick more, with at least 1 µs per sample:

```
ticks = max(floor(16 × time_per_div / pairs_per_screen × 180 MHz), 180) + 1
step  = ticks / 180 MHz
```

This was checked with signals of 1 to 100 kHz, from 1 µs to 5 ms/DIV. For slower timebases it is assumed; there it makes
less than 0.01 % difference.

### From sample to volts

```
volts = (sample − zero) / 25 × volts_per_div × probe
```

`probe` is 1 or 10, as the switch on the probe. The 25 steps per division were calibrated with a battery at 1 to
10 V/DIV, and are assumed for the rest. `zero` differs per channel and range:

| V/DIV | 2 mV | 5 mV | 10 mV | 20 mV | 25 mV | 40 mV | 50 mV | 80 mV | 0.1 V and up |
|---|---|---|---|---|---|---|---|---|---|
| CH1 | 50.7 | 95.6 | 110.7 | 118.0 | 119.3 | 115.2 | 117.3 | 120.3 | 121.25 |
| CH2 | 64.2 | 101.0 | 113.4 | 119.5 | 120.5 | 117.4 | 119.0 | 121.3 | 122.0 |

These were measured on one device, so yours can differ. The readings can also shift by a step. A sample of 254 means that
the voltage is too high for the range.

## Changing settings: `_Command`

The file is one sector, `0x211` on the disk.

- **Windows** refuses raw writes to a mounted disk, so write the existing file `X:\_Command`, without buffering.
- **Linux:** write sector `0x211` directly. First check in the root folder (sector `0x1F0`) that `_Command` starts at
  cluster 3 and is 512 bytes long, so that nothing else can be overwritten.

The sector is write-only: reading it from the device gives filler text (`Commandxxx…`). The active settings can therefore
not be read; send your own when you connect.

| Offset | Meaning |
|---|---|
| `0x60` | V/DIV of CH1, see below |
| `0x74` | V/DIV of CH2 |
| `0x108` | u32, different every time the vendor software starts. An old value is accepted |
| `0x122` | channel whose V/DIV changes: 0 = CH1, 1 = CH2. That channel is calibrated again |
| `0x123` | Time/DIV, see below |
| `0x1F0` | XOR of the 124 u32 words from `0x000` to `0x1EF` |
| `0x1F4` | sum of the same words, modulo 2³² |

The meaning of the other bytes is unknown. Take a sector that is known to work, such as
[testdata/command_sector.bin](../testdata/command_sector.bin), change only the fields above, and calculate the XOR and the
sum again.

**V/DIV codes**

| | | | | |
|---|---|---|---|---|
| `01` 2 mV | `02` 5 mV | `03` 10 mV | `04` 20 mV | `05` 25 mV |
| `06` 40 mV | `07` 50 mV | `08` 80 mV | `09` 0.1 V | `0A` 0.2 V |
| `0B` 0.5 V | `0C` 1 V | `0D` 2 V | `0E` 5 V | `0F` 10 V |

**Time/DIV codes**

| | | | |
|---|---|---|---|
| `0B` 500 ns | `0C` 1 µs | `0D` 2 µs | `0E` 4 µs |
| `0F` 5 µs | `10` 10 µs | `11` 20 µs | `12` 40 µs |
| `13` 50 µs | `14` 0.1 ms | `15` 0.2 ms | `16` 0.4 ms |
| `17` 0.5 ms | `18` 1 ms | `19` 2 ms | `1A` 4 ms |
| `1B` 5 ms | `1C` 10 ms | `1D` 20 ms | `1E` 40 ms |
| `1F` 50 ms | `20` 0.1 s | `21` 0.2 s | `22` 0.4 s |
| `23` 0.5 s | `24` 1 s | `25` 2 s | `26` 4 s |

4 s/DIV is the slowest setting of the device. The vendor software makes slower ones by leaving out samples.

### After a change

The device confirms new settings by changing bytes 4–7 of the data sector, within about 50 ms. That does not mean that the
next samples are good:

- **After a V/DIV change** the channel is calibrated. Good data starts after about 1.9 s. Before that come old samples, a
  pause and a stray frame after about 1 s. This program ignores the first 1.6 s. If `0x122` does not name the channel that
  changed, there is no calibration.
- **After any change** old samples can come first, and nothing in the headers tells them apart. This program reads as fast
  as it can and ignores everything up to a sector that is not full, or a limit: 140 kB, or 700 kB from 1 ms/DIV.

## Reading too slowly

If the computer does not read fast enough, samples are lost without a trace: the counter and the sequence numbers simply
continue. The device keeps 10.4 to 11.2 kB of the stream, which is not long:

| Time/DIV | Time until samples are lost |
|---|---|
| 0.2 and 0.5 ms | 31 ms |
| 1 ms | 52 ms |
| 10 ms | 0.5 s |
| 0.1 s | 4 s |

The only way to notice it is to compare the time between reads with these limits, see [src/pace.rs](../src/pace.rs).

## Not known

- The checksums at `0x1FC` and in the frame header
- The other bytes of the frame header and of `_Command`
- Where the offset and AC/DC coupling are set, if the device can do that
- The connection over WiFi
