//! pcilib(7) and kdoc driver-api/usb. The Breenix driver map is one
//! enumerated BDF and driver per line, "-" for an unclaimed function.
use super::text::{oom, render, Text};
use crate::drivers::{pci, xhci};
use alloc::{string::String, vec::Vec};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Node {
    ProcBus,
    Pci,
    Bus(u8),
    Config(u8, u8, u8),
    Drivers,
    Usb,
    Devices,
    DevBus,
    UsbRoot,
    Controller,
    Descriptors(u8),
}

impl Node {
    pub fn directory(self) -> bool {
        !matches!(
            self,
            Self::Config(..) | Self::Drivers | Self::Devices | Self::Descriptors(_)
        )
    }

    pub fn inode(self) -> u64 {
        // Outside the fixed proc and dev inode ranges, below pid_inode.
        match self {
            Self::ProcBus => 800,
            Self::Pci => 801,
            Self::Drivers => 802,
            Self::Usb => 803,
            Self::Devices => 804,
            Self::DevBus => 805,
            Self::UsbRoot => 806,
            Self::Controller => 807,
            Self::Bus(b) => 0x10000 + b as u64,
            Self::Config(b, d, f) => 0x20000 + ((b as u64) << 8) + ((d as u64) << 3) + f as u64,
            Self::Descriptors(n) => 0x30000 + n as u64,
        }
    }

    pub fn read(self, root: bool) -> Result<Vec<u8>, i32> {
        match self {
            Self::Config(bus, dev, func) => {
                // PCI Local Bus 3.0 §6.1, conventional 256-byte configuration
                // space. Enforce the header boundary before issuing reads.
                let len = if root { 256 } else { 64 };
                let mut raw = Vec::new();
                raw.try_reserve_exact(len).map_err(oom)?;
                for offset in (0..len).step_by(4) {
                    raw.extend_from_slice(
                        &pci::pci_read_config_dword(bus, dev, func, offset as u8).to_le_bytes(),
                    );
                }
                Ok(raw)
            }
            Self::Drivers => pci::inventory(|devices| {
                let mut out = Text::default();
                for d in devices {
                    out.append_fmt(format_args!(
                        "{:02x}:{:02x}.{} {}\n",
                        d.bus,
                        d.device,
                        d.function,
                        d.driver.unwrap_or("-")
                    ))?;
                }
                Ok(out.finish().into_bytes())
            }),
            Self::Devices => {
                let mut out = Text::default();
                for (index, device) in (1..=127).filter_map(xhci::usb_device).enumerate() {
                    device.describe(&mut out, index + 1).map_err(oom)?;
                }
                Ok(out.finish().into_bytes())
            }
            Self::Descriptors(n) => {
                let device = xhci::usb_device(n).ok_or(-19)?;
                let mut raw = Vec::new();
                raw.try_reserve_exact(device.raw.len()).map_err(oom)?;
                raw.extend_from_slice(&device.raw);
                Ok(raw)
            }
            _ => Err(-21),
        }
    }
}

fn hex(name: &str) -> Option<u8> {
    (name.len() == 2
        && name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    .then(|| u8::from_str_radix(name, 16).ok())
    .flatten()
}

pub fn lookup(path: &str) -> Option<Node> {
    let (parent, name) = path.rsplit_once('/')?;
    child(parent, name)
}

pub fn child(parent: &str, name: &str) -> Option<Node> {
    use Node::*;
    match (parent, name) {
        ("/dev", "bus") => Some(DevBus),
        ("/proc", "bus") => Some(ProcBus),
        ("/proc/bus", "pci") => Some(Pci),
        ("/proc/breenix", "pci-drivers") => Some(Drivers),
        ("/proc/bus", "usb") => Some(Usb),
        ("/proc/bus/usb", "devices") => Some(Devices),
        ("/dev/bus", "usb") => Some(UsbRoot),
        ("/dev/bus/usb", "001") => Some(Controller),
        ("/dev/bus/usb/001", n) if n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()) => {
            let address = n.parse().ok()?;
            xhci::usb_device(address).map(|_| Descriptors(address))
        }
        ("/proc/bus/pci", b) => {
            let b = hex(b)?;
            pci::inventory(|ds| ds.iter().any(|d| d.bus == b).then_some(Bus(b)))
        }
        _ => {
            let b = hex(parent.strip_prefix("/proc/bus/pci/")?)?;
            let (dev, func) = name.split_once('.')?;
            let dev = hex(dev)?;
            if func.len() != 1 {
                return None;
            }
            let func = func.parse().ok()?;
            pci::inventory(|ds| {
                ds.iter()
                    .any(|d| (d.bus, d.device, d.function) == (b, dev, func))
                    .then_some(Config(b, dev, func))
            })
        }
    }
}

pub fn list(path: &str) -> Option<Result<Vec<String>, i32>> {
    use Node::*;
    let dir = lookup(path)?;
    Some((|| {
        let mut names = Vec::new();
        let mut push = |args: core::fmt::Arguments<'_>| {
            names.try_reserve(1).map_err(oom)?;
            names.push(render(args)?);
            Ok::<(), i32>(())
        };
        match dir {
            ProcBus => {
                push(format_args!("pci"))?;
                push(format_args!("usb"))?;
            }
            Usb => push(format_args!("devices"))?,
            DevBus => push(format_args!("usb"))?,
            UsbRoot => push(format_args!("001"))?,
            Controller => {
                for device in (1..=127).filter_map(xhci::usb_device) {
                    push(format_args!("{:03}", device.address))?;
                }
            }
            Pci | Bus(_) => pci::inventory(|ds| {
                let mut seen = [false; 256];
                for d in ds {
                    if dir == Pci && !seen[d.bus as usize] {
                        seen[d.bus as usize] = true;
                        push(format_args!("{:02x}", d.bus))?;
                    } else if dir == Bus(d.bus) {
                        push(format_args!("{:02x}.{}", d.device, d.function))?;
                    }
                }
                Ok::<(), i32>(())
            })?,
            _ => return Err(-20),
        }
        Ok(names)
    })())
}
