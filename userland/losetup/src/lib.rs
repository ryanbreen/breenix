//! losetup(8): set up, list, change, and detach loop devices.
//!
//! A loop device shows a file as a block device (loop(4)). sysfs gives the
//! values of a device under `/sys/block/loopN`, and the device itself gives
//! the rest to a user who may open it. The layout and the messages are
//! util-linux 2.41.5's, observed as a black box.
#![forbid(unsafe_code)]
use bu_intarg::Bad;
use bu_opt::{Arg::*, Spec};
use bu_sys::loopdev::{self, Setup, Status};
use bu_table::{Column, Format, Table};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "losetup";

const BACK_MAJ: Column = Column { least: 6, ..Column::text("BACK-MAJ") };
const DEVICE: Column = Column { right: true, ..Column::text("MAJ:MIN") };

/// Every column with what it shows.
const COLUMNS: [(Column, &str); 17] = [
    (Column::text("NAME"), "loop device name"),
    (Column::flag("AUTOCLEAR"), "autoclear flag set"),
    (Column::text("BACK-FILE"), "device backing file"),
    (Column::number("BACK-INO", 4), "backing file inode number"),
    (Column { name: "BACK-MAJ:MIN", least: 12, ..DEVICE }, "backing file major:minor device number"),
    (BACK_MAJ, "backing file major device number"),
    (Column { name: "BACK-MIN", ..BACK_MAJ }, "backing file minor device number"),
    (Column { least: 6, ..DEVICE }, "loop device major:minor number"),
    (Column::number("MAJ", 1), "loop device major number"),
    (Column::number("MIN", 1), "loop device minor number"),
    (Column::number("OFFSET", 5), "offset from the beginning"),
    (Column::flag("PARTSCAN"), "partscan flag set"),
    (Column::text("REF"), "loop device reference string"),
    (Column::flag("RO"), "read-only device"),
    (Column::number("SIZELIMIT", 5), "size limit of the file in bytes"),
    (Column::flag("DIO"), "access backing file with direct-io"),
    (Column::number("LOG-SEC", 4), "logical sector size in bytes"),
];
const DEFAULT: [&str; 8] = ["NAME", "SIZELIMIT", "OFFSET", "AUTOCLEAR", "RO", "BACK-FILE", "DIO", "LOG-SEC"];

const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Flag),
    Spec::new("detach", Some('d'), Required),
    Spec::new("detach-all", Some('D'), Flag),
    Spec::new("find", Some('f'), Flag),
    Spec::new("set-capacity", Some('c'), Required),
    Spec::new("associated", Some('j'), Required),
    Spec::new("nooverlap", Some('L'), Flag),
    Spec::new("offset", Some('o'), Required),
    Spec::new("sector-size", Some('b'), Required),
    Spec::new("sizelimit", None, Required),
    Spec::new("partscan", Some('P'), Flag),
    Spec::new("read-only", Some('r'), Flag),
    Spec::new("direct-io", None, Optional),
    Spec::new("loop-ref", None, Required),
    Spec::new("show", None, Flag),
    Spec::new("verbose", Some('v'), Flag),
    Spec::new("json", Some('J'), Flag),
    Spec::new("list", Some('l'), Flag),
    Spec::new("noheadings", Some('n'), Flag),
    Spec::new("output", Some('O'), Required),
    Spec::new("output-all", None, Flag),
    Spec::new("raw", None, Flag),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];

/// Options that exclude each other, in the order the message names them.
const EXCLUSIVE: [&[&str]; 4] = [
    &["detach-all", "all", "set-capacity", "detach", "find", "associated"],
    &["detach-all", "set-capacity", "detach", "find", "list"],
    &["detach-all", "output", "set-capacity", "detach", "find"],
    &["json", "raw"],
];

const HELP: &str = "
Usage:
 losetup [options] [LOOPDEV]
 losetup [options] -f | LOOPDEV FILE

Set up and control loop devices, which show a file as a block device.

Options:
 -a, --all                     list every device in use
 -d, --detach LOOPDEV...       detach these devices
 -D, --detach-all              detach every device in use
 -f, --find                    print the first unused device, or set it up
 -c, --set-capacity LOOPDEV    read the size of the file again
 -j, --associated FILE         list the devices of this file
 -L, --nooverlap               refuse a file whose data another device shows,
                                 or with --find use the device that shows
                                 exactly this data

 -o, --offset NUM              start NUM bytes into the file
     --sizelimit NUM           show at most NUM bytes of the file
 -b, --sector-size NUM         set the logical sector size
 -P, --partscan                scan the device for partitions
 -r, --read-only               refuse writes to the device
     --direct-io[=on|off]      bypass the page cache for the file
     --loop-ref STRING         set the reference string
     --show                    print the name of the device set up
 -v, --verbose                 accepted for compatibility

 -J, --json                    print the devices as JSON
 -l, --list                    print a table (the default)
 -n, --noheadings              leave out the table's headings
 -O, --output COLUMNS          choose the columns, or add some with +COLUMNS
     --output-all              print every column
     --raw                     print the values without alignment

 -h, --help                    show this help
 -V, --version                 show the version

Columns:
";

/// Why a device could not be set up.
pub enum Refused {
    /// The device or the backing file did not open.
    Open(io::Error),
    /// The kernel refused the pair.
    Attach(io::Error),
}

/// What the command asks of the kernel. Paths are the system's own.
pub trait Kernel {
    fn status(&mut self, device: &Path) -> io::Result<Status>;
    fn attach(&mut self, device: &Path, file: &Path, setup: &Setup) -> Result<(), Refused>;
    fn detach(&mut self, device: &Path) -> io::Result<()>;
    fn refresh_size(&mut self, device: &Path) -> io::Result<()>;
    fn set_sector_size(&mut self, device: &Path, bytes: u64) -> io::Result<()>;
    fn set_direct_io(&mut self, device: &Path, on: bool) -> io::Result<()>;
    /// The number of an unused device.
    fn free_device(&mut self) -> io::Result<u32>;
    /// Make the device with this number, unless it exists.
    fn add_device(&mut self, number: u32) -> io::Result<()>;
}

struct System;

fn control() -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open("/dev/loop-control")
}

impl Kernel for System {
    fn status(&mut self, device: &Path) -> io::Result<Status> {
        loopdev::status(&File::open(device)?)
    }
    fn attach(&mut self, device: &Path, file: &Path, setup: &Setup) -> Result<(), Refused> {
        let mut setup = setup.clone();
        let mut open = OpenOptions::new();
        open.read(true);
        if setup.flags & loopdev::DIRECT_IO != 0 {
            open.custom_flags(loopdev::OPEN_DIRECT);
        }
        let writable = setup.flags & loopdev::READ_ONLY == 0;
        let file = match open.clone().write(writable).open(file) {
            // A file that takes no writes makes a read-only device.
            Err(e) if writable && matches!(e.kind(), io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::PermissionDenied) => {
                setup.flags |= loopdev::READ_ONLY;
                open.open(file)
            }
            opened => opened,
        }
        .map_err(Refused::Open)?;
        let device = OpenOptions::new().read(true).write(true).open(device).map_err(Refused::Open)?;
        loopdev::attach(&device, &file, &setup).map_err(Refused::Attach)
    }
    fn detach(&mut self, device: &Path) -> io::Result<()> {
        loopdev::detach(&File::open(device)?)
    }
    fn refresh_size(&mut self, device: &Path) -> io::Result<()> {
        loopdev::refresh_size(&File::open(device)?)
    }
    fn set_sector_size(&mut self, device: &Path, bytes: u64) -> io::Result<()> {
        loopdev::set_sector_size(&File::open(device)?, bytes)
    }
    fn set_direct_io(&mut self, device: &Path, on: bool) -> io::Result<()> {
        loopdev::set_direct_io(&File::open(device)?, on)
    }
    fn free_device(&mut self) -> io::Result<u32> {
        loopdev::free_device(&control()?)
    }
    fn add_device(&mut self, number: u32) -> io::Result<()> {
        loopdev::add_device(&control()?, number)
    }
}

/// The `loopN` in a device's name, and its number.
fn number(device: &Path) -> Option<(&str, u32)> {
    let name = device.file_name()?.to_str()?;
    let digits = name.strip_prefix("loop")?;
    let plain = digits.bytes().all(|b| b.is_ascii_digit()) && (digits == "0" || !digits.starts_with('0'));
    Some((name, digits.parse().ok().filter(|_| plain)?))
}

/// The same for a device in /dev alone. A path that ends in `loop0` elsewhere
/// can lead to any device.
fn standard(device: &Path) -> Option<(&str, u32)> {
    number(device).filter(|_| device.parent() == Some(Path::new("/dev")))
}

/// A device name on the command line: `loop0` is /dev/loop0, and a path is
/// itself.
fn device_path(name: &OsStr) -> PathBuf {
    if name.as_bytes().contains(&b'/') { name.into() } else { Path::new("/dev").join(name) }
}

/// The system whose `/sys` and `/dev` are under `root`.
struct Loops<'a> {
    root: &'a Path,
    kernel: &'a mut dyn Kernel,
}

/// One device with the values read so far.
struct Device {
    path: PathBuf,
    /// Its directory under /sys/block, when there is one.
    sys: Option<PathBuf>,
    /// The kernel has the device, but /dev does not.
    lost: bool,
    status: Option<Status>,
}

impl Loops<'_> {
    fn under(&self, path: &Path) -> PathBuf {
        path.strip_prefix("/").map_or_else(|_| path.into(), |path| self.root.join(path))
    }

    fn device(&mut self, path: PathBuf) -> Device {
        let node = fs::metadata(self.under(&path)).ok();
        let sys = match standard(&path) {
            Some((name, _)) => self.root.join("sys/block").join(name),
            // A device node with another name or in another place.
            None => {
                let id = node.as_ref().filter(|node| node.file_type().is_block_device()).map(MetadataExt::rdev);
                let (major, minor) = bu_mount::device(id.unwrap_or(0));
                self.root.join(format!("sys/dev/block/{major}:{minor}"))
            }
        };
        let sys = Some(sys).filter(|sys| sys.join("dev").exists());
        let status = self.kernel.status(&path).ok();
        Device { lost: node.is_none() && sys.is_some(), path, sys, status }
    }

    /// The devices in use, in order of their numbers.
    fn used(&mut self) -> Vec<Device> {
        let mut numbers: Vec<u32> = ["sys/block", "dev"]
            .iter()
            .filter_map(|dir| fs::read_dir(self.root.join(dir)).ok())
            .flatten()
            .filter_map(|entry| Some(number(Path::new(&entry.ok()?.file_name()))?.1))
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        let mut found = Vec::new();
        for n in numbers {
            let device = self.device(format!("/dev/loop{n}").into());
            if device.file().is_some() {
                found.push(device);
            }
        }
        found
    }

    /// The first device not in use.
    fn free(&mut self) -> io::Result<PathBuf> {
        let number = match self.kernel.free_device() {
            // Without a control device, look for a gap in the devices in use.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let used = self.used();
                (0..).find(|n| !used.iter().any(|device| number(&device.path).is_some_and(|(_, m)| m == *n))).unwrap_or(0)
            }
            found => found?,
        };
        Ok(format!("/dev/loop{number}").into())
    }

    /// The devices whose backing file is `file`.
    fn of_file(&mut self, file: &Path) -> Vec<Device> {
        let real = fs::canonicalize(file).ok();
        let node = fs::metadata(file).ok();
        let mut found = self.used();
        found.retain(|device| match (&device.status, &node) {
            (Some(status), Some(node)) => (status.device, status.inode) == (node.dev(), node.ino()),
            _ => device.file().is_some_and(|name| {
                let name = Path::new(OsStr::from_bytes(&name)).to_owned();
                name == file || Some(&name) == real.as_ref()
            }),
        });
        found
    }
}

impl Device {
    fn attribute(&self, name: &str) -> Option<Vec<u8>> {
        let mut text = fs::read(self.sys.as_ref()?.join(name)).ok()?;
        if text.ends_with(b"\n") {
            text.pop();
        }
        Some(text)
    }

    fn number(&self, name: &str, from_status: impl Fn(&Status) -> u64) -> Option<u64> {
        let text = self.attribute(name).and_then(|text| String::from_utf8(text).ok()?.trim().parse().ok());
        text.or_else(|| self.status.as_ref().map(from_status))
    }

    /// The backing file. A device without one is not in use.
    fn file(&self) -> Option<Vec<u8>> {
        // Without sysfs, the reference string holds the start of the name.
        self.attribute("loop/backing_file").or_else(|| self.status.as_ref().map(|status| status.reference.clone()))
    }
    fn offset(&self) -> Option<u64> {
        self.number("loop/offset", |status| status.offset)
    }
    fn size_limit(&self) -> Option<u64> {
        self.number("loop/sizelimit", |status| status.size_limit)
    }

    fn flag(&self, name: &str, flag: u32) -> bool {
        self.number(name, |status| (status.flags & flag).into()).is_some_and(|value| value != 0)
    }

    fn name(&self) -> Vec<u8> {
        let mut name = self.path.as_os_str().as_bytes().to_vec();
        if self.lost {
            name.extend(b" (lost)");
        }
        name
    }

    /// `NAME: [DEVICE]:INODE (FILE), offset N, sizelimit N`, or nothing for a
    /// device without a file.
    fn line(&self) -> Option<Vec<u8>> {
        let mut line = [&self.name(), &b": ["[..]].concat();
        let file = self.file()?;
        let id = |status: &Status| format!("{:04}]:{}", status.device, status.inode);
        line.extend(self.status.as_ref().map_or("]:".into(), id).as_bytes());
        line.extend([&b" ("[..], &file, b")"].concat());
        for (name, value) in [("offset", self.offset()), ("sizelimit", self.size_limit())] {
            if let Some(value) = value.filter(|value| *value != 0) {
                line.extend(format!(", {name} {value}").as_bytes());
            }
        }
        line.push(b'\n');
        Some(line)
    }

    fn cell(&self, column: &str, padded: bool) -> Vec<u8> {
        let status = self.status.as_ref();
        let pair = |(major, minor): (u64, u64)| match padded {
            true => format!("{major:>3}:{minor:<3}"),
            false => format!("{major}:{minor}"),
        };
        let back = status.map(|status| bu_mount::device(status.device));
        let own = || {
            let text = String::from_utf8(self.attribute("dev")?).ok()?;
            let (major, minor) = text.trim().split_once(':')?;
            Some((major.parse().ok()?, minor.parse().ok()?))
        };
        let flag = |on: bool| Some(u8::from(on).to_string());
        let text = match column {
            "NAME" => return self.name(),
            "BACK-FILE" => return self.file().unwrap_or_default(),
            "REF" => return status.map(|status| status.reference.clone()).unwrap_or_default(),
            "BACK-INO" => status.map(|status| status.inode.to_string()),
            "BACK-MAJ:MIN" => back.map(pair),
            "BACK-MAJ" => back.map(|(major, _)| major.to_string()),
            "BACK-MIN" => back.map(|(_, minor)| minor.to_string()),
            "MAJ:MIN" => own().map(pair),
            "MAJ" => own().map(|(major, _)| major.to_string()),
            "MIN" => own().map(|(_, minor)| minor.to_string()),
            "OFFSET" => self.offset().map(|value| value.to_string()),
            "SIZELIMIT" => self.size_limit().map(|value| value.to_string()),
            "AUTOCLEAR" => flag(self.flag("loop/autoclear", loopdev::AUTOCLEAR)),
            "PARTSCAN" => flag(self.flag("loop/partscan", loopdev::PARTSCAN)),
            "DIO" => flag(self.flag("loop/dio", loopdev::DIRECT_IO)),
            "RO" => flag(self.flag("ro", loopdev::READ_ONLY)),
            _ => self.attribute("queue/logical_block_size").map(|text| String::from_utf8_lossy(&text).into_owned()),
        };
        text.unwrap_or_default().into_bytes()
    }
}

/// A message without the command's name, or None to fail in silence.
type Failure = Option<String>;

fn fail<T>(message: impl Into<String>) -> Result<T, Failure> {
    Err(Some(message.into()))
}

fn reason(error: &io::Error) -> String {
    bu_diag::file_error(error)
}

#[derive(Default)]
struct Options<'a> {
    detach: Option<&'a OsStr>,
    capacity: Option<&'a OsStr>,
    associated: Option<&'a OsStr>,
    offset: Option<u64>,
    size_limit: Option<u64>,
    sector_size: Option<u64>,
    direct_io: Option<bool>,
    reference: Option<&'a OsStr>,
    format: Format,
    columns: Option<Vec<Column>>,
    given: Vec<&'static str>,
}

fn columns(value: &OsStr) -> Result<Vec<Column>, Failure> {
    let find = |word: &[u8]| {
        let known = |(column, _): &&(Column, &str)| column.name.as_bytes().eq_ignore_ascii_case(word);
        COLUMNS.iter().find(known).map(|(column, _)| *column)
    };
    let (mut columns, list) = match value.as_bytes().strip_prefix(b"+") {
        Some(list) => (DEFAULT.iter().filter_map(|name| find(name.as_bytes())).collect(), list),
        None => (Vec::new(), value.as_bytes()),
    };
    columns.extend(bu_table::list(list, find)?);
    Ok(columns)
}

fn size(value: &OsStr, what: &str) -> Result<u64, Failure> {
    bu_intarg::size(value).map_err(|bad| {
        let reason = if bad == Bad::Range { bu_intarg::RANGE_TEXT } else { "Invalid argument" };
        Some(format!("failed to parse {what}: '{}': {reason}", value.to_string_lossy()))
    })
}

impl<'a> Options<'a> {
    fn parse(parsed: &bu_opt::Parsed<'a>) -> Result<Self, Failure> {
        let mut o = Self { given: parsed.options.iter().map(|option| option.name).collect(), ..Self::default() };
        for option in &parsed.options {
            let value = option.value.unwrap_or_default();
            match option.name {
                "detach" => o.detach = Some(value),
                "set-capacity" => o.capacity = Some(value),
                "associated" => o.associated = Some(value),
                "offset" => o.offset = Some(size(value, "offset")?),
                "sizelimit" => o.size_limit = Some(size(value, "size")?),
                "sector-size" => o.sector_size = Some(size(value, "logical block size")?),
                "direct-io" => {
                    o.direct_io = Some(match option.value.map(OsStr::as_bytes) {
                        None | Some(b"on") => true,
                        Some(b"off") => false,
                        Some(_) => return fail(format!("argument error: '{}'", value.to_string_lossy())),
                    });
                }
                "loop-ref" => o.reference = Some(value),
                "json" => o.format = Format::Json,
                "raw" => o.format = Format::Raw,
                "output" => o.columns = Some(columns(value)?),
                "output-all" => o.columns = Some(COLUMNS.iter().map(|(column, _)| *column).collect()),
                _ => {}
            }
        }
        for group in EXCLUSIVE {
            if group.iter().filter(|name| o.has(name)).count() > 1 {
                let names: String = group.iter().map(|name| format!(" --{name}")).collect();
                return fail(format!("mutually exclusive arguments:{names}"));
            }
        }
        Ok(o)
    }

    fn has(&self, name: &str) -> bool {
        self.given.contains(&name)
    }

    /// Whether to print a table and not the older lines.
    fn table(&self) -> bool {
        self.has("list") || self.columns.is_some()
    }

    fn show(&self, devices: &[Device], table: bool, out: &mut dyn Write) -> Result<(), Failure> {
        // JSON has one form, that of the table.
        let written = if table || self.format == Format::Json {
            let columns = match &self.columns {
                Some(columns) => columns.clone(),
                None => columns(OsStr::new(&DEFAULT.join(",")))?,
            };
            let padded = self.format == Format::Table;
            let row = |device: &Device| columns.iter().map(|column| device.cell(column.name, padded)).collect();
            let rows = devices.iter().map(row).collect();
            let table = Table { name: "loopdevices", columns, rows, tree: None };
            table.print(out, self.format, !self.has("noheadings"))
        } else {
            devices.iter().filter_map(Device::line).try_for_each(|line| out.write_all(&line))
        };
        written.map_err(|e| Some(format!("write error: {}", reason(&e))))
    }
}

/// The command at work.
struct Work<'a> {
    loops: Loops<'a>,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

impl Work<'_> {
    fn complain(&mut self, message: &str) {
        let _ = writeln!(self.err, "{NAME}: {message}");
    }

    /// Say that a request on `path` failed, and how to get back a device that
    /// /dev lacks.
    fn device_error(&mut self, path: &Path, message: &str) {
        self.complain(message);
        let device = self.loops.device(path.into());
        if device.lost {
            let id = String::from_utf8_lossy(&device.cell("MAJ:MIN", false)).into_owned();
            let name = path.display();
            self.complain(&format!("device node {name} ({id}) is lost. You may use mknod(1) to recover it."));
        }
    }

    /// Make one request of a device. False after an error.
    fn request(&mut self, device: &Path, what: &str, call: impl Fn(&mut dyn Kernel, &Path) -> io::Result<()>) -> bool {
        match call(self.loops.kernel, device) {
            Ok(()) => true,
            Err(e) => {
                self.device_error(device, &format!("{}: {what} failed: {}", device.display(), reason(&e)));
                false
            }
        }
    }

    /// The device to use for `file` under --nooverlap: one that shows exactly
    /// this data, or None for a new one.
    fn without_overlap(&mut self, o: &Options<'_>, file: &OsStr, find: bool) -> Result<Option<PathBuf>, Failure> {
        let end = |start: u64, limit: u64| if limit == 0 { u64::MAX } else { start.saturating_add(limit) };
        let (start, limit) = (o.offset.unwrap_or(0), o.size_limit.unwrap_or(0));
        for device in self.loops.of_file(Path::new(file)) {
            let (other, its_limit) = (device.offset().unwrap_or(0), device.size_limit().unwrap_or(0));
            if start >= end(other, its_limit) || other >= end(start, limit) {
                continue;
            }
            if find && (start, limit) == (other, its_limit) {
                if o.has("read-only") && !device.flag("ro", loopdev::READ_ONLY) {
                    let (file, device) = (file.to_string_lossy(), device.path.display());
                    return fail(format!("{file}: {device} shows this data, but is not read-only"));
                }
                return Ok(Some(device.path));
            }
            return fail(format!("{}: overlapping loop device exists", file.to_string_lossy()));
        }
        Ok(None)
    }

    fn set_up(&mut self, o: &Options<'_>, device: Option<PathBuf>, file: &OsStr) -> Result<(), Failure> {
        let find = device.is_none();
        let shown = file.to_string_lossy();
        if file.is_empty() {
            return fail(": failed to use backing file: No such file or directory");
        }
        let mut flags = 0;
        for (on, flag) in [
            (o.has("read-only"), loopdev::READ_ONLY),
            (o.has("partscan"), loopdev::PARTSCAN),
            (o.direct_io == Some(true), loopdev::DIRECT_IO),
        ] {
            flags |= if on { flag } else { 0 };
        }
        let real = fs::canonicalize(file).unwrap_or_else(|_| file.into());
        let setup = Setup {
            offset: o.offset.unwrap_or(0),
            size_limit: o.size_limit.unwrap_or(0),
            flags,
            // Any size over 32 bits is as wrong as this one.
            sector_size: o.sector_size.map_or(0, |bytes| bytes.try_into().unwrap_or(u32::MAX)),
            reference: o.reference.map_or(real.as_os_str().as_bytes(), OsStr::as_bytes).to_vec(),
        };
        if o.has("nooverlap") {
            if let Some(device) = self.without_overlap(o, file, find)? {
                self.name(o, &device);
                return Ok(());
            }
        }
        // Another process can take the free device first.
        let mut tries = 16;
        let device = loop {
            let device = match &device {
                Some(device) => {
                    // A failure shows when the device does not open.
                    if let Some((_, n)) = standard(device) {
                        let _ = self.loops.kernel.add_device(n);
                    }
                    device.clone()
                }
                None => match self.loops.free() {
                    Ok(device) => device,
                    Err(e) => return fail(format!("cannot find an unused loop device: {}", reason(&e))),
                },
            };
            tries -= 1;
            match self.loops.kernel.attach(&device, Path::new(file), &setup) {
                Ok(()) => break device,
                Err(Refused::Attach(e)) if find && tries > 0 && e.kind() == io::ErrorKind::ResourceBusy => {}
                Err(refused) => {
                    let (name, e) = match refused {
                        Refused::Open(e) if !find => (device.to_string_lossy(), e),
                        Refused::Open(e) | Refused::Attach(e) => (shown.clone(), e),
                    };
                    self.device_error(&device, &format!("{name}: failed to set up loop device: {}", reason(&e)));
                    return Err(None);
                }
            }
        };
        self.warn_about_size(&setup, file);
        self.name(o, &device);
        Ok(())
    }

    fn name(&mut self, o: &Options<'_>, device: &Path) {
        if o.has("show") {
            let _ = writeln!(self.out, "{}", device.display());
        }
    }

    fn warn_about_size(&mut self, setup: &Setup, file: &OsStr) {
        let Ok(node) = fs::metadata(file) else { return };
        if !node.is_file() {
            return;
        }
        let mut size = node.len().saturating_sub(setup.offset);
        if setup.size_limit != 0 {
            size = size.min(setup.size_limit);
        }
        let problem = if size < 512 {
            "file is smaller than 512 bytes; the loop device may be useless or invisible for system tools."
        } else if size % 512 != 0 {
            "file does not end on a 512-byte sector boundary; the remaining end of the file will be ignored."
        } else {
            return;
        };
        self.complain(&format!("{}: Warning: {problem}", file.to_string_lossy()));
    }

    fn act(&mut self, o: &Options<'_>, operands: &[&OsStr]) -> Result<(), Failure> {
        let action = ["all", "detach", "detach-all", "find", "set-capacity", "associated"].into_iter().find(|name| o.has(name));
        // With no device to work on, only the options that ask for a list do.
        let list = action.is_none() && operands.is_empty();
        if list && !o.table() && !o.given.iter().all(|name| matches!(*name, "json" | "raw")) {
            return fail("no loop device specified");
        }
        if action == Some("find") && operands.len() > 1 {
            return fail("unexpected arguments");
        }
        let sets_up = match action {
            Some("find") => operands.len() == 1,
            None => operands.len() > 1,
            _ => false,
        };
        if o.offset.is_some() && !sets_up && action != Some("associated") {
            return fail("the option --offset is not allowed in this context");
        }
        if !sets_up && ["sizelimit", "partscan", "read-only", "show"].iter().any(|name| o.has(name)) {
            return fail(
                "the options --{sizelimit,partscan,read-only,show} are allowed during loop device setup only",
            );
        }
        let mut done = true;
        match action {
            Some("detach") => {
                for device in o.detach.iter().chain(operands) {
                    done &= self.request(&device_path(device), "detach", |kernel, path| kernel.detach(path));
                }
            }
            Some("detach-all") => {
                for device in self.loops.used() {
                    done &= self.request(&device.path, "detach", |kernel, path| kernel.detach(path));
                }
            }
            Some("set-capacity") => {
                let device = device_path(o.capacity.unwrap_or_default());
                done = self.request(&device, "set capacity", |kernel, path| kernel.refresh_size(path));
            }
            Some("associated") => {
                let mut devices = self.loops.of_file(Path::new(o.associated.unwrap_or_default()));
                devices.retain(|device| o.offset.is_none_or(|offset| device.offset() == Some(offset)));
                o.show(&devices, o.table(), self.out)?;
            }
            Some("find") => match operands.first() {
                Some(file) => self.set_up(o, None, file)?,
                None => match self.loops.free() {
                    Ok(path) => {
                        let name = self.loops.device(path).name();
                        let _ = self.out.write_all(&[&name, &b"\n"[..]].concat());
                    }
                    Err(e) => return fail(format!("cannot find an unused loop device: {}", reason(&e))),
                },
            },
            _ => match operands {
                [device] if action.is_none() => {
                    let path = device_path(device);
                    if o.sector_size.is_some() || o.direct_io.is_some() {
                        if let Some(on) = o.direct_io {
                            done = self.request(&path, "set direct io", |kernel, path| kernel.set_direct_io(path, on));
                        }
                        if let Some(bytes) = o.sector_size.filter(|_| done) {
                            let what = "set logical block size";
                            done = self.request(&path, what, |kernel, path| kernel.set_sector_size(path, bytes));
                        }
                    } else {
                        let device = self.loops.device(path);
                        if !o.table() && device.file().is_none() {
                            return fail(format!("{}: No such file or directory", device.path.display()));
                        }
                        o.show(&[device], o.table(), self.out)?;
                    }
                }
                [device, file, ..] if action.is_none() => self.set_up(o, Some(device_path(device)), file)?,
                _ => {
                    let devices = self.loops.used();
                    o.show(&devices, list || o.table(), self.out)?;
                }
            },
        }
        if done { Ok(()) } else { Err(None) }
    }
}

/// Run losetup with `args`, its arguments after its name, on the system whose
/// `/sys` and `/dev` are under `root`.
pub fn run(args: &[OsString], root: &Path, kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let parsed = match bu_opt::parse_native(OPTIONS, args, false, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => {
            let _ = writeln!(err, "{NAME}: {}\nTry '{NAME} --help' for more information.", reason.to_string_lossy());
            return 1;
        }
    };
    let asked = |name: &str| parsed.options.iter().any(|option| option.name == name);
    if asked("help") {
        let _ = out.write_all(HELP.as_bytes());
        for (column, about) in COLUMNS {
            let _ = writeln!(out, " {:>12}  {about}", column.name);
        }
        let _ = out.write_all(b"\nSee losetup(8).\n");
        return 0;
    }
    if asked("version") {
        let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
        return 0;
    }
    let mut work = Work { loops: Loops { root, kernel }, out, err };
    match Options::parse(&parsed).and_then(|o| work.act(&o, &parsed.operands)) {
        Ok(()) => 0,
        Err(message) => {
            if let Some(message) = message {
                work.complain(&message);
            }
            1
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, Path::new("/"), &mut System, &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
