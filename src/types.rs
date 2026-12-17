use crate::error::{Error, Result};

/// Limits of the DC310S. Output ranges from the manual (section 6); the
/// protection maxima are what a unit with firmware V3.3.0 accepts and uses as
/// defaults (the manual says 31 V / 10.1 A).
pub const MAX_VOLTAGE: f64 = 30.0;
pub const MAX_CURRENT: f64 = 10.0;
pub const MAX_OVP: f64 = 32.0;
pub const MAX_OCP: f64 = 10.2;

/// Reply to `*IDN?`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub manufacturer: String,
    pub model: String,
    pub serial: String,
    pub firmware: String,
}

/// Voltage, current and power measured at the output terminals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measurement {
    pub voltage: f64,
    pub current: f64,
    pub power: f64,
}

/// Operating mode reported by `MEAS:ALL:INFO?`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Standby,
    ConstantVoltage,
    ConstantCurrent,
    Fault,
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Mode::Standby => "STANDBY",
            Mode::ConstantVoltage => "CV",
            Mode::ConstantCurrent => "CC",
            Mode::Fault => "FAULT",
        })
    }
}

/// Fault flags and mode, only available when the unit supports `MEAS:ALL:INFO?`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Detail {
    pub over_voltage: bool,
    pub over_current: bool,
    pub over_temperature: bool,
    pub mode: Mode,
}

/// A full snapshot of the output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Status {
    pub measurement: Measurement,
    pub output: bool,
    /// `None` if the unit does not implement `MEAS:ALL:INFO?`.
    pub detail: Option<Detail>,
}

/// The configured (not measured) values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    pub output: bool,
    pub voltage: f64,
    pub current: f64,
    pub ovp: f64,
    pub ocp: f64,
}

pub(crate) fn check_range(what: &'static str, value: f64, max: f64) -> Result<f64> {
    if value.is_finite() && (0.0..=max).contains(&value) {
        Ok(value)
    } else {
        Err(Error::OutOfRange {
            what,
            value,
            min: 0.0,
            max,
        })
    }
}
