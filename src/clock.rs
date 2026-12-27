//! Local date and time. A local time is kept as the seconds from 1970-01-01
//! 00:00:00 on the wall clock, so not in UTC.

use std::time::{SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;
const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The local time at a moment, according to the time zone of the system. In
/// UTC if the system cannot tell.
pub fn local(moment: SystemTime) -> i64 {
    let unix = moment.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    to_local(unix).unwrap_or(unix)
}

#[cfg(windows)]
fn to_local(unix: i64) -> Option<i64> {
    #[repr(C)]
    #[derive(Default)]
    struct WinTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    unsafe extern "system" {
        fn SystemTimeToTzSpecificLocalTime(zone: *const u8, utc: *const WinTime, local: *mut WinTime) -> i32;
    }

    let (year, month, day) = date(unix.div_euclid(DAY));
    let second = unix.rem_euclid(DAY);
    let utc = WinTime {
        year: u16::try_from(year).ok()?,
        month: month as u16,
        day: day as u16,
        hour: (second / 3600) as u16,
        minute: (second / 60 % 60) as u16,
        second: (second % 60) as u16,
        ..Default::default()
    };
    let mut local = WinTime::default();
    // SAFETY: both structs have the layout of SYSTEMTIME and outlive the call;
    // null means the time zone of the system.
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 {
        return None;
    }
    let [hour, minute, second] = [local.hour, local.minute, local.second].map(i64::from);
    let days = days(local.year.into(), local.month.into(), local.day.into());
    Some(days * DAY + hour * 3600 + minute * 60 + second)
}

#[cfg(not(windows))]
fn to_local(unix: i64) -> Option<i64> {
    let time = libc::time_t::try_from(unix).ok()?;
    // SAFETY: all zeros is a valid `tm`, and both pointers outlive the call.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&time, &mut local).is_null() {
            return None;
        }
        #[allow(clippy::useless_conversion)] // 32 bits on a 32-bit Raspberry Pi
        Some(unix + i64::from(local.tm_gmtoff))
    }
}

/// `2026-12-26 23:15:02`, which spreadsheets recognise
pub fn text(local: i64) -> String {
    let (year, month, day) = date(local.div_euclid(DAY));
    format!("{year:04}-{month:02}-{day:02} {}", time(local as f64, 0))
}

/// The opposite of `text`
pub fn parse(text: &str) -> Option<i64> {
    let (date_text, time) = text.split_once(' ')?;
    let numbers = |text: &str, separator| -> Option<[i64; 3]> {
        let parts: Vec<i64> = text.split(separator).map(|n| n.parse().ok()).collect::<Option<_>>()?;
        parts.try_into().ok()
    };
    let [year, month, day] = numbers(date_text, '-')?;
    let [hour, minute, second] = numbers(time, ':')?;
    let days = ((0..=9999).contains(&year) && (1..=12).contains(&month)).then(|| days(year, month, day))?;
    let valid = date(days) == (year, month, day)
        && (0..24).contains(&hour)
        && (0..60).contains(&minute)
        && (0..60).contains(&second);
    valid.then_some(days * DAY + hour * 3600 + minute * 60 + second)
}

/// Time of day as `23:15:02`, with decimals if wanted
pub fn time(local: f64, decimals: usize) -> String {
    // Rounded first: never 60 seconds
    let scale = 10f64.powi(decimals as i32);
    let units = (local * scale).round();
    let second_of_day = (units / scale).floor().rem_euclid(DAY as f64) as u32;
    let (h, m, s) = (second_of_day / 3600, second_of_day / 60 % 60, second_of_day % 60);
    let mut text = format!("{h:02}:{m:02}:{s:02}");
    if decimals > 0 {
        text += &format!(".{:0decimals$}", units.rem_euclid(scale) as u64);
    }
    text
}

/// For an axis with a line every `step` seconds: `23:15`, `23:15:02`, or the
/// date at midnight
pub fn label(local: f64, step: f64) -> String {
    let rounded = local.round() as i64;
    if step >= 1.0 && rounded.rem_euclid(DAY) == 0 {
        let (_, month, day) = date(rounded.div_euclid(DAY));
        return format!("{day} {}", MONTHS[month as usize - 1]);
    }
    if step >= 60.0 {
        return time(local, 0)[..5].into();
    }
    time(local, decimals(step))
}

/// Decimals needed to tell times `step` seconds apart
pub fn decimals(step: f64) -> usize {
    if step >= 1.0 { 0 } else { (-step.log10() - 1e-9).ceil().max(1.0) as usize }
}

/// Days since 1970-01-01 (Gregorian calendar, as used everywhere here)
fn days(year: i64, month: i64, day: i64) -> i64 {
    // Years from March: then the leap day comes last.
    let year = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    365 * year + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + day_of_year - 719_468
}

/// The opposite of `days`: year, month and day
fn date(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day_of_year = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (year + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_there_and_back() {
        assert_eq!(days(1970, 1, 1), 0);
        assert_eq!(days(2000, 3, 1), 11_017);
        assert_eq!(text(1_798_326_902), "2026-12-26 23:15:02");
        for day in days(1999, 1, 1)..days(2101, 1, 1) {
            let (y, m, d) = date(day);
            assert_eq!(days(y, m, d), day);
        }
        assert_eq!(date(days(2028, 2, 28) + 1), (2028, 2, 29));
        assert_eq!(date(days(2100, 2, 28) + 1), (2100, 3, 1));
    }

    #[test]
    fn reads_only_real_times() {
        assert_eq!(parse("2026-12-26 23:15:02"), Some(1_798_326_902));
        for wrong in ["", "2026-12-26", "2026-13-01 00:00:00", "2026-02-29 00:00:00", "2026-01-01 24:00:00", "a-b-c d:e:f"] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn labels() {
        let evening = 1_798_326_902.0; // 23:15:02
        assert_eq!(label(evening, 1.0), "23:15:02");
        assert_eq!(label(evening + 58.0, 60.0), "23:16");
        assert_eq!(label(evening + 0.96, 0.1), "23:15:03.0");
        assert_eq!(label(evening + 2698.0, 600.0), "27 Dec");
    }

    /// Time zones differ by whole quarters of an hour, up to 14 hours.
    #[test]
    fn local_time_of_the_system() {
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let offset = to_local(unix).unwrap() - unix;
        assert!(offset % 900 == 0 && offset.abs() <= 14 * 3600, "{offset}");
    }
}
