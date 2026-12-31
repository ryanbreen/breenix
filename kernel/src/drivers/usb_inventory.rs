//! USB 2.0 §§9.4.3 and 9.6.1–9.6.7. Only the xHCI worker talks to EP0.
//! Readers hold immutable wire bytes independent of DMA and pipe state.
use super::usb_config::{self, Path};
use alloc::{collections::TryReserveError, string::String, vec::Vec};
use core::fmt::{self, Write};

pub struct UsbDevice {
    pub address: u8,
    pub path: Path,
    /// The address of the hub that it is behind, and 0 at a root port.
    pub parent: u8,
    pub speed: u64,
    /// The ports of a hub.
    pub ports: u8,
    pub raw: Vec<u8>,
    pub strings: [String; 3],
    /// The configuration that is set, and 0 without one.
    pub active: u8,
    /// The interfaces that the kernel drives, and by what.
    pub drivers: Vec<(u8, &'static str)>,
}

/// USB 2.0 table 9-16. Do not let a device insert records in the listing. None for one that is
/// not a string.
pub fn decode(bytes: &[u8]) -> Result<Option<String>, TryReserveError> {
    if bytes.len() < 2 || bytes.len() % 2 != 0 || bytes[0] as usize != bytes.len() || bytes[1] != 3
    {
        return Ok(None);
    }
    let mut s = String::new();
    s.try_reserve(bytes.len() * 2)?;
    let units = bytes[2..]
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]));
    for ch in char::decode_utf16(units) {
        let c = ch.unwrap_or(char::REPLACEMENT_CHARACTER);
        s.push(if c.is_control() { '?' } else { c });
    }
    Ok(Some(s))
}

impl UsbDevice {
    pub fn new(address: u8, path: Path, parent: u8, speed: u64) -> Self {
        Self {
            address,
            path,
            parent,
            speed,
            ports: 0,
            raw: Vec::new(),
            strings: Default::default(),
            active: 0,
            drivers: Vec::new(),
        }
    }

    /// The configuration that is set, with all that belongs to it. Empty without one.
    pub fn configuration(&self) -> &[u8] {
        usb_config::configuration(&self.raw, self.active).filter(|_| self.active != 0).unwrap_or(&[])
    }

    /// What in the kernel drives the interface.
    pub fn driver(&self, interface: u8) -> Option<&'static str> {
        self.drivers.iter().find(|(number, _)| *number == interface).map(|(_, driver)| *driver)
    }

    /// kdoc driver-api/usb/usb, /proc/bus/usb/devices. Breenix has one
    /// controller, and no synthetic root hub.
    pub fn describe(&self, out: &mut impl Write, count: usize) -> fmt::Result {
        let d = self.raw.get(..18).ok_or(fmt::Error)?;
        let speed = self.speed / 1_000_000;
        write!(
            out,
            "T:  Bus=01 Lev={:02} Prnt={:02} Port={:02} Cnt={count:02} Dev#={:3} Spd=",
            self.path.ports().len(),
            self.parent,
            self.path.port().saturating_sub(1),
            self.address
        )?;
        if self.speed == 1_500_000 {
            write!(out, "1.5")?;
        } else {
            write!(out, "{speed}")?;
        }
        writeln!(out, " MxCh={:2}", self.ports)?;
        writeln!(
            out,
            "D:  Ver={:2x}.{:02x} Cls={:02x} Sub={:02x} Prot={:02x} MxPS={:2} #Cfgs={:3}",
            d[3], d[2], d[4], d[5], d[6], d[7], d[17]
        )?;
        writeln!(
            out,
            "P:  Vendor={:02x}{:02x} ProdID={:02x}{:02x} Rev={:2x}.{:02x}",
            d[9], d[8], d[11], d[10], d[13], d[12]
        )?;
        for (key, value) in ["Manufacturer", "Product", "SerialNumber"]
            .iter()
            .zip(&self.strings)
        {
            if !value.is_empty() {
                writeln!(out, "S:  {key}={value}")?;
            }
        }
        let mut bytes = &self.raw[18..];
        let mut active = false;
        while !bytes.is_empty() {
            let len = bytes[0] as usize;
            if len < 2 || len > bytes.len() {
                return Err(fmt::Error);
            }
            let (item, tail) = bytes.split_at(len);
            bytes = tail;
            match item[1] {
                2 if len >= 9 => {
                    active = self.active != 0 && item[5] == self.active;
                    let marker = if active { '*' } else { ' ' };
                    // USB 2.0 table 9-10, USB 3.2 table 9-21 (8 mA units at SuperSpeed).
                    let ma = u16::from(item[8]) * if speed >= 5000 { 8 } else { 2 };
                    writeln!(
                        out,
                        "C:{marker} #Ifs={:2} Cfg#={:2} Atr={:02x} MxPwr={ma:3}mA",
                        item[4], item[5], item[7]
                    )?;
                }
                4 if len >= 9 => {
                    let n = item[2];
                    let driver = self.driver(n).filter(|_| active && item[3] == 0).unwrap_or("(none)");
                    writeln!(out, "I:  If#={n:2} Alt={:2} #EPs={:2} Cls={:02x} Sub={:02x} Prot={:02x} Driver={driver}", item[3],item[4],item[5],item[6],item[7])?;
                }
                5 if len >= 7 => {
                    let dir = if item[2] & 128 != 0 { 'I' } else { 'O' };
                    let attr = item[3] & 3;
                    let kind = ["Ctrl", "Isoc", "Bulk", "Int."][attr as usize];
                    let packet = u16::from_le_bytes([item[4], item[5]]) & 0x7ff;
                    let interval = item[6];
                    let us = if attr == 1 || (attr == 3 && speed >= 480) {
                        let period = if (1..=16).contains(&interval) {
                            1u32 << (interval - 1)
                        } else {
                            0
                        };
                        period * if speed >= 480 { 125 } else { 1000 }
                    } else {
                        u32::from(interval) * 1000
                    };
                    write!(
                        out,
                        "E:  Ad={:02x}({dir}) Atr={:02x}({kind}) MxPS={packet:4} Ivl=",
                        item[2], item[3]
                    )?;
                    if us % 1000 == 0 {
                        writeln!(out, "{}ms", us / 1000)?;
                    } else {
                        writeln!(out, "{us}us")?;
                    }
                }
                _ => {}
            }
        }
        writeln!(out)
    }
}
