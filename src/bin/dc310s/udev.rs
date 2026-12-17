//! `dc310s udev-install`: finds the supply's USB port by comparing the ttyUSB
//! devices before and after it is plugged in, and writes a udev rule for that
//! port.
//!
//! The supply's CH340 has no serial number and shares its vendor/product ID
//! with other adapters, so the physical USB port is the only thing that tells
//! it apart.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use kiprim_dc310s::Dc310s;

const RULE_PATH: &str = "/etc/udev/rules.d/99-kiprim-dc310s.rules";
const SYMLINK: &str = "kiprim-dc310s";
const PLUG_TIMEOUT: Duration = Duration::from_secs(60);

type BoxError = Box<dyn std::error::Error>;

/// The USB device a ttyUSB port belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbPort {
    /// Kernel name of the USB device, e.g. `3-9.4` (bus 3, hub port 9, port 4).
    pub kernels: String,
    pub vendor: String,
    pub product: String,
}

/// Maps `ttyUSBn` to its USB device, read from `<sys>/class/tty`.
pub fn tty_usb_ports(sys: &Path) -> BTreeMap<String, UsbPort> {
    let Ok(entries) = fs::read_dir(sys.join("class/tty")) else {
        return BTreeMap::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if !name.starts_with("ttyUSB") {
                return None;
            }
            let port = usb_port_of(&e.path().join("device"))?;
            Some((name, port))
        })
        .collect()
}

/// Walks up from the tty's device to the first ancestor with USB IDs.
fn usb_port_of(device: &Path) -> Option<UsbPort> {
    let mut dir = fs::canonicalize(device).ok()?;
    loop {
        let read = |f: &str| {
            fs::read_to_string(dir.join(f))
                .ok()
                .map(|s| s.trim().to_string())
        };
        if let (Some(vendor), Some(product)) = (read("idVendor"), read("idProduct")) {
            let kernels = dir.file_name()?.to_str()?.to_string();
            return Some(UsbPort {
                kernels,
                vendor,
                product,
            });
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Rule text for `port`. Values come from sysfs; they are checked so the
/// rule cannot be malformed by an unexpected name.
pub fn rule_text(port: &UsbPort) -> Result<String, BoxError> {
    let ok_kernels = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_digit() || c == '-' || c == '.')
    };
    let ok_id = |s: &str| s.len() == 4 && s.chars().all(|c| c.is_ascii_hexdigit());
    if !ok_kernels(&port.kernels) || !ok_id(&port.vendor) || !ok_id(&port.product) {
        return Err(format!("unexpected USB device {port:?}").into());
    }
    Ok(format!(
        "# Kiprim DC310S on USB port {k}, written by `dc310s udev-install`.\n\
         # The supply's CH340 has no serial number, so this rule is tied to the\n\
         # USB port. After moving the supply to another port, run\n\
         # `sudo dc310s udev-install` again.\n\
         SUBSYSTEM==\"tty\", KERNELS==\"{k}\", ATTRS{{idVendor}}==\"{v}\", ATTRS{{idProduct}}==\"{p}\", \\\n    \
         SYMLINK+=\"{SYMLINK}\", GROUP=\"dialout\", MODE=\"0660\", TAG+=\"uaccess\", \\\n    \
         ENV{{ID_MM_DEVICE_IGNORE}}=\"1\"\n",
        k = port.kernels,
        v = port.vendor,
        p = port.product,
    ))
}

/// Ports in `after` that were not in `before` (by tty name and USB port).
pub fn new_ports(
    before: &BTreeMap<String, UsbPort>,
    after: &BTreeMap<String, UsbPort>,
) -> Vec<(String, UsbPort)> {
    after
        .iter()
        .filter(|(name, port)| before.get(*name) != Some(port))
        .map(|(n, p)| (n.clone(), p.clone()))
        .collect()
}

fn wait_for_enter(prompt: &str) -> Result<(), BoxError> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line)? == 0 {
        return Err("no input (stdin closed)".into());
    }
    Ok(())
}

fn confirm(prompt: &str) -> Result<bool, BoxError> {
    print!("{prompt} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// Fails early, before any prompting, if the rule cannot be written.
fn check_writable() -> Result<(), BoxError> {
    let dir = Path::new(RULE_PATH).parent().unwrap_or(Path::new("/"));
    let probe: PathBuf = dir.join(".dc310s-write-test");
    match fs::write(&probe, b"") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            Err(format!("cannot write to {}: run with sudo", dir.display()).into())
        }
        Err(e) => Err(format!("cannot write to {}: {e}", dir.display()).into()),
    }
}

pub async fn install() -> Result<(), BoxError> {
    check_writable()?;
    let sys = Path::new("/sys");

    wait_for_enter(
        "Make sure the DC310S is not plugged in (unplug its USB cable if it is), then press Enter. ",
    )?;
    let before = tty_usb_ports(sys);
    if before.is_empty() {
        println!("No ttyUSB devices connected.");
    } else {
        println!("Connected ttyUSB devices (will be ignored):");
        for (name, port) in &before {
            println!(
                "  {name}  USB {}  {}:{}",
                port.kernels, port.vendor, port.product
            );
        }
    }

    println!(
        "\nNow plug in the DC310S. Waiting up to {} s...",
        PLUG_TIMEOUT.as_secs()
    );
    let start = Instant::now();
    let (name, port) = loop {
        let added = new_ports(&before, &tty_usb_ports(sys));
        match added.len() {
            0 if start.elapsed() < PLUG_TIMEOUT => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            0 => return Err("no new ttyUSB device appeared".into()),
            1 => break added.into_iter().next().unwrap(),
            _ => {
                let names: Vec<_> = added.iter().map(|(n, _)| n.as_str()).collect();
                return Err(format!(
                    "more than one new ttyUSB device appeared ({}); plug in only the DC310S",
                    names.join(", ")
                )
                .into());
            }
        }
    };
    println!(
        "Found {name} on USB port {} ({}:{}).",
        port.kernels, port.vendor, port.product
    );

    // Ask the new device who it is, so a wrong cable does not get the name.
    // udev may still be setting up the node, so give it a moment.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let dev = format!("/dev/{name}");
    let identity = match Dc310s::open(&dev) {
        Ok(psu) => psu.identify().await.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    match identity {
        Ok(id) if id.manufacturer == "KIPRIM" && id.model == "DC310S" => {
            println!(
                "It answers as {} {} S/N {}.",
                id.manufacturer, id.model, id.serial
            );
        }
        Ok(id) => {
            println!(
                "Warning: {dev} answers as {} {}, not KIPRIM DC310S.",
                id.manufacturer, id.model
            );
            if !confirm("Write the rule for this port anyway?")? {
                return Err("aborted".into());
            }
        }
        Err(e) => {
            println!("Warning: {dev} did not identify itself ({e}).");
            if !confirm("Write the rule for this port anyway?")? {
                return Err("aborted".into());
            }
        }
    }

    fs::write(RULE_PATH, rule_text(&port)?)?;
    println!("Wrote {RULE_PATH}.");
    for args in [
        &["control", "--reload-rules"][..],
        &["trigger", "--subsystem-match=tty", "--action=add"][..],
        &["settle"][..],
    ] {
        if !Command::new("udevadm").args(args).status()?.success() {
            return Err(format!("udevadm {} failed", args.join(" ")).into());
        }
    }
    let link = Path::new("/dev").join(SYMLINK);
    if link.exists() {
        println!(
            "/dev/{SYMLINK} -> {name}. Keep the supply on USB port {}.",
            port.kernels
        );
    } else {
        println!("Rules reloaded, but /dev/{SYMLINK} is missing; unplug and replug the supply.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// Builds `<root>/devices/.../<usb>/<usb>:1.0/<tty>` with USB IDs and the
    /// `<root>/class/tty/<tty>/device` link, like sysfs.
    fn add_tty(root: &Path, usb: &str, tty: &str, vendor: &str, product: &str) {
        let usb_dir = root.join("devices/pci0000:00/usb3").join(usb);
        let tty_dir = usb_dir.join(format!("{usb}:1.0")).join(tty);
        fs::create_dir_all(&tty_dir).unwrap();
        fs::write(usb_dir.join("idVendor"), format!("{vendor}\n")).unwrap();
        fs::write(usb_dir.join("idProduct"), format!("{product}\n")).unwrap();
        let class = root.join("class/tty").join(tty);
        fs::create_dir_all(&class).unwrap();
        symlink(&tty_dir, class.join("device")).unwrap();
    }

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dc310s-udev-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("class/tty")).unwrap();
        // A non-USB tty must be ignored.
        fs::create_dir_all(root.join("class/tty/ttyS0")).unwrap();
        root
    }

    #[test]
    fn finds_the_newly_plugged_port() {
        let root = temp_root("new");
        add_tty(&root, "3-9.4", "ttyUSB0", "1a86", "7523");
        let before = tty_usb_ports(&root);
        assert_eq!(before.len(), 1);
        assert_eq!(before["ttyUSB0"].kernels, "3-9.4");

        add_tty(&root, "3-3", "ttyUSB1", "1a86", "7523");
        let added = new_ports(&before, &tty_usb_ports(&root));
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].0, "ttyUSB1");
        assert_eq!(
            added[0].1,
            UsbPort {
                kernels: "3-3".into(),
                vendor: "1a86".into(),
                product: "7523".into()
            }
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn same_name_on_another_port_counts_as_new() {
        // The other adapter was unplugged and the supply took over ttyUSB0.
        let before = BTreeMap::from([(
            "ttyUSB0".to_string(),
            UsbPort {
                kernels: "3-9.4".into(),
                vendor: "1a86".into(),
                product: "7523".into(),
            },
        )]);
        let mut after = before.clone();
        after.get_mut("ttyUSB0").unwrap().kernels = "3-3".into();
        assert_eq!(new_ports(&before, &after).len(), 1);
        assert!(new_ports(&before, &before).is_empty());
    }

    #[test]
    fn rule_pins_the_port() {
        let port = UsbPort {
            kernels: "3-3".into(),
            vendor: "1a86".into(),
            product: "7523".into(),
        };
        let rule = rule_text(&port).unwrap();
        assert!(
            rule.contains(r#"KERNELS=="3-3", ATTRS{idVendor}=="1a86", ATTRS{idProduct}=="7523""#)
        );
        assert!(rule.contains(r#"SYMLINK+="kiprim-dc310s""#));
        let bad = UsbPort {
            kernels: "3-3\", RUN+=\"x".into(),
            ..port
        };
        assert!(rule_text(&bad).is_err());
    }
}
