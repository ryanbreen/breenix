//! What a USB device says of its interfaces and endpoints, and where it is plugged in.
//!
//! Source authority: USB 2.0, 4.1.1 (the tiers), 5.7.3 and 5.8.3 (the sizes of packets),
//! and 9.6.3 to 9.6.6 (the descriptors); xHCI 1.2, 7.6.9 (packets of 1,024 bytes at
//! SuperSpeed) and 6.2.2 (the route string). Pure: `tests/usb_programs.rs` runs it. A device can say
//! anything, so what makes no sense is left out here, once for all who ask.

use alloc::collections::TryReserveError;
use alloc::vec::Vec;
use core::fmt;

pub const SMART_CARDS: u8 = 0x0b;
pub const HUB: u8 = 9;

/// The root port that a device is behind, and the port of each hub on the way to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Path {
    ports: [u8; Self::MOST],
}

impl Path {
    /// The root hub's port, and those of five hubs (USB 2.0, 4.1.1).
    const MOST: usize = 6;

    pub const fn root(port: u8) -> Self {
        Self { ports: [port, 0, 0, 0, 0, 0] }
    }

    /// The place behind `port` of the hub that is here. None when it is too deep.
    pub fn under(self, port: u8) -> Option<Self> {
        let depth = self.ports().len();
        let mut path = self;
        *path.ports.get_mut(depth)? = port;
        Some(path).filter(|_| port != 0)
    }

    pub fn ports(&self) -> &[u8] {
        let end = self.ports.iter().position(|port| *port == 0).unwrap_or(Self::MOST);
        &self.ports[..end]
    }

    /// The port of the hub, or of the controller, that it is plugged into.
    pub fn port(&self) -> u8 {
        self.ports().last().copied().unwrap_or(0)
    }

    pub fn is_root(&self) -> bool {
        self.ports().len() == 1
    }

    /// Whether it is behind the hub at `hub`, however far.
    pub fn is_behind(&self, hub: &Self) -> bool {
        self.ports().len() > hub.ports().len() && self.ports().starts_with(hub.ports())
    }

    /// xHCI's route string: four bits for each hub, the first one's lowest.
    pub fn route(&self) -> u32 {
        let hubs = self.ports().iter().skip(1);
        hubs.enumerate().fold(0, |route, (tier, port)| route | u32::from((*port).min(15)) << (tier * 4))
    }
}

/// `2.1.4`, as `devpath` in sysfs has it.
impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (tier, port) in self.ports().iter().enumerate() {
            write!(f, "{}{port}", if tier == 0 { "" } else { "." })?;
        }
        Ok(())
    }
}

/// The descriptors in `bytes`, until one that does not fit.
pub fn descriptors(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = bytes;
    core::iter::from_fn(move || {
        let length = usize::from(*rest.first()?);
        let (own, next) = rest.split_at_checked(length).filter(|_| length >= 2)?;
        rest = next;
        Some(own)
    })
}

/// The configuration of `value` in a device's descriptors, with all that belongs to it.
pub fn configuration(raw: &[u8], value: u8) -> Option<&[u8]> {
    let mut rest = raw.get(18..)?;
    while let Some(head) = rest.get(..9).filter(|head| head[0] == 9 && head[1] == 2) {
        let total = usize::from(u16::from_le_bytes([head[2], head[3]]));
        let (own, next) = rest.split_at_checked(total).filter(|_| total >= 9)?;
        if head[5] == value {
            return Some(own);
        }
        rest = next;
    }
    None
}

/// The interfaces of a configuration, as they are after it was set: each one's first
/// setting, which has the number 0. A number that comes twice is the first one's.
pub fn interfaces(config: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut seen = [0u64; 4];
    descriptors(config).filter(move |d| {
        let (word, bit) = (usize::from(d.get(2).map_or(0, |n| n / 64)), d.get(2).map_or(0, |n| 1u64 << (n % 64)));
        let first = d[1] == 4 && d.len() >= 9 && d[3] == 0 && seen[word] & bit == 0;
        if first {
            seen[word] |= bit;
        }
        first
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bulk,
    Interrupt,
}

/// An endpoint that a program can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub interface: u8,
    /// Its number, and 0x80 if data comes from the device.
    pub address: u8,
    pub kind: Kind,
    /// The bytes of its longest packet.
    pub packet: u16,
    /// The packets beyond the first in one microframe.
    pub extra: u8,
    pub interval: u8,
}

impl Endpoint {
    pub fn is_in(&self) -> bool {
        self.address & 0x80 != 0
    }

    /// The endpoint's place in xHCI's contexts (4.5.1).
    pub fn dci(&self) -> u8 {
        (self.address & 15) * 2 + u8::from(self.is_in())
    }
}

/// The longest packet of an endpoint of `kind` in a device of `speed` bits a second. 0
/// when a device of that speed has none.
fn longest(kind: Kind, speed: u64) -> u16 {
    match (kind, speed) {
        (Kind::Bulk, ..2_000_000) => 0,
        (Kind::Bulk, ..13_000_000) => 64,
        (Kind::Bulk, ..500_000_000) => 512,
        (Kind::Interrupt, ..2_000_000) => 8,
        (Kind::Interrupt, ..13_000_000) => 64,
        _ => 1024,
    }
}

/// The bulk and interrupt endpoints of `interfaces`, in a device of `speed` bits a second.
/// An address belongs to the first interface that names it. One whose descriptor breaks
/// the rules is left out, and so are isochronous ones.
pub fn endpoints(config: &[u8], speed: u64) -> Result<Vec<Endpoint>, TryReserveError> {
    let mut found: Vec<Endpoint> = Vec::new();
    let mut seen = [0u64; 4];
    let mut current = None;
    for d in descriptors(config) {
        match d {
            [_, 4, number, setting, _, _, _, _, _, ..] => {
                let (word, bit) = (usize::from(number / 64), 1u64 << (number % 64));
                current = (*setting == 0 && seen[word] & bit == 0).then_some(*number);
                if *setting == 0 {
                    seen[word] |= bit;
                }
            }
            [_, 5, address, attributes, low, high, interval, ..] => {
                let Some(interface) = current else { continue };
                let kind = match attributes & 3 {
                    2 => Kind::Bulk,
                    3 => Kind::Interrupt,
                    _ => continue,
                };
                let size = u16::from_le_bytes([*low, *high]);
                let endpoint = Endpoint {
                    interface,
                    address: address & 0x8f,
                    kind,
                    packet: size & 0x7ff,
                    extra: if speed == 480_000_000 && kind == Kind::Interrupt { (size >> 11 & 3) as u8 } else { 0 },
                    interval: *interval,
                };
                let usable = endpoint.address & 15 != 0
                    && (1..=longest(kind, speed)).contains(&endpoint.packet)
                    && endpoint.extra < 3
                    && (kind == Kind::Bulk || endpoint.interval != 0)
                    && found.iter().all(|other| other.address != endpoint.address);
                if usable {
                    found.try_reserve(1)?;
                    found.push(endpoint);
                }
            }
            _ => {}
        }
    }
    Ok(found)
}
