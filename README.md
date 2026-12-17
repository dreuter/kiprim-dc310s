# kiprim-dc310s

Async Rust library, command line tool and terminal UI for the Kiprim DC310S
programmable power supply (0-30 V, 0-10 A, USB serial, 115200 8N1, SCPI).

## Layout

- `src/` library: `Dc310s` client, typed results, background `Monitor`.
- `src/sim.rs` and `src/bin/dc310s-sim.rs` simulated unit (`dc310s-sim`).
- `src/bin/dc310s/` the `dc310s` tool: command line (`main.rs`), terminal UI
  (`tui.rs`) and udev rule installer (`udev.rs`).
- `docs/` Kiprim user manual and the OWON SPE programming manual (SCPI commands).

## Build and test

    cargo build --release
    cargo test

The tests use a simulated device, no hardware needed.

## Simulator

Try the tools without hardware:

    cargo run --bin dc310s-sim -- --load 4     # prints the virtual port, /tmp/dc310s-sim
    cargo run --bin dc310s -- -p /tmp/dc310s-sim tui

The simulator models a resistive load with CV/CC regulation and OVP/OCP
trips. Type `load <ohms>` or `load off` in its terminal to change the load,
for example to push the output into current limit. `--no-info` makes it
behave like a unit without `MEAS:ALL:INFO?`, `-v` prints every command.

## Serial port access

Your user needs access to the port (group `dialout` on most distributions).
The tools default to `/dev/kiprim-dc310s`; override with `--port` or
`DC310S_PORT`. To create that name, install a udev rule for the USB port the
supply is plugged into:

    cargo build --release
    sudo target/release/dc310s udev-install

It asks you to make sure the supply is not plugged in, then to plug it in,
and writes the rule for the port that appeared. The supply's USB serial chip
(CH340, 1a86:7523) has no serial number and is used by many adapters, so the
rule is tied to that USB port: keep the supply on it, or run `udev-install`
again after moving it.

## Command line

    dc310s info             # identity, output state, mode, measurements, set values
    dc310s set-voltage 5
    dc310s set-current 0.5
    dc310s power-on
    dc310s power-off
    dc310s power-cycle      # info, off for 3 s (--delay), on; info 0.5 s after each switch
                            # if the output is already off, it is only turned on
    dc310s --help

Other commands: `set-ovp`, `set-ocp`, `reset`, `remote`, `local`, `tui`, `udev-install`.

## Terminal UI

    dc310s tui              # --interval <ms> sets the measurement period

Keys: `v` voltage, `c` current, `p` over-voltage limit, `k` over-current
limit (type a number, Enter to apply), `o` output on/off, `r` remote
(locks the front panel), `l` local (unlocks it), `q` quit.

## Library

    let psu = kiprim_dc310s::Dc310s::open("/dev/kiprim-dc310s")?;
    psu.set_voltage(5.0).await?;
    psu.set_output(true).await?;
    let monitor = psu.monitor(std::time::Duration::from_millis(250));
    let mut rx = monitor.subscribe();   // Event::Sample / Event::Error

## Device notes

Checked on a DC310S with firmware V3.3.0 (CH340 USB serial, 1a86:7523):

- Replies use commas between fields, for example `MEAS:ALL:INFO?` returns
  `0.000,0.000,0.000,OFF,OFF,OFF,0`. `MEAS:ALL?` returns voltage and current
  only.
- Valid set commands return nothing; unknown commands return `ERR`.
- The unit accepts OVP up to 32 V and OCP up to 10.2 A (its defaults), above
  the 31 V / 10.1 A in the manual.
