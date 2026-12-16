//! K20 text records and port numbering from Breenix usb_inventory.rs.
//! One controller with directly attached devices, no emulated hub record.
use std::io::{self, Write};

#[derive(Default)]
pub(super) struct Device<'a> {
    pub bus: u16,
    pub number: u16,
    port: u16,
    speed: &'a [u8],
    pub ids: [u8; 4],
    pub strings: [&'a [u8]; 3],
    interfaces: Vec<(u16, &'a [u8])>,
}
impl Device<'_> {
    // K20 Spd values in Mb/s. Display names and rounding from the
    // usbutils 018 captures described in suite/README.md.
    pub fn speed_label(&self) -> Option<&'static str> {
        Some(match self.speed {
            b"1.5" => "Low Speed (1Mbps)",
            b"12" => "Full Speed (12Mbps)",
            b"480" => "High Speed (480Mbps)",
            b"5000" => "SuperSpeed (5Gbps)",
            b"10000" => "SuperSpeed+ (10Gbps)",
            b"20000" => "SuperSpeed++ (20Gbps)",
            _ => return None,
        })
    }

    pub fn superspeed(&self) -> bool {
        // USB 3.2 table 9-21, SuperSpeed and faster use 8 mA units.
        decimal(self.speed).is_ok_and(|n| n >= 5000)
    }
}

fn malformed() -> io::Error {
    io::Error::other("invalid /proc/bus/usb/devices record")
}
fn decimal(bytes: &[u8]) -> io::Result<u16> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(malformed)
}
fn field<'a>(line: &'a [u8], key: &[u8]) -> io::Result<&'a [u8]> {
    let start = line
        .windows(key.len())
        .position(|s| s == key)
        .ok_or_else(malformed)?
        + key.len();
    line[start..]
        .split(u8::is_ascii_whitespace)
        .find(|s| !s.is_empty())
        .ok_or_else(malformed)
}

pub(super) fn parse(text: &[u8]) -> io::Result<Vec<Device<'_>>> {
    let mut devices = Vec::new();
    let mut active = false;
    for line in text.split(|&b| b == b'\n') {
        if line.starts_with(b"T:") {
            devices.push(Device {
                bus: decimal(field(line, b"Bus=")?)?,
                number: decimal(field(line, b"Dev#=")?)?,
                port: decimal(field(line, b"Port=")?)?
                    .checked_add(1)
                    .ok_or_else(malformed)?,
                speed: field(line, b"Spd=")?,
                ..Device::default()
            });
            active = false;
            continue;
        }
        let Some(d) = devices.last_mut() else {
            continue;
        };
        if line.starts_with(b"P:") {
            for (offset, key) in [(0, b"Vendor="), (2, b"ProdID=")] {
                let hex = std::str::from_utf8(field(line, key)?).map_err(|_| malformed())?;
                let id = u16::from_str_radix(hex, 16).map_err(|_| malformed())?;
                d.ids[offset..offset + 2].copy_from_slice(&id.to_le_bytes());
            }
        } else if let Some(s) = line.strip_prefix(b"S:  ") {
            for (i, key) in [b"Manufacturer=" as &[u8], b"Product=", b"SerialNumber="]
                .iter()
                .enumerate()
            {
                if let Some(value) = s.strip_prefix(*key) {
                    d.strings[i] = value
                }
            }
        } else if line.starts_with(b"C:") {
            active = line.starts_with(b"C:*");
        } else if active && line.starts_with(b"I:") && decimal(field(line, b"Alt=")?)? == 0 {
            d.interfaces
                .push((decimal(field(line, b"If#=")?)?, field(line, b"Driver=")?));
        }
    }
    Ok(devices)
}

// Empty database spelling, indentation and ID spacing from bcapture --linux -tv.
pub(super) fn tree(
    out: &mut dyn Write,
    mut devices: Vec<Device<'_>>,
    verbose: bool,
) -> io::Result<()> {
    devices.sort_by_key(|d| (d.bus, d.port, d.number));
    let mut bus = None;
    for d in devices {
        if bus != Some(d.bus) {
            writeln!(out, "/:  Bus {:03}", d.bus)?;
            bus = Some(d.bus);
        }
        let row = |out: &mut dyn Write, interface: Option<u16>, driver: &[u8]| -> io::Result<()> {
            write!(out, "    |__ Port {:03}: Dev {:03}, ", d.port, d.number)?;
            if let Some(i) = interface {
                write!(out, "If {i}, ")?
            }
            write!(out, "Class=[unknown], Driver=")?;
            if driver != b"(none)" {
                out.write_all(driver)?
            }
            write!(out, ", ")?;
            out.write_all(d.speed)?;
            writeln!(out, "M")?;
            if verbose {
                let [vl, vh, pl, ph] = d.ids;
                writeln!(out, "        ID {vh:02x}{vl:02x}:{ph:02x}{pl:02x}  ")?;
            }
            Ok(())
        };
        if d.interfaces.is_empty() {
            row(out, None, b"")?
        }
        for &(number, driver) in &d.interfaces {
            row(out, Some(number), driver)?
        }
    }
    Ok(())
}
