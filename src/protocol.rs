//! Pure parsing and formatting of the SCPI wire format.

use crate::error::{Error, Result};
use crate::types::{Detail, Identity, Measurement, Mode};

fn parse_err(command: &str, reply: &str) -> Error {
    Error::Parse {
        command: command.into(),
        reply: reply.into(),
    }
}

pub(crate) fn format_value(v: f64) -> String {
    format!("{v:.3}")
}

pub(crate) fn parse_f64(command: &str, reply: &str) -> Result<f64> {
    reply.trim().parse().map_err(|_| parse_err(command, reply))
}

/// Accepts `1`/`0` (programming manual) and `ON`/`OFF` (observed on the unit).
pub(crate) fn parse_bool(command: &str, reply: &str) -> Result<bool> {
    match reply.trim().to_ascii_uppercase().as_str() {
        "1" | "ON" => Ok(true),
        "0" | "OFF" => Ok(false),
        _ => Err(parse_err(command, reply)),
    }
}

pub(crate) fn parse_identity(command: &str, reply: &str) -> Result<Identity> {
    let parts: Vec<&str> = reply.trim().splitn(4, ',').map(str::trim).collect();
    match parts.as_slice() {
        [manufacturer, model, serial, firmware] => Ok(Identity {
            manufacturer: (*manufacturer).into(),
            model: (*model).into(),
            serial: (*serial).into(),
            firmware: firmware.strip_prefix("FV:").unwrap_or(firmware).into(),
        }),
        _ => Err(parse_err(command, reply)),
    }
}

/// Splits on commas (real unit) or whitespace (OWON manual examples).
fn fields(reply: &str) -> Vec<&str> {
    reply
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect()
}

fn measurement_from(command: &str, reply: &str, v: &[&str]) -> Result<Measurement> {
    let num = |t: &str| t.parse::<f64>().map_err(|_| parse_err(command, reply));
    match v {
        // The DC310S answers `MEAS:ALL?` with voltage and current only.
        [voltage, current] => {
            let (voltage, current) = (num(voltage)?, num(current)?);
            Ok(Measurement {
                voltage,
                current,
                power: voltage * current,
            })
        }
        [voltage, current, power] => Ok(Measurement {
            voltage: num(voltage)?,
            current: num(current)?,
            power: num(power)?,
        }),
        _ => Err(parse_err(command, reply)),
    }
}

/// `V,I` or `V,I,P`
pub(crate) fn parse_measurement(command: &str, reply: &str) -> Result<Measurement> {
    measurement_from(command, reply, &fields(reply))
}

/// `V,I,P,OVP,OCP,OTP,MODE` with flags as `ON`/`OFF` (or `1`/`0`).
pub(crate) fn parse_info(command: &str, reply: &str) -> Result<(Measurement, Detail)> {
    let tokens = fields(reply);
    if tokens.len() != 7 {
        return Err(parse_err(command, reply));
    }
    let measurement = measurement_from(command, reply, &tokens[..3])?;
    let mode = match tokens[6] {
        "0" => Mode::Standby,
        "1" => Mode::ConstantVoltage,
        "2" => Mode::ConstantCurrent,
        "3" => Mode::Fault,
        _ => return Err(parse_err(command, reply)),
    };
    let detail = Detail {
        over_voltage: parse_bool(command, tokens[3])?,
        over_current: parse_bool(command, tokens[4])?,
        over_temperature: parse_bool(command, tokens[5])?,
        mode,
    };
    Ok((measurement, detail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity() {
        let id = parse_identity("*IDN?", "KIPRIM,DC310S,123,FV:V1.0.2").unwrap();
        assert_eq!(id.model, "DC310S");
        assert_eq!(id.firmware, "V1.0.2");
        assert!(parse_identity("*IDN?", "garbage").is_err());
    }

    #[test]
    fn measurement() {
        let m = parse_measurement("MEAS:ALL?", "1.000 2.000 2.000").unwrap();
        assert_eq!((m.voltage, m.current, m.power), (1.0, 2.0, 2.0));
        // Format seen on a DC310S with firmware V3.3.0.
        let m = parse_measurement("MEAS:ALL?", "5.000,2.000").unwrap();
        assert_eq!((m.voltage, m.current, m.power), (5.0, 2.0, 10.0));
        assert!(parse_measurement("MEAS:ALL?", "1.0").is_err());
        assert!(parse_measurement("MEAS:ALL?", "1.0,x").is_err());
    }

    #[test]
    fn info() {
        let (m, d) = parse_info("MEAS:ALL:INFO?", "2.000 5.000 10.000 0 1 0 2").unwrap();
        assert_eq!(m.power, 10.0);
        assert!(d.over_current && !d.over_voltage && !d.over_temperature);
        assert_eq!(d.mode, Mode::ConstantCurrent);
        assert!(parse_info("MEAS:ALL:INFO?", "1 2 3 0 0 0 9").is_err());
        // Format seen on a DC310S with firmware V3.3.0.
        let (m, d) = parse_info("MEAS:ALL:INFO?", "0.000,0.000,0.000,OFF,ON,OFF,3").unwrap();
        assert_eq!(m.voltage, 0.0);
        assert!(d.over_current && !d.over_voltage);
        assert_eq!(d.mode, Mode::Fault);
    }

    #[test]
    fn bools() {
        assert!(parse_bool("OUTP?", "ON").unwrap());
        assert!(!parse_bool("OUTP?", "0").unwrap());
        assert!(parse_bool("OUTP?", "maybe").is_err());
    }

    #[test]
    fn values() {
        assert_eq!(format_value(1.0), "1.000");
        assert_eq!(format_value(12.3456), "12.346");
    }
}
