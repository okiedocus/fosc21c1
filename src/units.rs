//! What a channel measures: volts, or something else through a clamp or sensor.

use serde::{Deserialize, Serialize};

const MAX_NAME: usize = 8;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unit {
    /// For example `A` or `°C`
    pub name: String,
    /// Millivolts per unit; negative when the voltage goes down
    pub sensitivity: f64,
    /// Millivolts at 0 units
    pub zero: f64,
}

impl Default for Unit {
    fn default() -> Self {
        Self::new("V", 1000.0, 0.0)
    }
}

/// To choose from; the user can change them.
pub const PRESETS: [(&str, &str, f64, f64); 9] = [
    ("Volt", "V", 1000.0, 0.0),
    ("Clamp 1 mV/A", "A", 1.0, 0.0),
    ("Clamp 10 mV/A", "A", 10.0, 0.0),
    ("Clamp 100 mV/A", "A", 100.0, 0.0),
    ("ACS712 5 A", "A", 185.0, 2500.0),
    ("ACS712 20 A", "A", 100.0, 2500.0),
    ("ACS712 30 A", "A", 66.0, 2500.0),
    ("LM35", "°C", 10.0, 0.0),
    ("TMP36", "°C", 10.0, 500.0),
];

impl Unit {
    pub fn new(name: &str, sensitivity: f64, zero: f64) -> Self {
        Self { name: name.into(), sensitivity, zero }
    }

    pub fn is_usable(&self) -> bool {
        (1e-3..=1e6).contains(&self.sensitivity.abs())
            && (-1e6..=1e6).contains(&self.zero)
            && self.name == clean(&self.name)
    }

    /// Name in the list; `None` if it is none of those
    pub fn preset(&self) -> Option<&'static str> {
        PRESETS.iter().find(|p| *self == Self::new(p.1, p.2, p.3)).map(|p| p.0)
    }

    /// Units per volt
    pub fn per_volt(&self) -> f32 {
        (1000.0 / self.sensitivity) as f32
    }

    pub fn of_volts(&self, volts: f32) -> f32 {
        volts * self.per_volt() - (self.zero / self.sensitivity) as f32
    }

    /// A value in this unit that was measured in `other`
    pub fn convert(&self, value: f32, other: &Self) -> f32 {
        self.of_volts(((f64::from(value) * other.sensitivity + other.zero) / 1000.0) as f32)
    }
}

/// Without characters that have a meaning in CSV files
pub fn clean(name: &str) -> String {
    let allowed = |c: &char| !c.is_control() && !matches!(c, ';' | ',' | '"' | '(' | ')');
    name.trim_start().chars().filter(allowed).take(MAX_NAME).collect()
}

/// Of the product of two values
pub fn product(a: &str, b: &str) -> String {
    match (a, b) {
        ("V", "A") | ("A", "V") => "W".into(),
        _ => format!("{a}·{b}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensors() {
        let of = |name| {
            let p = PRESETS.iter().find(|p| p.0 == name).unwrap();
            Unit::new(p.1, p.2, p.3)
        };
        let close = |a: f32, b: f32| assert!((a - b).abs() < 1e-4, "{a} {b}");
        close(of("Clamp 100 mV/A").of_volts(0.25), 2.5);
        close(of("TMP36").of_volts(0.75), 25.0); // data sheet
        close(of("ACS712 5 A").of_volts(2.5 - 0.185), -1.0);
        assert_eq!(Unit::default().of_volts(3.23), 3.23);
        close(Unit::new("A", -100.0, 0.0).of_volts(0.1), -1.0);
        for p in PRESETS {
            assert!(of(p.0).is_usable());
            assert_eq!(of(p.0).preset(), Some(p.0));
        }
        assert_eq!(Unit::new("bar", 100.0, 0.0).preset(), None);
    }

    #[test]
    fn converts_between_units() {
        let (celsius, volt) = (Unit::new("°C", 10.0, 500.0), Unit::default());
        assert!((volt.convert(25.0, &celsius) - 0.75).abs() < 1e-6);
        assert!((celsius.convert(0.75, &volt) - 25.0).abs() < 1e-4);
    }

    #[test]
    fn names() {
        assert_eq!(clean(" l/min"), "l/min");
        assert_eq!(clean("a;b,(c)\n\"d"), "abcd");
        assert_eq!(clean("123456789"), "12345678");
        assert!(!Unit::new("a;b", 1.0, 0.0).is_usable());
        assert!(!Unit::new("A", 0.0, 0.0).is_usable());
        assert!(!Unit::new("A", f64::NAN, 0.0).is_usable());
        assert_eq!((product("V", "A"), product("V", "V")), ("W".into(), "V·V".into()));
    }
}
