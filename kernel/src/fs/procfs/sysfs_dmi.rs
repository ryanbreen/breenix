//! What the firmware says of the machine: `/sys/class/dmi/id`, which leads to
//! `/sys/devices/virtual/dmi/id`.
//!
//! Sources: DMTF DSP0134, the System Management BIOS reference specification, 6.1 (a structure and
//! its strings), 7.1 (BIOS), 7.2 (system), 7.3 (baseboard), and 7.4 (chassis); and black-box reads of
//! a Linux guest for the names, the modes, and how each value is written. Root alone reads the serial
//! numbers and the UUID. A field that the firmware does not have has no file, and without any table
//! there is no such directory.
use super::{render, Facts, EISDIR, ENOENT, ENOMEM, ENOTDIR};
use alloc::{boxed::Box, string::String};
use core::fmt::{self, Write};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dmi {
    /// `/sys/class/dmi`, and its link
    Class,
    Link,
    /// `/sys/devices/virtual/dmi`, and `id` in it
    Home,
    Id,
    File(u8),
    Subsystem,
}

/// How a field is written in its structure, and at which offset.
#[derive(Clone, Copy)]
enum Form {
    /// The number of one of the structure's strings
    Text(usize),
    /// Two bytes: a major and a minor number, which are both 0xff if there are none
    Release(usize),
    /// Bits 0 to 6 of a byte
    Number(usize),
    Uuid(usize),
}
use Form::{Number, Release, Text, Uuid};

/// Each file, the type of the structure, and the field. The third says that it is root's.
const FILES: [(&str, u8, Form, bool); 23] = [
    ("bios_vendor", 0, Text(4), false),
    ("bios_version", 0, Text(5), false),
    ("bios_date", 0, Text(8), false),
    ("bios_release", 0, Release(0x14), false),
    ("ec_firmware_release", 0, Release(0x16), false),
    ("sys_vendor", 1, Text(4), false),
    ("product_name", 1, Text(5), false),
    ("product_version", 1, Text(6), false),
    ("product_serial", 1, Text(7), true),
    ("product_uuid", 1, Uuid(8), true),
    ("product_sku", 1, Text(0x19), false),
    ("product_family", 1, Text(0x1a), false),
    ("board_vendor", 2, Text(4), false),
    ("board_name", 2, Text(5), false),
    ("board_version", 2, Text(6), false),
    ("board_serial", 2, Text(7), true),
    ("board_asset_tag", 2, Text(8), false),
    ("chassis_vendor", 3, Text(4), false),
    ("chassis_type", 3, Number(5), false),
    ("chassis_version", 3, Text(6), false),
    ("chassis_serial", 3, Text(7), true),
    ("chassis_asset_tag", 3, Text(8), false),
    ("modalias", 0, Text(0), false),
];

/// The parts of `modalias`: a mark, and a file.
const ALIAS: [(&str, &str); 15] = [
    ("bvn", "bios_vendor"),
    ("bvr", "bios_version"),
    ("bd", "bios_date"),
    ("br", "bios_release"),
    ("efr", "ec_firmware_release"),
    ("svn", "sys_vendor"),
    ("pn", "product_name"),
    ("pvr", "product_version"),
    ("rvn", "board_vendor"),
    ("rn", "board_name"),
    ("rvr", "board_version"),
    ("cvn", "chassis_vendor"),
    ("ct", "chassis_type"),
    ("cvr", "chassis_version"),
    ("sku", "product_sku"),
];

/// The structures that the firmware made, one after the other.
pub struct Table(Box<[u8]>);

/// Takes what the firmware means, without the spaces at its end, and without what is not printable.
struct Plain<'a> {
    out: &'a mut dyn Write,
    /// As in `modalias`: no spaces and no colons
    joined: bool,
}

impl Write for Plain<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        text.chars()
            .filter(|c| c.is_ascii_graphic() && !(self.joined && *c == ':') || *c == ' ' && !self.joined)
            .try_for_each(|c| self.out.write_char(c))
    }
}

impl Table {
    /// The structures in `bytes`, if they begin with a whole one.
    pub fn new(bytes: Box<[u8]>) -> Option<Self> {
        let table = Self(bytes);
        let any = table.structures().next().is_some();
        any.then_some(table)
    }

    /// Each structure: its formatted area, and its strings.
    fn structures(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        let mut rest = &self.0[..];
        core::iter::from_fn(move || {
            let length = usize::from(*rest.get(1)?);
            if length < 4 || rest[0] == 127 {
                return None;
            }
            let (own, tail) = rest.split_at_checked(length)?;
            let end = tail.windows(2).position(|two| two == [0, 0])?;
            rest = &tail[end + 2..];
            Some((own, &tail[..end]))
        })
    }

    /// Writes the field, or nothing if the firmware does not have it.
    fn write(&self, file: u8, out: &mut dyn Write) -> Option<fmt::Result> {
        let (_, kind, form, _) = *FILES.get(usize::from(file))?;
        if file as usize == FILES.len() - 1 {
            return Some(self.alias(out));
        }
        let (own, strings) = self.structures().find(|(own, _)| own[0] == kind)?;
        Some(match form {
            Text(at) => match *own.get(at)? {
                // The firmware says that it does not say.
                0 => Ok(()),
                number => {
                    let text = strings.split(|&byte| byte == 0).nth(usize::from(number) - 1)?;
                    write!(out, "{}", core::str::from_utf8(text).unwrap_or("").trim_end())
                }
            },
            Release(at) => match *own.get(at..at + 2)? {
                [0xff, 0xff] => return None,
                [major, minor] => write!(out, "{major}.{minor}"),
                _ => return None,
            },
            Number(at) => write!(out, "{}", own.get(at)? & 0x7f),
            Uuid(at) => {
                let id = own.get(at..at + 16)?;
                if id.iter().all(|&byte| byte == id[0]) && (id[0] == 0 || id[0] == 0xff) {
                    return None;
                }
                // The first three fields have their low bytes first.
                let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
                order.iter().enumerate().try_for_each(|(nth, &from)| {
                    let mark = if [4, 6, 8, 10].contains(&nth) { "-" } else { "" };
                    write!(out, "{mark}{:02x}", id[from])
                })
            }
        })
    }

    fn alias(&self, out: &mut dyn Write) -> fmt::Result {
        out.write_str("dmi:")?;
        for (mark, name) in ALIAS {
            let file = FILES.iter().position(|(own, ..)| *own == name).unwrap_or(0) as u8;
            if self.has(file) {
                out.write_str(mark)?;
                self.write(file, &mut Plain { out, joined: true }).unwrap_or(Ok(()))?;
                out.write_char(':')?;
            }
        }
        Ok(())
    }

    fn has(&self, file: u8) -> bool {
        struct Nothing;
        impl Write for Nothing {
            fn write_str(&mut self, _: &str) -> fmt::Result {
                Ok(())
            }
        }
        self.write(file, &mut Nothing).is_some()
    }
}

impl Dmi {
    pub fn directory(self) -> bool {
        matches!(self, Self::Class | Self::Home | Self::Id)
    }

    pub fn link(self) -> bool {
        matches!(self, Self::Link | Self::Subsystem)
    }

    /// Whether only root may read it.
    pub fn private(self) -> bool {
        matches!(self, Self::File(file) if FILES[usize::from(file)].3)
    }

    pub fn inode(self) -> u64 {
        match self {
            Self::Class => 0x900,
            Self::Link => 0x901,
            Self::Home => 0x902,
            Self::Id => 0x903,
            Self::Subsystem => 0x904,
            Self::File(file) => 0x910 + u64::from(file),
        }
    }

    pub fn child(self, name: &str, facts: &dyn Facts) -> Option<Self> {
        match self {
            Self::Class => (name == "id").then_some(Self::Link),
            Self::Home => (name == "id").then_some(Self::Id),
            Self::Id if name == "subsystem" => Some(Self::Subsystem),
            Self::Id => {
                let file = FILES.iter().position(|(own, ..)| *own == name)? as u8;
                facts.dmi()?.has(file).then_some(Self::File(file))
            }
            _ => None,
        }
    }

    pub fn list(
        self, facts: &dyn Facts, push: &mut dyn FnMut(fmt::Arguments<'_>) -> Result<(), i32>,
    ) -> Result<(), i32> {
        match self {
            Self::Class | Self::Home => push(format_args!("id")),
            Self::Id => {
                push(format_args!("subsystem"))?;
                let table = facts.dmi().ok_or(ENOENT)?;
                let mut files = FILES.iter().enumerate().filter(|(at, _)| table.has(*at as u8));
                files.try_for_each(|(_, (name, ..))| push(format_args!("{name}")))
            }
            _ => Err(ENOTDIR),
        }
    }

    /// Where a link leads, from the directory it is in.
    pub fn target(self) -> Result<String, i32> {
        match self {
            Self::Link => render(format_args!("../../devices/virtual/dmi/id")),
            Self::Subsystem => render(format_args!("../../../../class/dmi")),
            _ => Err(ENOENT),
        }
    }

    pub fn read(self, facts: &dyn Facts, out: &mut dyn Write) -> Result<(), i32> {
        let Self::File(file) = self else { return Err(EISDIR) };
        let table = facts.dmi().ok_or(ENOENT)?;
        let written = table.write(file, &mut Plain { out, joined: false }).ok_or(ENOENT)?;
        written.and_then(|()| out.write_char('\n')).map_err(|_| ENOMEM)
    }
}
