use std::path::PathBuf;

use clap::Parser;
use kiprim_dc310s::sim::Simulator;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_serial::{SerialPort, SerialStream};

/// Simulated DC310S on a virtual serial port, for trying `dc310s` and its TUI
/// without hardware.
///
/// Type `load <ohms>` (or `load off` for an open circuit) on stdin to change
/// the connected load while it runs.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Path of the symlink pointing at the virtual port.
    #[arg(long, default_value = "/tmp/dc310s-sim")]
    link: PathBuf,

    /// Initial load resistance in ohms.
    #[arg(long, default_value_t = 10.0)]
    load: f64,

    /// Behave like a unit that does not implement MEAS:ALL:INFO?.
    #[arg(long)]
    no_info: bool,

    /// Print every command and reply.
    #[arg(short, long)]
    verbose: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // The slave end stays open here so the master never sees a hang-up while
    // no client is connected.
    let (master, slave) = SerialStream::pair()?;
    let slave_path = slave.name().ok_or("virtual port has no name")?;

    if cli.link.is_symlink() {
        std::fs::remove_file(&cli.link)?;
    }
    std::os::unix::fs::symlink(&slave_path, &cli.link)?;
    eprintln!(
        "simulating a DC310S on {} -> {slave_path}\nrun: dc310s -p {} tui",
        cli.link.display(),
        cli.link.display()
    );

    let mut sim = Simulator::new().with_load(cli.load).with_noise();
    if cli.no_info {
        sim = sim.without_info();
    }

    let result = serve(master, sim, cli.verbose).await;
    let _ = std::fs::remove_file(&cli.link);
    drop(slave);
    result
}

async fn serve(
    master: SerialStream,
    mut sim: Simulator,
    verbose: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let (rd, mut wr) = tokio::io::split(master);
    let mut port_lines = BufReader::new(rd).lines();
    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdin_open = true;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    loop {
        tokio::select! {
            line = port_lines.next_line() => {
                let Some(line) = line? else { break };
                let reply = sim.handle(&line);
                if verbose {
                    eprintln!("< {}   > {}", line.trim(), reply.as_deref().unwrap_or("-"));
                }
                if let Some(reply) = reply {
                    wr.write_all(format!("{reply}\r\n").as_bytes()).await?;
                }
            }
            line = stdin_lines.next_line(), if stdin_open => match line? {
                None => stdin_open = false,
                Some(l) => match l.trim().strip_prefix("load ").map(str::trim) {
                    Some("off") => {
                        sim.set_load(f64::INFINITY);
                        eprintln!("load: open circuit");
                    }
                    Some(v) => match v.parse::<f64>() {
                        Ok(ohms) if ohms > 0.0 => {
                            sim.set_load(ohms);
                            eprintln!("load: {ohms} ohm");
                        }
                        _ => eprintln!("usage: load <ohms>|off"),
                    },
                    None => eprintln!("usage: load <ohms>|off"),
                },
            },
            _ = tokio::signal::ctrl_c() => break,
            _ = term.recv() => break,
        }
    }
    Ok(())
}
