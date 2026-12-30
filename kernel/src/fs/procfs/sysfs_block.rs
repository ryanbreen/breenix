//! The block devices in sysfs. Each disk is a directory in
//! `/sys/devices/block` with its partitions below it, and `/sys/class/block`
//! (every device), `/sys/block` (whole disks), and `/sys/dev/block` (every
//! device, by its number) link to them.
//!
//! Sources (interface facts): the kernel's published ABI documents
//! sysfs-block (`stat`, `size`, `start`, `ro`, `partition`), sysfs-dev (`dev`
//! and `/sys/dev/block/MAJOR:MINOR`), and sysfs-block's `queue` files; its
//! block/stat document (the 17 counts); and its sysfs-rules document (links to
//! one tree of devices, a partition inside its disk, `subsystem`). The `loop`
//! directory of an attached loop device has the values of losetup(8)'s list,
//! which any user can read there, while the ioctls are root's.
//!
//! A disk says only what its driver is told (`block::topology`): there is no
//! `rotational` file, and `device` is there for a disk that gives its names.
//! `alignment_offset` counts to the next physical block, as on Linux 7.0 for
//! partitions of a disk with larger ones.
use super::{number, render, Facts, EISDIR, ENOENT, ENOMEM, ENOTDIR};
use alloc::vec::Vec;
use core::fmt::{self, Write};

/// A device number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Number {
    pub major: u32,
    pub minor: u32,
}

impl fmt::Display for Number {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}:{}", self.major, self.minor)
    }
}

/// One disk or partition, as the kernel has it now. A disk comes before its
/// partitions.
pub struct Device<'a> {
    pub name: &'a str,
    pub number: Number,
    /// The disk's own number, and for a partition its number in the table.
    pub disk: Number,
    pub partition: Option<u8>,
    /// Where it starts and what it holds, in units of 512 bytes.
    pub start: u64,
    pub size: u64,
    pub read_only: bool,
    /// The bytes in one of its sectors.
    pub sector: u64,
    pub read_ahead_kb: u64,
    /// The bytes of a physical block, the least and the best request, and what is
    /// missing from the device's start to the next physical block.
    pub physical: u32,
    pub least: u32,
    pub best: u32,
    pub misalignment: u32,
    /// The most bytes of one request.
    pub most: u64,
    /// The vendor, and the model of a disk that gives its own. Each can be empty.
    pub names: Option<(&'a str, &'a str)>,
    /// Its counts, when it is one that has them.
    pub stat: Option<[u64; 17]>,
    pub attached: Option<Attached<'a>>,
}

/// The file of a loop device.
pub struct Attached<'a> {
    /// Asks for the name of the file as it is now, so only for one that reads it.
    pub file: &'a dyn Fn() -> Result<Vec<u8>, i32>,
    pub offset: u64,
    pub size_limit: u64,
    pub autoclear: bool,
    pub scan: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum File {
    Dev,
    Size,
    Ro,
    Stat,
    Start,
    Partition,
    AlignmentOffset,
}

const FILES: [(&str, File); 7] = [
    ("dev", File::Dev),
    ("size", File::Size),
    ("ro", File::Ro),
    ("stat", File::Stat),
    ("start", File::Start),
    ("partition", File::Partition),
    ("alignment_offset", File::AlignmentOffset),
];

impl File {
    fn of(self, device: &Device<'_>) -> bool {
        match self {
            Self::Dev | Self::Size | Self::Ro | Self::AlignmentOffset => true,
            Self::Stat => device.stat.is_some(),
            Self::Start | Self::Partition => device.partition.is_some(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueFile {
    LogicalBlockSize,
    ReadAheadKb,
    PhysicalBlockSize,
    MinimumIoSize,
    OptimalIoSize,
    MaxSectorsKb,
    /// The same: nothing makes the requests smaller than the driver's.
    MaxHwSectorsKb,
}

const QUEUE_FILES: [(&str, QueueFile); 7] = [
    ("logical_block_size", QueueFile::LogicalBlockSize),
    ("read_ahead_kb", QueueFile::ReadAheadKb),
    ("physical_block_size", QueueFile::PhysicalBlockSize),
    ("minimum_io_size", QueueFile::MinimumIoSize),
    ("optimal_io_size", QueueFile::OptimalIoSize),
    ("max_sectors_kb", QueueFile::MaxSectorsKb),
    ("max_hw_sectors_kb", QueueFile::MaxHwSectorsKb),
];

/// What a disk calls itself, in its `device` directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameFile {
    Model,
    Vendor,
}

const NAME_FILES: [(&str, NameFile); 2] = [("model", NameFile::Model), ("vendor", NameFile::Vendor)];

impl NameFile {
    /// The name, unless the disk does not give it.
    fn of<'a>(self, device: &Device<'a>) -> Option<&'a str> {
        let (vendor, model) = device.names?;
        Some(if self == Self::Model { model } else { vendor }).filter(|name| !name.is_empty())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoopFile {
    BackingFile,
    Offset,
    SizeLimit,
    Autoclear,
    Partscan,
    /// Always 0: `loop_abi` refuses it.
    Dio,
}

const LOOP_FILES: [(&str, LoopFile); 6] = [
    ("backing_file", LoopFile::BackingFile),
    ("offset", LoopFile::Offset),
    ("sizelimit", LoopFile::SizeLimit),
    ("autoclear", LoopFile::Autoclear),
    ("partscan", LoopFile::Partscan),
    ("dio", LoopFile::Dio),
];

/// A directory of links to devices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Index {
    /// `/sys/class/block`
    Class,
    /// `/sys/block`
    Disks,
    /// `/sys/dev/block`
    Numbers,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Storage {
    /// `/sys/devices/block`
    Home,
    /// `/sys/dev`
    Dev,
    Index(Index),
    Link(Index, Number),
    Device(Number),
    File(Number, File),
    Subsystem(Number),
    Queue(Number),
    QueueFile(Number, QueueFile),
    Names(Number),
    NameFile(Number, NameFile),
    Loop(Number),
    LoopFile(Number, LoopFile),
}

impl Attached<'_> {
    fn read(&self, file: LoopFile, out: &mut dyn Write) -> Result<(), i32> {
        let written = match file {
            LoopFile::BackingFile => (self.file)()?.utf8_chunks().try_for_each(|chunk| {
                out.write_str(chunk.valid())?;
                // A name need not be UTF-8, and a text of sysfs is.
                if chunk.invalid().is_empty() { Ok(()) } else { out.write_char('\u{fffd}') }
            }).and_then(|()| out.write_char('\n')),
            LoopFile::Offset => writeln!(out, "{}", self.offset),
            LoopFile::SizeLimit => writeln!(out, "{}", self.size_limit),
            LoopFile::Autoclear => writeln!(out, "{}", u8::from(self.autoclear)),
            LoopFile::Partscan => writeln!(out, "{}", u8::from(self.scan)),
            LoopFile::Dio => writeln!(out, "0"),
        };
        written.map_err(|_| ENOMEM)
    }
}

/// Whether a device is a disk that gives a name.
fn has_names(device: &Device<'_>) -> bool {
    device.partition.is_none() && NAME_FILES.iter().any(|(_, file)| file.of(device).is_some())
}

/// What `take` makes of the first device that `pick` accepts.
fn find<T>(
    facts: &dyn Facts,
    pick: impl Fn(&Device<'_>) -> bool,
    take: impl Fn(&Device<'_>) -> T,
) -> Result<T, i32> {
    let mut found = None;
    facts.block_devices(&mut |device| {
        if found.is_none() && pick(device) {
            found = Some(take(device));
        }
    })?;
    found.ok_or(ENOENT)
}

impl Index {
    fn has(self, device: &Device<'_>) -> bool {
        self != Self::Disks || device.partition.is_none()
    }

    /// The way from this directory to `/sys`.
    fn up(self) -> &'static str {
        match self {
            Self::Disks => "..",
            Self::Class | Self::Numbers => "../..",
        }
    }
}

impl Storage {
    pub fn directory(self) -> bool {
        matches!(self, Self::Home | Self::Dev | Self::Index(_) | Self::Device(_) | Self::Queue(_) | Self::Names(_) | Self::Loop(_))
    }

    pub fn link(self) -> bool {
        matches!(self, Self::Link(..) | Self::Subsystem(_))
    }

    /// Inode numbers above every other one in sysfs.
    pub fn inode(self) -> u64 {
        // A minor number has 20 bits (makedev(3) and stat(2)'s st_rdev).
        let of = |number: Number, slot: u64| {
            (1 << 40) + (u64::from(number.major) << 20 | u64::from(number.minor)) * 32 + slot
        };
        match self {
            Self::Home => 0x500,
            Self::Dev => 0x501,
            Self::Index(index) => 0x502 + index as u64,
            Self::Device(number) => of(number, 0),
            Self::File(number, file) => of(number, 1 + file as u64),
            Self::LoopFile(number, file) => of(number, 8 + file as u64),
            Self::Loop(number) => of(number, 15),
            Self::Queue(number) => of(number, 16),
            Self::QueueFile(number, file) => of(number, 17 + file as u64),
            Self::Subsystem(number) => of(number, 24),
            Self::Link(index, number) => of(number, 25 + index as u64),
            Self::Names(number) => of(number, 28),
            Self::NameFile(number, file) => of(number, 29 + file as u64),
        }
    }

    pub fn child(self, name: &str, facts: &dyn Facts) -> Option<Self> {
        let numbered = |pick: &dyn Fn(&Device<'_>) -> bool| find(facts, pick, |device| device.number).ok();
        match self {
            Self::Home => numbered(&|d| d.partition.is_none() && d.name == name).map(Self::Device),
            Self::Dev => (name == "block").then_some(Self::Index(Index::Numbers)),
            Self::Index(Index::Numbers) => {
                let (major, minor) = name.split_once(':')?;
                let part = |text| u32::try_from(number(text)?).ok();
                let wanted = Number { major: part(major)?, minor: part(minor)? };
                numbered(&|d| d.number == wanted).map(|number| Self::Link(Index::Numbers, number))
            }
            Self::Index(index) => {
                numbered(&|d| index.has(d) && d.name == name).map(|number| Self::Link(index, number))
            }
            Self::Device(this) => {
                if name == "subsystem" {
                    return Some(Self::Subsystem(this));
                }
                if let Some(&(_, file)) = FILES.iter().find(|(n, _)| *n == name) {
                    return numbered(&|d| d.number == this && file.of(d)).map(|this| Self::File(this, file));
                }
                if name == "queue" {
                    return numbered(&|d| d.number == this && d.partition.is_none()).map(Self::Queue);
                }
                if name == "device" {
                    return numbered(&|d| d.number == this && has_names(d)).map(Self::Names);
                }
                if name == "loop" {
                    return numbered(&|d| d.number == this && d.attached.is_some()).map(Self::Loop);
                }
                numbered(&|d| d.partition.is_some() && d.disk == this && d.name == name).map(Self::Device)
            }
            Self::Queue(this) => {
                QUEUE_FILES.iter().find(|(n, _)| *n == name).map(|&(_, file)| Self::QueueFile(this, file))
            }
            Self::Names(this) => {
                let &(_, file) = NAME_FILES.iter().find(|(n, _)| *n == name)?;
                numbered(&|d| d.number == this && file.of(d).is_some()).map(|this| Self::NameFile(this, file))
            }
            Self::Loop(this) => {
                LOOP_FILES.iter().find(|(n, _)| *n == name).map(|&(_, file)| Self::LoopFile(this, file))
            }
            _ => None,
        }
    }

    pub fn list(
        self,
        facts: &dyn Facts,
        push: &mut dyn FnMut(fmt::Arguments<'_>) -> Result<(), i32>,
    ) -> Result<(), i32> {
        let mut result = Ok(());
        let mut add = |args: fmt::Arguments<'_>| {
            if result.is_ok() {
                result = push(args);
            }
        };
        match self {
            Self::Dev => add(format_args!("block")),
            Self::Home => facts.block_devices(&mut |d| {
                if d.partition.is_none() {
                    add(format_args!("{}", d.name));
                }
            })?,
            Self::Index(index) => facts.block_devices(&mut |d| match index {
                Index::Numbers => add(format_args!("{}", d.number)),
                _ if index.has(d) => add(format_args!("{}", d.name)),
                _ => {}
            })?,
            Self::Device(this) => {
                facts.block_devices(&mut |d| {
                    if d.number == this {
                        for (name, file) in FILES {
                            if file.of(d) {
                                add(format_args!("{name}"));
                            }
                        }
                        if d.partition.is_none() {
                            add(format_args!("queue"));
                        }
                        if has_names(d) {
                            add(format_args!("device"));
                        }
                        if d.attached.is_some() {
                            add(format_args!("loop"));
                        }
                    } else if d.disk == this {
                        add(format_args!("{}", d.name));
                    }
                })?;
                add(format_args!("subsystem"));
            }
            Self::Queue(_) => QUEUE_FILES.iter().for_each(|(name, _)| add(format_args!("{name}"))),
            Self::Names(this) => facts.block_devices(&mut |d| {
                for (name, file) in NAME_FILES {
                    if d.number == this && file.of(d).is_some() {
                        add(format_args!("{name}"));
                    }
                }
            })?,
            Self::Loop(_) => LOOP_FILES.iter().for_each(|(name, _)| add(format_args!("{name}"))),
            _ => return Err(ENOTDIR),
        }
        result
    }

    /// Where a link leads, from the directory it is in.
    pub fn target(self, facts: &dyn Facts) -> Result<alloc::string::String, i32> {
        match self {
            Self::Link(index, wanted) => {
                let (disk, partition) = find(facts, |d| d.number == wanted, |d| (d.disk, d.partition.is_some()))?;
                let name = |wanted: Number| find(facts, |d| d.number == wanted, |d| render(format_args!("{}", d.name)))?;
                let (up, disk) = (index.up(), name(disk)?);
                if partition {
                    render(format_args!("{up}/devices/block/{disk}/{}", name(wanted)?))
                } else {
                    render(format_args!("{up}/devices/block/{disk}"))
                }
            }
            Self::Subsystem(this) => {
                let partition = find(facts, |d| d.number == this, |d| d.partition.is_some())?;
                render(format_args!("../../../{}class/block", if partition { "../" } else { "" }))
            }
            _ => Err(ENOENT),
        }
    }

    pub fn read(self, facts: &dyn Facts, out: &mut dyn Write) -> Result<(), i32> {
        if let Self::LoopFile(this, file) = self {
            let mut written = Err(ENOENT);
            facts.block_devices(&mut |device| {
                if let Some(attached) = device.attached.as_ref().filter(|_| device.number == this) {
                    written = attached.read(file, out);
                }
            })?;
            return written;
        }
        let (this, write): (Number, &dyn Fn(&Device<'_>, &mut dyn Write) -> fmt::Result) = match self {
            Self::File(this, file) => (this, &move |d, out| match file {
                File::Dev => writeln!(out, "{}", d.number),
                File::Size => writeln!(out, "{}", d.size),
                File::Ro => writeln!(out, "{}", u8::from(d.read_only)),
                File::Start => writeln!(out, "{}", d.start),
                File::Partition => writeln!(out, "{}", d.partition.unwrap_or(0)),
                File::AlignmentOffset => writeln!(out, "{}", d.misalignment),
                File::Stat => {
                    for count in d.stat.iter().flatten() {
                        write!(out, "{count:>8} ")?;
                    }
                    out.write_char('\n')
                }
            }),
            Self::QueueFile(this, file) => (this, &move |d, out| match file {
                QueueFile::LogicalBlockSize => writeln!(out, "{}", d.sector),
                QueueFile::ReadAheadKb => writeln!(out, "{}", d.read_ahead_kb),
                QueueFile::PhysicalBlockSize => writeln!(out, "{}", d.physical),
                QueueFile::MinimumIoSize => writeln!(out, "{}", d.least),
                QueueFile::OptimalIoSize => writeln!(out, "{}", d.best),
                QueueFile::MaxSectorsKb | QueueFile::MaxHwSectorsKb => writeln!(out, "{}", d.most / 1024),
            }),
            Self::NameFile(this, file) => (this, &move |d, out| writeln!(out, "{}", file.of(d).unwrap_or(""))),
            _ => return Err(EISDIR),
        };
        let mut written = Err(ENOENT);
        facts.block_devices(&mut |device| {
            if device.number == this {
                written = write(device, out).map_err(|_| ENOMEM);
            }
        })?;
        written
    }
}
