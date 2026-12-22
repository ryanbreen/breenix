//! wdctl(8): show a hardware watchdog's status.
//!
//! Opening a watchdog device starts it (watchdog(4) and the kernel's
//! watchdog API: a close without the magic character leaves it running, and
//! the machine resets when nothing feeds it). So this wdctl never opens the
//! device. It reads what sysfs publishes about it, the watchdog class files
//! `identity`, `fw_version`, `options`, `status`, `bootstatus`, `timeout`,
//! `timeleft`, `pretimeout`, `pretimeout_governor`, and
//! `pretimeout_available_governors`, which the reference also reads when it
//! cannot open the device. Setting the timeout or pre-timeout needs the
//! device open, so this wdctl refuses those requests; it sets the pre-timeout
//! governor through its sysfs file.
//!
//! The output follows the reference's, as observed with a stand-in sysfs
//! tree (see the suite's README).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "wdctl";
const HELP: &str = "Usage:
 wdctl [options] [<device> ...]

Show the status of the hardware watchdog.

Options:
 -f, --flags <list>     print selected flags only
 -F, --noflags          don't print information about flags
 -I, --noident          don't print watchdog identity information
 -n, --noheadings       don't print headings for flags table
 -O, --oneline          print all information on one line
 -o, --output <list>    output columns of the flags
 -p, --setpretimeout <sec> set watchdog pre-timeout (refused, see below)
 -g, --setpregovernor <name> set pre-timeout governor
 -r, --raw              use raw output format for flags table
 -T, --notimeouts       don't print watchdog timeouts
 -s, --settimeout <sec> set watchdog timeout (refused, see below)
 -x, --flags-only       print only flags table (same as -I -T)

 -h, --help             display this help
 -V, --version          display version

The default device is /dev/watchdog0, or else /dev/watchdog. This wdctl
reads the watchdog's sysfs files and never opens the device, because opening
it starts the watchdog. So it refuses --settimeout and --setpretimeout,
which need the device open.

Available output columns:
          FLAG  flag name
   DESCRIPTION  flag description
        STATUS  flag status
   BOOT-STATUS  flag boot status
        DEVICE  watchdog device name

For more details see wdctl(8).
";

/// The watchdog flags (the WDIOF_* bits of the published watchdog ABI
/// header), in the order the reference lists them, with its descriptions.
const FLAGS: [(&str, u32, &str); 12] = [
    ("CARDRESET", 0x0020, "Card previously reset the CPU"),
    ("EXTERN1", 0x0004, "External relay 1"),
    ("EXTERN2", 0x0008, "External relay 2"),
    ("FANFAULT", 0x0002, "Fan failed"),
    ("KEEPALIVEPING", 0x8000, "Keep alive ping reply"),
    ("MAGICCLOSE", 0x0100, "Supports magic close char"),
    ("OVERHEAT", 0x0001, "Reset due to CPU overheat"),
    ("POWEROVER", 0x0040, "Power over voltage"),
    ("POWERUNDER", 0x0010, "Power bad/power fault"),
    ("PRETIMEOUT", 0x0200, "Pretimeout (in seconds)"),
    ("SETTIMEOUT", 0x0080, "Set timeout (in seconds)"),
    ("ALARMONLY", 0x0400, "Not trigger reboot"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Column {
    Flag,
    Description,
    Status,
    BootStatus,
    Device,
}
const COLUMNS: [(&str, Column); 5] = [
    ("FLAG", Column::Flag),
    ("DESCRIPTION", Column::Description),
    ("STATUS", Column::Status),
    ("BOOT-STATUS", Column::BootStatus),
    ("DEVICE", Column::Device),
];

/// What wdctl learns about devices and sysfs. It never opens a device.
pub trait System {
    /// The device's status, without opening it: None when it does not
    /// exist, else its major and minor numbers when it is a character device.
    fn device(&self, path: &Path) -> io::Result<Option<Option<(u64, u64)>>>;
    /// Read a sysfs file.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// Write a sysfs file.
    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()>;
}

pub struct Host;

/// Linux's dev_t layout, as stat(1) decodes it; Breenix uses the same.
fn major(dev: u64) -> u64 {
    ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xffff_f000)
}
fn minor(dev: u64) -> u64 {
    (dev & 0xff) | ((dev >> 12) & 0xffff_ff00)
}

impl System for Host {
    fn device(&self, path: &Path) -> io::Result<Option<Option<(u64, u64)>>> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        match std::fs::metadata(path) {
            Ok(m) if m.file_type().is_char_device() => {
                Ok(Some(Some((major(m.rdev()), minor(m.rdev())))))
            }
            Ok(_) => Ok(Some(None)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()> {
        use std::fs::OpenOptions;
        // Only an existing file: sysfs creates none.
        OpenOptions::new().write(true).open(path)?.write_all(data)
    }
}

#[derive(Default)]
struct Options {
    flags: Option<u32>,
    no_flags: bool,
    no_ident: bool,
    no_headings: bool,
    oneline: bool,
    raw: bool,
    no_timeouts: bool,
    columns: Vec<Column>,
    timeout: Option<i32>,
    pretimeout: Option<i32>,
    governor: Option<OsString>,
}

/// What sysfs says about one watchdog.
#[derive(Default)]
struct Watchdog {
    identity: Vec<u8>,
    version: u32,
    options: Option<u32>,
    status: u32,
    boot: u32,
    timeout: Option<i64>,
    timeleft: Option<i64>,
    pretimeout: Option<i64>,
    governor: Option<Vec<u8>>,
    governors: Option<Vec<u8>>,
}

fn first_line(bytes: &[u8]) -> &[u8] {
    bytes.split(|&b| b == b'\n').next().unwrap_or_default()
}

/// A decimal number, as the sysfs files other than the bit masks hold.
fn decimal(bytes: &[u8]) -> Option<i64> {
    std::str::from_utf8(first_line(bytes)).ok()?.trim().parse().ok()
}

/// The leading decimal digits, as bootstatus is read: "0x20" reads 0.
fn leading_decimal(bytes: &[u8]) -> u32 {
    let text = first_line(bytes);
    let digits = text.iter().take_while(|b| b.is_ascii_digit()).count();
    std::str::from_utf8(&text[..digits])
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(0, |n| n as u32)
}

/// A bit mask in hexadecimal, with or without 0x, as options and status are.
fn mask(bytes: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(first_line(bytes)).ok()?.trim();
    let text = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    u32::from_str_radix(text, 16).ok()
}

impl Watchdog {
    fn load(system: &dyn System, dir: &Path) -> Self {
        let file = |name: &str| system.read(&dir.join(name)).ok();
        let joined = |bytes: Vec<u8>| {
            let words: Vec<&[u8]> = bytes
                .split(|b| b.is_ascii_whitespace())
                .filter(|w| !w.is_empty())
                .collect();
            words.join(&b' ')
        };
        Watchdog {
            identity: file("identity").map(|b| first_line(&b).to_vec()).unwrap_or_default(),
            version: file("fw_version").and_then(|b| decimal(&b)).map_or(0, |n| n as u32),
            options: file("options").and_then(|b| mask(&b)),
            status: file("status").and_then(|b| mask(&b)).unwrap_or(0),
            boot: file("bootstatus").map_or(0, |b| leading_decimal(&b)),
            timeout: file("timeout").and_then(|b| decimal(&b)),
            timeleft: file("timeleft").and_then(|b| decimal(&b)),
            pretimeout: file("pretimeout").and_then(|b| decimal(&b)),
            governor: file("pretimeout_governor").map(|b| first_line(&b).to_vec()),
            governors: file("pretimeout_available_governors").map(joined),
        }
    }
}

/// Where sysfs describes the watchdog at `device`: the directory the device
/// number names, or else the class directory its name names. The bool is
/// whether sysfs knows the device but it is no watchdog.
fn locate(system: &dyn System, device: &Path, number: Option<(u64, u64)>) -> (Option<PathBuf>, bool) {
    let watchdog = |dir: &Path| system.read(&dir.join("identity")).is_ok();
    let mut known = false;
    if let Some((major, minor)) = number {
        let dir = PathBuf::from(format!("/sys/dev/char/{major}:{minor}"));
        if watchdog(&dir) {
            return (Some(dir), false);
        }
        known = system.read(&dir.join("dev")).is_ok();
    }
    let name = device.file_name().map(OsStr::as_bytes).unwrap_or_default();
    let class = match name {
        b"watchdog" => Some("watchdog0".into()),
        n if n.starts_with(b"watchdog") && n[8..].iter().all(u8::is_ascii_digit) && n.len() > 8 => {
            Some(String::from_utf8_lossy(n).into_owned())
        }
        _ => None,
    };
    if let Some(class) = class {
        let dir = PathBuf::from("/sys/class/watchdog").join(class);
        if watchdog(&dir) {
            return (Some(dir), false);
        }
    }
    (None, known)
}

/// libsmartcols' safe form: `bytes` with each byte `escape` selects as \xHH.
fn escaped(bytes: &[u8], escape: impl Fn(u8) -> bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if escape(b) {
            out.extend_from_slice(format!("\\x{b:02x}").as_bytes());
        } else {
            out.push(b);
        }
    }
    out
}
fn raw_escape(b: u8) -> bool {
    b <= b' ' || b == b'\\' || b == 0x7f
}
fn export_escape(b: u8) -> bool {
    b < b' ' || b == b'"' || b == b'\\' || b == 0x7f
}

fn parse_list<T: Copy>(
    list: &OsStr,
    known: &[(&str, T)],
    what: &str,
) -> Result<Vec<T>, String> {
    let text = list.as_bytes();
    let mut out = Vec::new();
    if text.is_empty() {
        return Ok(out);
    }
    for item in text.split(|&b| b == b',') {
        if item.is_empty() {
            return Err(format!("unknown {what}: {}", String::from_utf8_lossy(text)));
        }
        match known.iter().find(|(name, _)| name.as_bytes().eq_ignore_ascii_case(item)) {
            Some(&(_, value)) => out.push(value),
            None => return Err(format!("unknown {what}: {}", String::from_utf8_lossy(item))),
        }
    }
    Ok(out)
}

fn seconds(value: &OsStr, what: &str) -> Result<i32, String> {
    let text = value.to_string_lossy();
    let shown = || format!("invalid {what} argument: '{text}'");
    let trimmed = text.trim_start();
    let digits = trimmed.strip_prefix(['-', '+']).unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(shown());
    }
    match trimmed.parse::<i64>() {
        Ok(n) => i32::try_from(n).map_err(|_| format!("{}: Numerical result out of range", shown())),
        Err(_) => Err(format!("{}: Numerical result out of range", shown())),
    }
}

fn usage(err: &mut dyn Write, reason: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    1
}

/// Write one watchdog's report.
fn report(out: &mut dyn Write, o: &Options, device: &Path, w: &Watchdog) -> io::Result<()> {
    let shown: Vec<(&str, u32, &str)> = match w.options {
        Some(options) if !o.no_flags => FLAGS
            .iter()
            .copied()
            .filter(|&(_, bit, _)| options & bit != 0 && o.flags.is_none_or(|f| f & bit != 0))
            .collect(),
        _ => Vec::new(),
    };
    let device_bytes = device.as_os_str().as_bytes();
    if o.oneline {
        out.write_all(device_bytes)?;
        out.write_all(b":")?;
        if !o.no_ident {
            write!(out, " VERSION=\"{:x}\" IDENTITY=\"", w.version)?;
            out.write_all(&escaped(&w.identity, export_escape))?;
            out.write_all(b"\"")?;
        }
        if !o.no_timeouts {
            for (key, value) in [
                ("TIMEOUT", w.timeout),
                ("PRETIMEOUT", w.pretimeout),
                ("TIMELEFT", w.timeleft),
            ] {
                if let Some(n) = value {
                    write!(out, " {key}=\"{n}\"")?;
                }
            }
        }
        for (name, bit, _) in &shown {
            let on = |mask: u32| u8::from(mask & bit != 0);
            write!(out, " {name}=\"{}\" {name}_BOOT=\"{}\"", on(w.status), on(w.boot))?;
        }
        return out.write_all(b"\n");
    }
    if !o.no_ident {
        out.write_all(b"Device:        ")?;
        out.write_all(device_bytes)?;
        out.write_all(b"\nIdentity:      ")?;
        out.write_all(&w.identity)?;
        writeln!(out, " [version {:x}]", w.version)?;
    }
    if !o.no_timeouts {
        for (label, value) in [
            ("Timeout:", w.timeout),
            ("Timeleft:", w.timeleft),
            ("Pre-timeout:", w.pretimeout),
        ] {
            if let Some(n) = value {
                writeln!(out, "{label:<15}{n:2} seconds")?;
            }
        }
    }
    // The governors belong to the identity block: -I and -x leave them out,
    // so flags-only output is the flags rows alone.
    if !o.no_ident {
        if let Some(governor) = &w.governor {
            out.write_all(b"Pre-timeout governor: ")?;
            out.write_all(governor)?;
            out.write_all(b"\n")?;
        }
        if let Some(governors) = &w.governors {
            out.write_all(b"Available pre-timeout governors: ")?;
            out.write_all(governors)?;
            out.write_all(b"\n")?;
        }
    }
    if !shown.is_empty() {
        table(out, o, device_bytes, w, &shown)?;
    }
    Ok(())
}

/// The flags table, laid out as libsmartcols lays out the reference's.
fn table(
    out: &mut dyn Write,
    o: &Options,
    device: &[u8],
    w: &Watchdog,
    shown: &[(&str, u32, &str)],
) -> io::Result<()> {
    let cell = |column: Column, &(name, bit, description): &(&str, u32, &str)| -> Vec<u8> {
        match column {
            Column::Flag => name.as_bytes().to_vec(),
            Column::Description => description.as_bytes().to_vec(),
            Column::Status => vec![b'0' + u8::from(w.status & bit != 0)],
            Column::BootStatus => vec![b'0' + u8::from(w.boot & bit != 0)],
            Column::Device => device.to_vec(),
        }
    };
    let heading = |column: Column| COLUMNS.iter().find(|(_, c)| *c == column).unwrap().0;
    let mut rows: Vec<Vec<Vec<u8>>> = Vec::new();
    if !o.no_headings {
        rows.push(o.columns.iter().map(|&c| heading(c).as_bytes().to_vec()).collect());
    }
    for flag in shown {
        rows.push(o.columns.iter().map(|&c| cell(c, flag)).collect());
    }
    if o.raw {
        for row in rows {
            let cells: Vec<Vec<u8>> = row.iter().map(|c| escaped(c, raw_escape)).collect();
            out.write_all(&cells.join(&b' '))?;
            out.write_all(b"\n")?;
        }
        return Ok(());
    }
    let widths: Vec<usize> = o
        .columns
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let widest = rows.iter().map(|r| r[i].len()).max().unwrap_or(0);
            // The reference's FLAG column is at least 14 wide.
            if c == Column::Flag {
                widest.max(14)
            } else {
                widest
            }
        })
        .collect();
    let last = o.columns.len() - 1;
    for row in rows {
        let mut line = Vec::new();
        for (i, value) in row.iter().enumerate() {
            let pad = widths[i].saturating_sub(value.len());
            let right = matches!(o.columns[i], Column::Status | Column::BootStatus);
            if right {
                line.resize(line.len() + pad, b' ');
            }
            line.extend_from_slice(value);
            if i < last {
                if !right {
                    line.resize(line.len() + pad, b' ');
                }
                line.push(b' ');
            }
        }
        line.push(b'\n');
        out.write_all(&line)?;
    }
    Ok(())
}

pub fn run(args: &[OsString], system: &mut dyn System, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("flags", Some('f'), Required),
        Spec::new("noflags", Some('F'), Flag),
        Spec::new("noident", Some('I'), Flag),
        Spec::new("noheadings", Some('n'), Flag),
        Spec::new("oneline", Some('O'), Flag),
        Spec::new("output", Some('o'), Required),
        Spec::new("setpretimeout", Some('p'), Required),
        Spec::new("setpregovernor", Some('g'), Required),
        Spec::new("raw", Some('r'), Flag),
        Spec::new("notimeouts", Some('T'), Flag),
        Spec::new("settimeout", Some('s'), Required),
        Spec::new("flags-only", Some('x'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let parsed = match bu_opt::parse_native(&table, args, false, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => return usage(err, reason.to_string_lossy()),
    };
    let mut o = Options {
        columns: vec![Column::Flag, Column::Description, Column::Status, Column::BootStatus],
        ..Options::default()
    };
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        let checked = match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "flags" => {
                let named = FLAGS.map(|(name, bit, _)| (name, bit));
                parse_list(value, &named, "flag")
                    .map(|bits| o.flags = Some(o.flags.unwrap_or(0) | bits.iter().fold(0, |a, b| a | b)))
            }
            "output" => parse_list(value, &COLUMNS, "column").map(|c| o.columns = c),
            "setpretimeout" => seconds(value, "pretimeout").map(|n| o.pretimeout = Some(n)),
            "settimeout" => seconds(value, "timeout").map(|n| o.timeout = Some(n)),
            name => {
                match name {
                    "noflags" => o.no_flags = true,
                    "noident" => o.no_ident = true,
                    "noheadings" => o.no_headings = true,
                    "oneline" => o.oneline = true,
                    "setpregovernor" => o.governor = Some(value.to_owned()),
                    "raw" => o.raw = true,
                    "notimeouts" => o.no_timeouts = true,
                    "flags-only" => {
                        o.no_ident = true;
                        o.no_timeouts = true;
                    }
                    _ => unreachable!(),
                }
                Ok(())
            }
        };
        if let Err(message) = checked {
            let _ = writeln!(err, "{NAME}: {message}");
            return 1;
        }
    }
    if o.columns.is_empty() {
        return 1;
    }
    let devices: Vec<PathBuf> = if parsed.operands.is_empty() {
        let default = ["/dev/watchdog0", "/dev/watchdog"]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| matches!(system.device(p), Ok(Some(_))));
        match default {
            Some(device) => vec![device],
            None => {
                let _ = writeln!(err, "{NAME}: No default device is available.: No such file or directory");
                return 1;
            }
        }
    } else {
        parsed.operands.iter().map(PathBuf::from).collect()
    };
    let mut status = 0;
    for (index, device) in devices.iter().enumerate() {
        if index > 0 {
            let _ = out.write_all(b"\n");
        }
        let shown = device.as_os_str().as_bytes();
        // Without a watchdog directory there is no governor file to write,
        // and the reference reports that before the missing information.
        let no_governor = |err: &mut dyn Write| {
            if o.governor.is_some() {
                let _ = writeln!(err, "{NAME}: cannot set pre-timeout governor: No such file or directory");
            }
        };
        let number = match system.device(device) {
            Ok(Some(number)) => number,
            Ok(None) | Err(_) => {
                no_governor(err);
                let reason = match system.device(device) {
                    Err(e) => bu_diag::file_error(&e),
                    _ => "No such file or directory".into(),
                };
                let _ = err.write_all(format!("{NAME}: cannot read information about ").as_bytes());
                let _ = err.write_all(shown);
                let _ = writeln!(err, ": {reason}");
                status = 1;
                continue;
            }
        };
        let (dir, known) = locate(system, device, number);
        let Some(dir) = dir else {
            no_governor(err);
            // A governor that could not be set fails the run, whatever
            // else is reported.
            if o.governor.is_some() {
                status = 1;
            }
            if known {
                // sysfs knows the device and it is no watchdog: the request
                // the reference makes there fails with ENOTTY.
                if !o.no_ident && !o.oneline {
                    let _ = out.write_all(b"Device:        ");
                    let _ = out.write_all(shown);
                    let _ = out.write_all(b"\nIdentity:       [version 0]\n");
                }
                let _ = err.write_all(format!("{NAME}: ").as_bytes());
                let _ = err.write_all(shown);
                let _ = writeln!(err, ": failed to get information about watchdog: Inappropriate ioctl for device");
            } else {
                let _ = err.write_all(format!("{NAME}: cannot read information about ").as_bytes());
                let _ = err.write_all(shown);
                let _ = writeln!(err, ": No such file or directory");
                status = 1;
            }
            continue;
        };
        for (requested, what) in [(o.timeout, "timeout"), (o.pretimeout, "pre-timeout")] {
            if requested.is_some() {
                let _ = err.write_all(format!("{NAME}: ").as_bytes());
                let _ = err.write_all(shown);
                let _ = writeln!(
                    err,
                    ": cannot set the {what}: that needs the device open, and opening it starts the watchdog"
                );
                status = 1;
            }
        }
        if let Some(governor) = &o.governor {
            if let Err(e) = system.write(&dir.join("pretimeout_governor"), governor.as_bytes()) {
                let _ = writeln!(err, "{NAME}: cannot set pre-timeout governor: {}", bu_diag::file_error(&e));
                status = 1;
            }
        }
        let watchdog = Watchdog::load(system, &dir);
        if let Err(e) = report(out, &o, device, &watchdog) {
            let _ = writeln!(err, "{NAME}: write error: {}", bu_diag::file_error(&e));
            return 1;
        }
    }
    status
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut out = Vec::new();
    let status = run(&args, &mut Host, &mut out, &mut io::stderr().lock());
    let mut stdout = io::stdout().lock();
    if stdout.write_all(&out).and_then(|()| stdout.flush()).is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
