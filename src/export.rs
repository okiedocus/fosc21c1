//! Saving recordings to CSV files and the window to PNG files.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// A recording in volts or other units, `dt` seconds per sample, starting at `start` seconds.
pub struct Recording<'a> {
    pub samples: &'a [(f32, f32)],
    pub enabled: [bool; 2],
    pub units: [&'a str; 2],
    pub start: f64,
    pub dt: f64,
    /// Name, unit and values of the math channel
    pub math: Option<(String, String, &'a [f32])>,
}

impl Recording<'_> {
    /// One line per sample with the enabled channels. With `decimal_comma` in
    /// the form that Excel expects in countries such as the Netherlands.
    pub fn to_csv(&self, decimal_comma: bool) -> String {
        let separator = if decimal_comma { ';' } else { ',' };
        let mut csv = String::from("Time (s)");
        for ch in (0..2).filter(|&ch| self.enabled[ch]) {
            csv += &format!("{separator}CH{} ({})", ch + 1, self.units[ch]);
        }
        if let Some((name, unit, _)) = &self.math {
            csv += &format!("{separator}{name} ({unit})");
        }
        csv.push('\n');
        for (i, &(ch1, ch2)) in self.samples.iter().enumerate() {
            let mut line = format!("{:.9}", self.start + i as f64 * self.dt);
            for (volts, _) in [ch1, ch2].iter().zip(self.enabled).filter(|(_, on)| *on) {
                let _ = write!(line, "{separator}{volts:.6}");
            }
            if let Some((.., values)) = &self.math {
                // An integral can be very small.
                let _ = write!(line, "{separator}{:.9}", values.get(i).copied().unwrap_or(f32::NAN));
            }
            if decimal_comma {
                line = line.replace('.', ",");
            }
            csv.push_str(&line);
            csv.push('\n');
        }
        csv
    }
}

/// `Fosc21C1` in the home folder. Not in Documents: the ransomware protection
/// of Windows (controlled folder access) stops unknown programs there, with a
/// misleading "file not found".
pub fn folder() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join("Fosc21C1"))
}

/// The image as a PNG file. Without transparency: a window has none.
pub fn to_png(image: &egui::ColorImage) -> Result<Vec<u8>, png::EncodingError> {
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, image.size[0] as u32, image.size[1] as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let pixels: Vec<u8> = image.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(data)
}

/// Writes to a new file, see `create`.
pub fn save(folder: &Path, prefix: &str, extension: &str, data: &[u8]) -> io::Result<PathBuf> {
    let (mut file, path) = create(folder, prefix, extension)?;
    file.write_all(data)?;
    Ok(path)
}

/// Creates the first free name, such as `prefix_0001.csv`, `prefix_0002.csv`, …
/// Never overwrites a file.
pub fn create(folder: &Path, prefix: &str, extension: &str) -> io::Result<(File, PathBuf)> {
    std::fs::create_dir_all(folder)?;
    let mut number = 1;
    loop {
        let path = folder.join(format!("{prefix}_{number:04}.{extension}"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => number += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Shows a folder in the file manager.
pub fn open_folder(folder: &Path) -> io::Result<()> {
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    std::process::Command::new(program).arg(folder).spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(enabled: [bool; 2]) -> Recording<'static> {
        Recording { samples: &[(0.5, -0.0008), (3.24, 0.02)], enabled, units: ["V", "V"], start: -0.0001, dt: 1e-6, math: None }
    }

    #[test]
    fn math_channel() {
        let math = Some(("Integral CH1".into(), "V·s".into(), &[0.0, 0.0000025][..]));
        let csv = Recording { math, units: ["A", "V"], ..recording([true, false]) }.to_csv(true);
        let lines: Vec<_> = csv.lines().collect();
        assert_eq!(lines[0], "Time (s);CH1 (A);Integral CH1 (V·s)");
        assert!(lines[2].ends_with(";3,240000;0,000002500"), "{csv}");
    }

    #[test]
    fn decimal_point() {
        assert_eq!(
            recording([true, true]).to_csv(false),
            "Time (s),CH1 (V),CH2 (V)\n\
             -0.000100000,0.500000,-0.000800\n\
             -0.000099000,3.240000,0.020000\n"
        );
    }

    #[test]
    fn decimal_comma_and_only_enabled_channels() {
        assert_eq!(
            recording([false, true]).to_csv(true),
            "Time (s);CH2 (V)\n-0,000100000;-0,000800\n-0,000099000;0,020000\n"
        );
    }

    #[test]
    fn png_has_the_same_pixels() {
        let colors = [egui::Color32::RED, egui::Color32::GREEN, egui::Color32::BLUE];
        let pixels = [colors, [egui::Color32::from_rgb(1, 2, 3); 3]].concat();
        let data = to_png(&egui::ColorImage::new([3, 2], pixels)).unwrap();
        let mut reader = png::Decoder::new(io::Cursor::new(data)).read_info().unwrap();
        assert_eq!(reader.info().size(), (3, 2));
        let mut found = [0; 18];
        reader.next_frame(&mut found).unwrap();
        assert_eq!(found, [255, 0, 0, 0, 255, 0, 0, 0, 255, 1, 2, 3, 1, 2, 3, 1, 2, 3]);
    }

    #[test]
    fn never_overwrites() {
        let folder = std::env::temp_dir().join(format!("fosc21c1-test-{}", std::process::id()));
        let first = save(&folder, "x", "csv", b"a").unwrap();
        let second = save(&folder, "x", "csv", b"b").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "b");
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(second).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
