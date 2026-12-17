//! Software model of the DC310S for tests and for trying the tools without
//! hardware. It speaks the SCPI subset from the OWON programming manual and
//! models a resistive load with CV/CC regulation and OVP/OCP trips.
//!
//! Reply formats follow a DC310S with firmware V3.3.0: comma separated fields,
//! `ON`/`OFF` flags, `MEAS:ALL?` without power, `ERR` for unknown commands.
//! Valid set commands are answered with nothing.

use crate::types::{MAX_CURRENT, MAX_OCP, MAX_OVP, MAX_VOLTAGE};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Trip {
    OverVoltage,
    OverCurrent,
}

pub struct Simulator {
    voltage: f64,
    current: f64,
    ovp: f64,
    ocp: f64,
    output: bool,
    trip: Option<Trip>,
    load_ohms: f64,
    info: bool,
    noise: bool,
    rng: u32,
}

impl Default for Simulator {
    fn default() -> Self {
        Self::new()
    }
}

impl Simulator {
    /// Output off, 0 V / 0 A, 10 Ω load, default protection limits, no noise.
    pub fn new() -> Self {
        Self {
            voltage: 0.0,
            current: 0.0,
            ovp: MAX_OVP,
            ocp: MAX_OCP,
            output: false,
            trip: None,
            load_ohms: 10.0,
            info: true,
            noise: false,
            rng: 0x1234_5678,
        }
    }

    /// Resistance connected to the output. Use `f64::INFINITY` for no load.
    pub fn with_load(mut self, ohms: f64) -> Self {
        self.set_load(ohms);
        self
    }

    /// Pretend `MEAS:ALL:INFO?` is not implemented (replies `ERR`).
    pub fn without_info(mut self) -> Self {
        self.info = false;
        self
    }

    /// Add a few mV / mA of jitter to measurements.
    pub fn with_noise(mut self) -> Self {
        self.noise = true;
        self
    }

    pub fn set_load(&mut self, ohms: f64) {
        self.load_ohms = ohms.max(0.001);
    }

    fn jitter(&mut self, scale: f64) -> f64 {
        if !self.noise {
            return 0.0;
        }
        self.rng = self.rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((self.rng >> 8) as f64 / (1u32 << 24) as f64 - 0.5) * 2.0 * scale
    }

    /// Ideal (voltage, current, mode) for the present settings. Mode as in
    /// `MEAS:ALL:INFO?`: 0 standby, 1 CV, 2 CC, 3 fault.
    fn regulate(&self) -> (f64, f64, u8) {
        if self.trip.is_some() {
            return (0.0, 0.0, 3);
        }
        if !self.output {
            return (0.0, 0.0, 0);
        }
        let i_load = self.voltage / self.load_ohms;
        if i_load > self.current {
            (self.current * self.load_ohms, self.current, 2)
        } else {
            (self.voltage, i_load, 1)
        }
    }

    /// Latches a protection trip the way the unit cuts its output.
    fn check_protection(&mut self) {
        if !self.output {
            return;
        }
        // Protection looks at what the output would deliver, so compare the
        // set voltage and the load current, not the regulated result.
        let (v, i, _) = self.regulate();
        let trip = if v > self.ovp || self.voltage > self.ovp {
            Some(Trip::OverVoltage)
        } else if i > self.ocp {
            Some(Trip::OverCurrent)
        } else {
            None
        };
        if trip.is_some() {
            self.trip = trip;
            self.output = false;
        }
    }

    fn measured(&mut self) -> (f64, f64, f64, u8) {
        self.check_protection();
        let (v, i, mode) = self.regulate();
        let (v, i) = if mode == 1 || mode == 2 {
            (
                (v + self.jitter(0.003)).max(0.0),
                (i + self.jitter(0.001)).max(0.0),
            )
        } else {
            (v, i)
        };
        (v, i, v * i, mode)
    }

    /// Handles one command line. Returns the reply line, if any
    /// (without line terminator).
    pub fn handle(&mut self, line: &str) -> Option<String> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let (cmd, arg) = match line.split_once(char::is_whitespace) {
            Some((c, a)) => (c, a.trim()),
            None => (line, ""),
        };
        let cmd = normalise(cmd);
        let err = || Some("ERR".to_string());
        let num = |s: &str, max: f64| s.parse::<f64>().ok().filter(|v| (0.0..=max).contains(v));

        match cmd.as_str() {
            "*IDN?" => Some("KIPRIM,DC310S,SIM0001,FV:V3.3.0".into()),
            "*RST" => {
                *self = Self {
                    load_ohms: self.load_ohms,
                    info: self.info,
                    noise: self.noise,
                    rng: self.rng,
                    ..Self::new()
                };
                None
            }
            "MEAS:VOLT?" => Some(format!("{:.3}", self.measured().0)),
            "MEAS:CURR?" => Some(format!("{:.3}", self.measured().1)),
            "MEAS:POW?" => Some(format!("{:.3}", self.measured().2)),
            "MEAS:ALL?" => {
                let (v, i, _, _) = self.measured();
                Some(format!("{v:.3},{i:.3}"))
            }
            "MEAS:ALL:INFO?" if self.info => {
                let (v, i, p, mode) = self.measured();
                let flag = |t: Trip| if self.trip == Some(t) { "ON" } else { "OFF" };
                Some(format!(
                    "{v:.3},{i:.3},{p:.3},{},{},OFF,{mode}",
                    flag(Trip::OverVoltage),
                    flag(Trip::OverCurrent)
                ))
            }
            "OUTP?" => {
                self.check_protection();
                Some(if self.output { "ON" } else { "OFF" }.into())
            }
            "OUTP" => match arg.to_ascii_uppercase().as_str() {
                "1" | "ON" => {
                    self.trip = None;
                    self.output = true;
                    None
                }
                "0" | "OFF" => {
                    self.output = false;
                    None
                }
                _ => err(),
            },
            "VOLT?" => Some(format!("{:.3}", self.voltage)),
            "CURR?" => Some(format!("{:.3}", self.current)),
            "VOLT:LIM?" => Some(format!("{:.3}", self.ovp)),
            "CURR:LIM?" => Some(format!("{:.3}", self.ocp)),
            "VOLT" => num(arg, MAX_VOLTAGE).map_or_else(err, |v| {
                self.voltage = v;
                None
            }),
            "CURR" => num(arg, MAX_CURRENT).map_or_else(err, |v| {
                self.current = v;
                None
            }),
            "VOLT:LIM" => num(arg, MAX_OVP).map_or_else(err, |v| {
                self.ovp = v;
                None
            }),
            "CURR:LIM" => num(arg, MAX_OCP).map_or_else(err, |v| {
                self.ocp = v;
                None
            }),
            "SYST:REM" | "SYST:LOC" => None,
            _ => err(),
        }
    }
}

/// Upper-cases, strips a leading `:` and optional `[:SCALar]`/`:DC` nodes,
/// and maps long SCPI keywords to their short forms.
fn normalise(cmd: &str) -> String {
    let upper = cmd.trim_start_matches(':').to_ascii_uppercase();
    let (body, query) = match upper.strip_suffix('?') {
        Some(b) => (b, true),
        None => (upper.as_str(), false),
    };
    let parts: Vec<&str> = body
        .split(':')
        .filter(|p| !matches!(*p, "SCAL" | "SCALAR" | "DC"))
        .map(|p| match p {
            "MEASURE" => "MEAS",
            "VOLTAGE" => "VOLT",
            "CURRENT" => "CURR",
            "POWER" => "POW",
            "OUTPUT" => "OUTP",
            "LIMIT" => "LIM",
            "SYSTEM" => "SYST",
            "LOCAL" => "LOC",
            "REMOTE" => "REM",
            other => other,
        })
        .collect();
    format!("{}{}", parts.join(":"), if query { "?" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(sim: &mut Simulator, cmds: &[&str]) -> Vec<Option<String>> {
        cmds.iter().map(|c| sim.handle(c)).collect()
    }

    #[test]
    fn constant_voltage_then_constant_current() {
        let mut s = Simulator::new().with_load(2.0);
        run(&mut s, &["VOLT 5", "CURR 3", "OUTP ON"]);
        assert_eq!(
            s.handle("MEAS:ALL:INFO?").unwrap(),
            "5.000,2.500,12.500,OFF,OFF,OFF,1"
        );
        s.handle("CURR 1");
        assert_eq!(
            s.handle("MEAS:ALL:INFO?").unwrap(),
            "2.000,1.000,2.000,OFF,OFF,OFF,2"
        );
    }

    #[test]
    fn standby_reads_zero() {
        let mut s = Simulator::new();
        s.handle("VOLT 5");
        assert_eq!(s.handle("MEAS:ALL?").unwrap(), "0.000,0.000");
        assert_eq!(s.handle("OUTP?").unwrap(), "OFF");
    }

    #[test]
    fn over_current_trips_and_latches() {
        let mut s = Simulator::new().with_load(1.0);
        run(&mut s, &["VOLT 10", "CURR 10", "CURR:LIM 5", "OUTP ON"]);
        assert_eq!(
            s.handle("MEAS:ALL:INFO?").unwrap(),
            "0.000,0.000,0.000,OFF,ON,OFF,3"
        );
        assert_eq!(s.handle("OUTP?").unwrap(), "OFF");
        // Turning the output on clears the latch; with the limit unchanged it trips again.
        s.handle("OUTP ON");
        assert!(
            s.handle("MEAS:ALL:INFO?")
                .unwrap()
                .ends_with("OFF,ON,OFF,3")
        );
        s.handle("CURR:LIM 10");
        s.handle("OUTP ON");
        assert_eq!(
            s.handle("MEAS:ALL:INFO?").unwrap(),
            "10.000,10.000,100.000,OFF,OFF,OFF,1"
        );
    }

    #[test]
    fn over_voltage_trips() {
        let mut s = Simulator::new();
        run(&mut s, &["VOLT:LIM 4", "VOLT 5", "OUTP ON"]);
        assert_eq!(
            s.handle("MEAS:ALL:INFO?").unwrap(),
            "0.000,0.000,0.000,ON,OFF,OFF,3"
        );
    }

    #[test]
    fn accepts_long_and_mixed_case_forms() {
        let mut s = Simulator::new();
        run(&mut s, &[":Voltage 3.3", "Current 1", "output on"]);
        assert_eq!(s.handle("voltage?").unwrap(), "3.300");
        assert!(s.handle("MEASure:SCALar:ALL:DC?").is_some());
        assert_eq!(s.handle("MEAS:VOLT?").unwrap(), "3.300");
    }

    #[test]
    fn rejects_bad_input() {
        let mut s = Simulator::new().without_info();
        assert_eq!(s.handle("VOLT 31").unwrap(), "ERR");
        assert_eq!(s.handle("VOLT abc").unwrap(), "ERR");
        assert_eq!(s.handle("BOGUS?").unwrap(), "ERR");
        assert_eq!(s.handle("MEAS:ALL:INFO?").unwrap(), "ERR");
    }

    #[test]
    fn reset_restores_defaults() {
        let mut s = Simulator::new();
        run(&mut s, &["VOLT 5", "OUTP ON", "*RST"]);
        assert_eq!(s.handle("VOLT?").unwrap(), "0.000");
        assert_eq!(s.handle("OUTP?").unwrap(), "OFF");
    }
}
