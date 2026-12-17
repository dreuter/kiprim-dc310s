mod tui;
mod udev;

use std::time::Duration;

use clap::{Parser, Subcommand};
use kiprim_dc310s::{DEFAULT_BAUD, Dc310s};

/// Command line control for the Kiprim DC310S power supply.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Serial port of the power supply.
    #[arg(short, long, env = "DC310S_PORT", default_value = "/dev/kiprim-dc310s")]
    port: String,

    #[arg(long, default_value_t = DEFAULT_BAUD)]
    baud: u32,

    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the terminal UI with live readouts and charts.
    Tui {
        /// Time between measurements in milliseconds.
        #[arg(short, long, default_value_t = 250)]
        interval: u64,
    },
    /// Find the supply's USB port and install a udev rule for /dev/kiprim-dc310s
    /// (run with sudo).
    UdevInstall,
    /// Show identity, output state, mode, measurements and configured values.
    Info,
    /// Turn the output on.
    PowerOn,
    /// Turn the output off.
    PowerOff,
    /// Print info, turn the output off for a while (skipped if it is already
    /// off) and back on, printing info after each switch.
    PowerCycle {
        /// Seconds to keep the output off (at least 0.5).
        #[arg(short, long, default_value_t = 3.0)]
        delay: f64,
    },
    /// Set the output voltage in V (0..=30).
    SetVoltage { volts: f64 },
    /// Set the output current in A (0..=10).
    SetCurrent { amps: f64 },
    /// Set the over-voltage protection in V (0..=32).
    SetOvp { volts: f64 },
    /// Set the over-current protection in A (0..=10.2).
    SetOcp { amps: f64 },
    /// Reset the unit to factory defaults.
    Reset,
    /// Lock the front-panel controls for remote operation (SYST:REM).
    Remote,
    /// Unlock the front-panel controls (SYST:LOC).
    Local,
}

#[tokio::main]
async fn main() {
    if let Err(e) = run(Cli::parse()).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(cli.command, Cmd::UdevInstall) {
        return udev::install().await;
    }
    let psu = Dc310s::open_with_baud(&cli.port, cli.baud)?;
    match cli.command {
        Cmd::UdevInstall => unreachable!("handled above"),
        Cmd::Tui { interval } => tui::run_tui(psu, cli.port, interval).await?,
        Cmd::Info => {
            info(&psu).await?;
        }
        Cmd::PowerOn => psu.set_output(true).await?,
        Cmd::PowerOff => psu.set_output(false).await?,
        Cmd::PowerCycle { delay } => power_cycle(&psu, delay).await?,
        Cmd::SetVoltage { volts } => psu.set_voltage(volts).await?,
        Cmd::SetCurrent { amps } => psu.set_current(amps).await?,
        Cmd::SetOvp { volts } => psu.set_voltage_limit(volts).await?,
        Cmd::SetOcp { amps } => psu.set_current_limit(amps).await?,
        Cmd::Reset => psu.reset().await?,
        Cmd::Remote => psu.remote().await?,
        Cmd::Local => psu.local().await?,
    }
    Ok(())
}

/// Pause after switching the output before reading it back.
const SETTLE: Duration = Duration::from_millis(500);

/// The settle pause after power-off counts toward `delay`, so the output is
/// off for `delay` seconds (at least `SETTLE`). If the output is already off,
/// it is only turned on.
async fn power_cycle(psu: &Dc310s, delay: f64) -> Result<(), Box<dyn std::error::Error>> {
    let delay =
        Duration::try_from_secs_f64(delay).map_err(|_| "delay must be 0 or more seconds")?;
    println!("== before");
    if info(psu).await? {
        power_off_and_wait(psu, delay).await?;
    } else {
        println!("\n== output already off, turning it on");
    }

    psu.set_output(true).await?;
    tokio::time::sleep(SETTLE).await;
    println!("\n== output on");
    info(psu).await?;
    Ok(())
}

async fn power_off_and_wait(psu: &Dc310s, delay: Duration) -> kiprim_dc310s::Result<()> {
    psu.set_output(false).await?;
    tokio::time::sleep(SETTLE).await;
    println!("\n== output off");
    info(psu).await?;

    let remaining = delay.saturating_sub(SETTLE);
    println!("\n== waiting {:.1} s", remaining.as_secs_f64());
    tokio::time::sleep(remaining).await;
    Ok(())
}

/// Prints the device state and returns whether the output is on.
async fn info(psu: &Dc310s) -> kiprim_dc310s::Result<bool> {
    let id = psu.identify().await?;
    let status = psu.status().await?;
    let set = psu.settings().await?;
    let m = status.measurement;

    println!(
        "device:   {} {} S/N {} FW {}",
        id.manufacturer, id.model, id.serial, id.firmware
    );
    println!("output:   {}", if status.output { "on" } else { "off" });
    if let Some(d) = status.detail {
        println!("mode:     {}", d.mode);
        let faults: Vec<&str> = [
            (d.over_voltage, "over-voltage"),
            (d.over_current, "over-current"),
            (d.over_temperature, "over-temperature"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        if !faults.is_empty() {
            println!("faults:   {}", faults.join(", "));
        }
    }
    println!(
        "measured: {:.3} V  {:.3} A  {:.3} W",
        m.voltage, m.current, m.power
    );
    println!("set:      {:.3} V  {:.3} A", set.voltage, set.current);
    println!("limits:   OVP {:.3} V  OCP {:.3} A", set.ovp, set.ocp);
    Ok(set.output)
}
