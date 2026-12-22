//! partx(8): list a disk's partition table, and tell the kernel about its
//! partitions with BLKPG (Breenix need K42).
//!
//! Listing reads the MBR (with its logical partitions) or GPT through
//! bu-part. Adding, deleting, and updating use BLKPG on the whole disk, which
//! Breenix answers for root on a whole-disk node; the kernel's own list of a
//! disk's partitions comes from /proc/partitions, since Breenix has no sysfs.
//! Adding the partitions of an image file needs a loop device (Breenix need
//! K40), so it is refused until that lands. The layout and messages follow
//! util-linux 2.41.5's partx as captured in the pinned image.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_part::{
    list::{self, Entry, Listing, Scheme},
    units,
};
use bu_sys::{
    disk::Block,
    storage::{self, Partition},
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::FileTypeExt,
        },
    },
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("add", Some('a'), Arg::Flag),
    Spec::new("bytes", Some('b'), Arg::Flag),
    Spec::new("delete", Some('d'), Arg::Flag),
    Spec::new("noheadings", Some('g'), Arg::Flag),
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("nr", Some('n'), Arg::Required),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("output-all", None, Arg::Flag),
    Spec::new("pairs", Some('P'), Arg::Flag),
    Spec::new("raw", Some('r'), Arg::Flag),
    Spec::new("show", Some('s'), Arg::Flag),
    Spec::new("type", Some('t'), Arg::Required),
    Spec::new("list-types", None, Arg::Flag),
    Spec::new("update", Some('u'), Arg::Flag),
    Spec::new("sector-size", Some('S'), Arg::Required),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const HELP: &str = "Usage: partx [-a|-d|-l|-P|-r|-s|-u] [OPTION]... [--nr RANGE | PARTITION] DISK
       partx [-a|-d|-l|-P|-r|-s|-u] [OPTION]... PARTITION
List DISK's partition table (as -s does by default), or tell the kernel
which of its partitions exist. The disk itself is never written.
  -a, --add               add the partitions to the kernel's list
  -d, --delete            remove them from the kernel's list
  -u, --update            bring the kernel's list in line with the table
  -s, --show              print a table of the partitions
  -r, --raw               print it without padding
  -P, --pairs             print it as KEY=\"value\" pairs
  -l, --list              print the old one-line-per-partition list
  -o, --output LIST       the columns to print, separated by commas
      --output-all        print every column
  -b, --bytes             print SIZE in bytes
  -g, --noheadings        leave out the heading line
  -n, --nr RANGE          only partitions M, M:, :N, or M:N (negative
                          numbers count from the last)
  -t, --type TYPE         read only a table of this type (dos or gpt)
  -S, --sector-size SIZE  read the table with this sector size
      --list-types        print the table types partx knows and exit
  -v, --verbose           describe each step
  -h, --help              show this help and exit
  -V, --version           show the version and exit
Columns: NR, START, END, SECTORS, SIZE, NAME, UUID, TYPE, FLAGS, and
SCHEME. START, END, and SECTORS count 512-byte sectors.
";

/// The table types the reader takes (bu-part reads DOS and GPT tables
/// only), which --list-types prints. util-linux's partx lists thirteen.
const TYPES: [&str; 2] = ["dos", "gpt"];

const ENXIO: i32 = 6;
const EBUSY: i32 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Column {
    Nr,
    Start,
    End,
    Sectors,
    Size,
    Name,
    Uuid,
    Type,
    Flags,
    Scheme,
}

const COLUMNS: [(Column, &str); 10] = [
    (Column::Nr, "NR"),
    (Column::Start, "START"),
    (Column::End, "END"),
    (Column::Sectors, "SECTORS"),
    (Column::Size, "SIZE"),
    (Column::Name, "NAME"),
    (Column::Uuid, "UUID"),
    (Column::Type, "TYPE"),
    (Column::Flags, "FLAGS"),
    (Column::Scheme, "SCHEME"),
];

impl Column {
    fn name(self) -> &'static str {
        COLUMNS.iter().find(|(c, _)| *c == self).unwrap().1
    }
    fn right(self) -> bool {
        matches!(self, Self::Nr | Self::Start | Self::End | Self::Sectors | Self::Size | Self::Type)
    }
    /// The width a column keeps even when its values are shorter.
    fn hint(self) -> usize {
        if self == Self::Uuid {
            36
        } else {
            0
        }
    }
}

pub fn columns(list: &str) -> Result<Vec<Column>, String> {
    list.split(',')
        .map(|word| {
            COLUMNS
                .iter()
                .find(|(_, name)| name.eq_ignore_ascii_case(word))
                .map(|&(c, _)| c)
                .ok_or_else(|| format!("unknown column: {word}"))
        })
        .collect()
}

/// `--nr`: M, M:, :N, M:N, or the older M-N; 0 means "not given".
pub fn range(text: &str) -> Option<(i64, i64)> {
    // A partition number fits BLKPG's int. The reference takes a larger one
    // modulo 2^32 (4294967297 selects partition 1); this refuses it instead.
    let number = |s: &str| {
        if s.is_empty() {
            Some(0)
        } else {
            s.parse::<i64>().ok().filter(|n| n.unsigned_abs() <= i32::MAX as u64)
        }
    };
    if let Some((low, high)) = text.split_once(':') {
        return Some((number(low)?, number(high)?));
    }
    if let Some(at) = text.get(1..).and_then(|rest| rest.find('-')).map(|i| i + 1) {
        return Some((number(&text[..at])?, number(&text[at + 1..])?));
    }
    let n = number(text)?;
    if text.is_empty() {
        return None;
    }
    Some((n, n))
}

/// The range with defaults and negatives counted back from `last`.
pub fn resolve((low, high): (i64, i64), last: i64) -> (i64, i64) {
    let fix = |n: i64| if n < 0 { last + n + 1 } else { n };
    let low = if low == 0 { 1 } else { fix(low) };
    let high = if high == 0 { last } else { fix(high) };
    (low, high)
}

/// One cell of a partition's row.
fn cell(c: Column, e: &Entry, scheme: Scheme, ratio: u64, sector: u64, bytes: bool) -> String {
    match c {
        Column::Nr => e.number.to_string(),
        Column::Start => (e.start * ratio).to_string(),
        Column::End => ((e.start + e.sectors) * ratio).saturating_sub(1).to_string(),
        Column::Sectors => (e.sectors * ratio).to_string(),
        Column::Size => {
            let size = e.sectors * sector;
            if bytes {
                size.to_string()
            } else {
                units::short(size)
            }
        }
        Column::Name => e.name.clone(),
        Column::Uuid => e.uuid.clone(),
        Column::Type => e.kind.clone(),
        Column::Flags => format!("{:#x}", e.flags),
        Column::Scheme => scheme.name().into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Table,
    Raw,
    Pairs,
}

/// A value for -r or -P: each byte outside printable ASCII as `\xNN`, as the
/// reference prints even in a UTF-8 locale (so `é` is `\xc3\xa9`). -r also
/// escapes spaces; -P keeps them inside its quotes but escapes the quote and
/// the backslash.
pub fn escape(v: &str, pairs: bool) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        let plain = if pairs {
            (b' '..0x7f).contains(&b) && b != b'"' && b != b'\\'
        } else {
            (b'!'..0x7f).contains(&b)
        };
        if plain {
            out.push(b as char);
        } else {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out
}

/// The partitions as a padded table, raw lines, or KEY="value" pairs.
pub fn render(rows: &[Vec<String>], cols: &[Column], style: Style, headings: bool) -> String {
    let mut out = String::new();
    match style {
        Style::Pairs => {
            for row in rows {
                let pairs: Vec<_> = cols
                    .iter()
                    .zip(row)
                    .map(|(c, v)| format!("{}=\"{}\"", c.name(), escape(v, true)))
                    .collect();
                out.push_str(&pairs.join(" "));
                out.push('\n');
            }
        }
        Style::Raw => {
            let escape = |v: &str| escape(v, false);
            if headings {
                let names: Vec<_> = cols.iter().map(|c| c.name()).collect();
                out.push_str(&names.join(" "));
                out.push('\n');
            }
            for row in rows {
                let cells: Vec<_> = row.iter().map(|v| escape(v)).collect();
                out.push_str(&cells.join(" "));
                out.push('\n');
            }
        }
        Style::Table => {
            let widths: Vec<usize> = cols
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let data = rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
                    let head = if headings { c.name().len() } else { 0 };
                    let hint = if i + 1 < cols.len() { c.hint() } else { 0 };
                    data.max(head).max(hint)
                })
                .collect();
            let line = |cells: Vec<&str>| {
                let last = cells.len() - 1;
                let mut text = String::new();
                for (i, (v, c)) in cells.iter().zip(cols).enumerate() {
                    let pad = widths[i].saturating_sub(v.chars().count());
                    if c.right() {
                        text.push_str(&" ".repeat(pad));
                        text.push_str(v);
                    } else {
                        text.push_str(v);
                        if i != last {
                            text.push_str(&" ".repeat(pad));
                        }
                    }
                    if i != last {
                        text.push(' ');
                    }
                }
                text.push('\n');
                text
            };
            if headings {
                out.push_str(&line(cols.iter().map(|c| c.name()).collect()));
            }
            for row in rows {
                out.push_str(&line(row.iter().map(String::as_str).collect()));
            }
        }
    }
    out
}

/// The deprecated -l line, in 512-byte sectors, with decimal megabytes.
pub fn list_line(e: &Entry, ratio: u64, sector: u64) -> String {
    let start = e.start * ratio;
    let sectors = e.sectors * ratio;
    format!(
        "# {}: {:9}-{:9} ({:9} sectors, {:6} MB)\n",
        e.number,
        start,
        (start + sectors).saturating_sub(1),
        sectors,
        e.sectors * sector / 1_000_000
    )
}

/// `partition N` or, for a run, `partitions M-N`, as failures are reported.
pub fn runs(numbers: &[u32]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < numbers.len() {
        let mut j = i;
        while j + 1 < numbers.len() && numbers[j + 1] == numbers[j] + 1 {
            j += 1;
        }
        out.push(if i == j {
            format!("partition {}", numbers[i])
        } else {
            format!("partitions {}-{}", numbers[i], numbers[j])
        });
        i = j + 1;
    }
    out
}

/// `path` with its links resolved, or as given when it cannot be resolved.
fn real(path: &OsStr) -> Vec<u8> {
    std::fs::canonicalize(path).map_or_else(|_| path.as_bytes().to_vec(), |p| p.into_os_string().into_vec())
}

/// Whether PARTITION's name begins with DISK's, as /dev/sda1 begins with
/// /dev/sda and /dev/disk0p1 with /dev/disk0, as given or with links
/// resolved, so an alias such as /dev/disk/by-id/...-part1 is judged by the
/// node it names. The stricter checks after this one decide.
fn names_match(part: &OsStr, disk: &OsStr) -> bool {
    part.as_bytes().starts_with(disk.as_bytes()) || real(part).starts_with(&real(disk))
}

/// The kernel's name in `/proc/partitions` (`partitions`) for the device
/// node at `path`, found by its device number.
fn kernel_name(partitions: &[u8], path: &OsStr) -> Option<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    let (major, minor) = bu_mount::device(std::fs::metadata(path).ok()?.rdev());
    let (major, minor) = (major.to_string().into_bytes(), minor.to_string().into_bytes());
    partitions.split(|&b| b == b'\n').find_map(|line| {
        let mut fields = line.split(|b| b.is_ascii_whitespace()).filter(|f| !f.is_empty());
        let (a, b, name) = (fields.next()?, fields.next()?, fields.nth(1)?);
        (a == major && b == minor).then(|| name.to_vec())
    })
}

/// Whether the kernel agrees that `part` is partition `n` of `disk`. A
/// node's name can mislead (a bind mount of another disk's node keeps the
/// name it is mounted on), so where the kernel lists the devices their own
/// names decide. Where it lists neither, the names given decide, unless
/// `strict`: a change to the kernel's list needs the kernel's word.
fn same_disk(partitions: Option<&[u8]>, part: &OsStr, disk: &OsStr, n: u32, strict: bool) -> bool {
    let Some(partitions) = partitions else { return !strict };
    match (kernel_name(partitions, part), kernel_name(partitions, disk)) {
        (Some(p), Some(d)) => list::split_partition(&p).is_some_and(|(whole, k)| whole == d && k == n),
        (None, None) => !strict,
        _ => false,
    }
}

/// The partition numbers the kernel lists for the open disk `disk`, or None
/// when the kernel's list cannot be read or does not list the disk.
fn kernel_partitions(disk: &File) -> Option<Vec<u32>> {
    use std::os::unix::fs::MetadataExt;
    let device = disk.metadata().ok()?.rdev();
    let data = std::fs::read("/proc/partitions").ok()?;
    partitions_of(&data, device)
}

/// The partition numbers `partitions` (/proc/partitions) lists for the
/// disk with device number `device`. The kernel's name for that number
/// decides, not the name of the node it was opened by, which may be any
/// (a node made with mknod, or a bind mount).
fn partitions_of(partitions: &[u8], device: u64) -> Option<Vec<u32>> {
    let (major, minor) = bu_mount::device(device);
    let (major, minor) = (major.to_string().into_bytes(), minor.to_string().into_bytes());
    let rows: Vec<Vec<&[u8]>> = partitions
        .split(|&b| b == b'\n')
        .map(|line| line.split(|b| b.is_ascii_whitespace()).filter(|f| !f.is_empty()).collect())
        .filter(|fields: &Vec<&[u8]>| fields.len() >= 4)
        .collect();
    let name = rows.iter().find(|f| f[0] == major && f[1] == minor)?[3];
    let mut numbers: Vec<u32> = rows
        .iter()
        .filter_map(|f| list::split_partition(f[3]))
        .filter(|(d, _)| d == name)
        .map(|(_, n)| n)
        .collect();
    numbers.sort_unstable();
    Some(numbers)
}

/// The partitions -a, -d, and -u act on: the range given, with its defaults
/// and negatives resolved against `last`, the highest number on the disk or
/// in the kernel's list, and capped there when either list was read
/// (`known`). A reversed range is refused, but the default selection of a
/// disk known to have no partitions left is empty, so repeating -d succeeds.
fn selection(given: (i64, i64), last: i64, known: bool) -> Result<(i64, i64), String> {
    let (low, high) = resolve(given, last);
    if given == (0, 0) && last == 0 && known {
        return Ok((1, 0));
    }
    if low > high {
        return Err(format!("specified range <{low}:{high}> does not make sense"));
    }
    // No partition is listed past `last`, on the disk or by the kernel. When
    // neither list could be read, the range stays as the user gave it, so
    // an explicit -d --nr is still tried rather than skipped in silence.
    Ok((low.max(1), if known { high.min(last) } else { high }))
}

/// The byte offset and length BLKPG is given for a partition. An MBR
/// extended partition holds the logical ones, so the kernel is told only of
/// its first 1024 bytes, as the reference passes (observed with strace); a
/// full span would overlap every logical partition.
pub fn kernel_span(e: &Entry, dos: bool, sector: u64) -> (i64, i64) {
    let start = (e.start * sector) as i64;
    let extended = dos && e.number <= 4 && matches!(e.kind.as_str(), "0x5" | "0xf" | "0x85");
    let length = if extended { 1024.max(sector).min(e.sectors * sector) } else { e.sectors * sector };
    (start, length as i64)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Show,
    Raw,
    Pairs,
    List,
    Add,
    Delete,
    Update,
}

struct Request {
    mode: Mode,
    columns: Vec<Column>,
    bytes: bool,
    headings: bool,
    verbose: bool,
    scheme: Option<Option<Scheme>>,
    sector: Option<u64>,
    range: Option<(i64, i64)>,
}

fn fail(diag: &Diagnostics, disk: &OsStr, why: impl std::fmt::Display) -> ExitCode {
    diag.plain_operand(disk, why)
}

/// Read the table from `f`, a disk image or block device.
fn table(f: &mut File, block: bool, r: &Request) -> io::Result<(Listing, u64)> {
    let sector = match (r.sector, block) {
        (Some(s), _) => s,
        (None, true) => Block::Sector.apply(f.as_fd())?.max(512),
        (None, false) => 512,
    };
    let size = if block { Block::Size.apply(f.as_fd())? } else { f.metadata()?.len() };
    let unread = || io::Error::other("failed to read partition table");
    let only = match r.scheme {
        Some(None) => return Err(unread()),
        Some(s) => s,
        None => None,
    };
    let listing = list::read(f, sector, size / sector, only)
        .map_err(|_| unread())?
        .ok_or_else(unread)?;
    Ok((listing, sector))
}

fn show(diag: &Diagnostics, disk: &OsStr, r: &Request, only: Option<u32>) -> ExitCode {
    let mut f = match File::open(disk) {
        Ok(f) if f.metadata().is_ok_and(|m| !m.is_dir()) => f,
        _ => return fail(diag, disk, "failed to initialize blkid prober"),
    };
    let block = f.metadata().is_ok_and(|m| m.file_type().is_block_device());
    let (listing, sector) = match table(&mut f, block, r) {
        Ok(t) => t,
        Err(e) => return fail(diag, disk, e),
    };
    let last = listing.entries.iter().map(|e| e.number).max().unwrap_or(0);
    let (low, high) = match only {
        Some(n) => (i64::from(n), i64::from(n)),
        None => resolve(r.range.unwrap_or((0, 0)), i64::from(last)),
    };
    let chosen: Vec<&Entry> = listing
        .entries
        .iter()
        .filter(|e| (low..=high).contains(&i64::from(e.number)))
        .collect();
    let ratio = (sector / 512).max(1);
    let text = if r.mode == Mode::List {
        chosen.iter().map(|e| list_line(e, ratio, sector)).collect()
    } else {
        if chosen.is_empty() {
            return ExitCode::SUCCESS;
        }
        let rows: Vec<Vec<String>> = chosen
            .iter()
            .map(|e| r.columns.iter().map(|&c| cell(c, e, listing.scheme, ratio, sector, r.bytes)).collect())
            .collect();
        let style = match r.mode {
            Mode::Raw => Style::Raw,
            Mode::Pairs => Style::Pairs,
            _ => Style::Table,
        };
        render(&rows, &r.columns, style, r.headings)
    };
    let mut out = bu_sys::Stdout;
    diag.finish(out.write_all(text.as_bytes()), 0)
}

/// -a, -d, and -u on a whole disk.
fn change(diag: &Diagnostics, disk: &OsStr, partition: Option<&OsStr>, r: &Request, only: Option<u32>) -> ExitCode {
    let name = disk.as_bytes();
    let meta = match std::fs::metadata(disk) {
        Ok(m) => m,
        Err(e) => return fail(diag, disk, bu_diag::file_error(&e)),
    };
    let regular = meta.is_file();
    if !regular && !meta.file_type().is_block_device() {
        return fail(diag, disk, "not a block device");
    }
    match (r.mode, regular) {
        (Mode::Delete, true) => return fail(diag, disk, "cannot delete partitions"),
        (Mode::Add, true) => {
            return fail(diag, disk, "cannot set up a loop device: Operation not supported")
        }
        _ => {}
    }
    let mut f = match File::open(disk) {
        Ok(f) => f,
        Err(e) => {
            return diag.error(
                format_args!("cannot open {}: {}", disk.to_string_lossy(), bu_diag::file_error(&e)),
                1,
            )
        }
    };
    let given = r.range.unwrap_or_else(|| only.map_or((0, 0), |n| (i64::from(n), i64::from(n))));
    let mut out = bu_sys::Stdout;
    if r.verbose {
        let _ = out.write_all(b"partition: ");
        let _ = out.write_all(partition.map_or(&b"none"[..], OsStr::as_bytes));
        let _ = out.write_all(b", disk: ");
        let _ = out.write_all(name);
        let _ = writeln!(out, ", lower: {}, upper: {}", given.0, given.1);
    }
    let kernel = kernel_partitions(&f);
    let listing = if r.mode == Mode::Delete {
        None
    } else {
        match table(&mut f, !regular, r) {
            Ok(t) => {
                if r.verbose {
                    let _ = out.write_all(name);
                    let _ = writeln!(out, ": partition table type '{}' detected", t.0.scheme.name());
                }
                Some(t)
            }
            Err(e) => return fail(diag, disk, e),
        }
    };
    let on_disk = listing.as_ref().map_or(0, |(l, _)| l.entries.iter().map(|e| e.number).max().unwrap_or(0));
    let listed = kernel.as_ref().and_then(|k| k.last().copied()).unwrap_or(0);
    let last = i64::from(on_disk.max(listed));
    if r.verbose && r.mode == Mode::Add {
        let _ = writeln!(out, "range recount: max partno={last}, lower={}, upper={}", given.0, given.1);
    }
    let (low, high) = match selection(given, last, listing.is_some() || kernel.is_some()) {
        Ok(range) => range,
        Err(why) => return diag.error(why, 1),
    };
    let sector = listing.as_ref().map_or(512, |(_, s)| *s);
    let dos = listing.as_ref().is_some_and(|(l, _)| l.scheme == Scheme::Dos);
    let entries: &[Entry] = listing.as_ref().map_or(&[], |(l, _)| &l.entries);
    let mut failed = Vec::new();
    let report = |out: &mut bu_sys::Stdout, n: u32, what: &str| {
        if r.verbose {
            let _ = out.write_all(name);
            let _ = writeln!(out, ": partition #{n} {what}");
        }
    };
    let warn = |n: u32, doing: &str, e: &io::Error| {
        if r.verbose {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"partx: ");
            let _ = err.write_all(name);
            let _ = writeln!(err, ": {doing} partition #{n} failed: {}", bu_diag::file_error(e));
        }
    };
    for n in low..=high {
        let n = n as u32;
        let entry = entries.iter().find(|e| e.number == n);
        let span = entry.map(|e| kernel_span(e, dos, sector));
        let number = n as i32;
        match r.mode {
            Mode::Delete => match storage::partition(&f, Partition::Delete, number, 0, 0) {
                Ok(()) => report(&mut out, n, "removed"),
                Err(e) if e.raw_os_error() == Some(ENXIO) => {}
                Err(e) => {
                    warn(n, "deleting", &e);
                    failed.push(n);
                }
            },
            Mode::Add => {
                let Some((start, length)) = span else { continue };
                match storage::partition(&f, Partition::Add, number, start, length) {
                    Ok(()) => report(&mut out, n, "added"),
                    Err(e) => {
                        warn(n, "adding", &e);
                        failed.push(n);
                    }
                }
            }
            _ => {
                let removed = storage::partition(&f, Partition::Delete, number, 0, 0);
                let Some((start, length)) = span else {
                    match removed {
                        Ok(()) => report(&mut out, n, "removed"),
                        Err(e) if e.raw_os_error() == Some(ENXIO) => {}
                        Err(e) => {
                            warn(n, "deleting", &e);
                            failed.push(n);
                        }
                    }
                    continue;
                };
                let result = match removed {
                    Err(e) if e.raw_os_error() == Some(EBUSY) => {
                        storage::partition(&f, Partition::Resize, number, start, length)
                    }
                    Ok(()) => storage::partition(&f, Partition::Add, number, start, length),
                    Err(e) if e.raw_os_error() == Some(ENXIO) => {
                        storage::partition(&f, Partition::Add, number, start, length)
                    }
                    Err(e) => Err(e),
                };
                match result {
                    Ok(()) => report(&mut out, n, "added"),
                    Err(e) => {
                        warn(n, "updating", &e);
                        failed.push(n);
                    }
                }
            }
        }
    }
    drop(f);
    let doing = match r.mode {
        Mode::Add => "adding",
        Mode::Delete => "deleting",
        _ => "updating",
    };
    for run in runs(&failed) {
        let _ = diag.plain_operand(disk, format_args!("error {doing} {run}"));
    }
    ExitCode::from(u8::from(!failed.is_empty()))
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("partx");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut r = Request {
        mode: Mode::Show,
        columns: COLUMNS[..7].iter().map(|&(c, _)| c).collect(),
        bytes: false,
        headings: true,
        verbose: false,
        scheme: None,
        sector: None,
        range: None,
    };
    let mut modes = 0;
    let mut output = None;
    for o in &parsed.options {
        let value = o.value.map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
        let mode = match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "list-types" => {
                let text: String = TYPES.iter().map(|t| format!("{t}\n")).collect();
                return diag.finish(bu_sys::Stdout.write_all(text.as_bytes()), 0);
            }
            "add" => Some(Mode::Add),
            "delete" => Some(Mode::Delete),
            "list" => Some(Mode::List),
            "pairs" => Some(Mode::Pairs),
            "raw" => Some(Mode::Raw),
            "show" => Some(Mode::Show),
            "update" => Some(Mode::Update),
            _ => None,
        };
        if let Some(mode) = mode {
            if modes > 0 && mode != r.mode {
                return diag.error(
                    "mutually exclusive arguments: --pairs --add --delete --list --raw --show --update",
                    1,
                );
            }
            modes += 1;
            r.mode = mode;
            continue;
        }
        match o.name {
            "bytes" => r.bytes = true,
            "noheadings" => r.headings = false,
            "verbose" => r.verbose = true,
            "output" => output = Some(value),
            "output-all" => output = Some("NR,START,END,SECTORS,SIZE,NAME,UUID,TYPE,FLAGS,SCHEME".into()),
            "nr" => match range(&value) {
                Some(range) => r.range = Some(range),
                None => return diag.error("failed to parse --nr <M-N> range", 1),
            },
            "type" => {
                r.scheme = Some(match value.as_str() {
                    "dos" => Some(Scheme::Dos),
                    "gpt" | "PMBR" => Some(Scheme::Gpt),
                    _ => None,
                })
            }
            _ => match value.parse::<u64>() {
                Ok(n) if n >= 512 && n.is_power_of_two() => r.sector = Some(n),
                _ => {
                    return diag.error(format_args!("invalid sector size argument: '{value}'"), 1)
                }
            },
        }
    }
    if let Some(list) = output {
        match columns(&list) {
            Ok(c) => r.columns = c,
            Err(why) => return diag.error(why, 1),
        }
    }
    let (partition, disk): (Option<&OsStr>, &OsStr) = match parsed.operands[..] {
        [disk] => (None, disk),
        [part, disk] if part == "-" => (None, disk),
        [part, disk] => (Some(part), disk),
        _ => return diag.usage("bad usage", 1),
    };
    if let Err(e) = std::fs::metadata(disk) {
        let mut err = io::stderr().lock();
        let _ = err.write_all(b"partx: stat of ");
        let _ = err.write_all(disk.as_bytes());
        let _ = writeln!(err, " failed: {}", bu_diag::file_error(&e));
        return ExitCode::FAILURE;
    }
    // A single operand may itself be a partition of an existing disk. Its
    // disk comes from the device's own name, with links resolved, so an
    // alias such as /dev/disk/by-id/...-part1 or a symbolic link named like
    // another disk's partition finds the disk it really belongs to.
    let (partition, disk) = match partition {
        None if parsed.operands.len() == 1 => match list::split_partition(&real(disk)) {
            Some((whole, _))
                if [disk, OsStr::from_bytes(&whole)].iter().all(|p| {
                    std::fs::metadata(p).is_ok_and(|m| m.file_type().is_block_device())
                }) =>
            {
                (Some(disk), OsStr::from_bytes(&whole).to_owned())
            }
            _ => (None, disk.to_owned()),
        },
        other => (other, disk.to_owned()),
    };
    let only = match partition {
        None => None,
        Some(part) => {
            if !names_match(part, &disk) {
                return diag.error("partition and disk name do not match", 1);
            }
            if r.range.is_some() {
                return diag.error("--nr and <partition> are mutually exclusive", 1);
            }
            let block = |p: &OsStr| std::fs::metadata(p).is_ok_and(|m| m.file_type().is_block_device());
            match list::split_partition(&real(part)) {
                // The prefix alone would let /dev/sdaa1 name a partition of
                // /dev/sda, so the name less its number must be the disk;
                // both are compared with links resolved, so a link named
                // like the disk's partition cannot stand for another disk's.
                Some((whole, n)) if block(part) => {
                    // -a, -d, and -u act only once the kernel's own list
                    // confirms the pair; without it (no /proc) they refuse.
                    let changing = matches!(r.mode, Mode::Add | Mode::Delete | Mode::Update);
                    let partitions = match std::fs::read("/proc/partitions") {
                        Ok(data) => Some(data),
                        Err(e) if changing => {
                            return diag.error(
                                format_args!("cannot check the partition's disk: /proc/partitions: {}", bu_diag::file_error(&e)),
                                1,
                            )
                        }
                        Err(_) => None,
                    };
                    if !block(&disk)
                        || whole != real(&disk)
                        || !same_disk(partitions.as_deref(), part, &disk, n, changing)
                    {
                        return diag.error("partition and disk name do not match", 1);
                    }
                    Some(n)
                }
                _ => return diag.plain_operand(part, "failed to get partition number"),
            }
        }
    };
    match r.mode {
        Mode::Add | Mode::Delete | Mode::Update => change(&diag, &disk, partition, &r, only),
        _ => show(&diag, &disk, &r, only),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(number: u32, start: u64, sectors: u64, kind: &str, uuid: &str, name: &str, flags: u64) -> Entry {
        Entry {
            number,
            start,
            sectors,
            kind: kind.into(),
            uuid: uuid.into(),
            name: name.into(),
            flags,
        }
    }

    #[test]
    fn ranges() {
        assert_eq!(range("2"), Some((2, 2)));
        assert_eq!(range("2:"), Some((2, 0)));
        assert_eq!(range(":2"), Some((0, 2)));
        assert_eq!(range("-1"), Some((-1, -1)));
        assert_eq!(range("-2:-1"), Some((-2, -1)));
        assert_eq!(range("1-2"), Some((1, 2)));
        assert_eq!(range("x"), None);
        assert_eq!(range(""), None);
        assert_eq!(range("4294967297"), None);
        assert_eq!(range("1:2147483648"), None);
        assert_eq!(range("-2147483647"), Some((-2147483647, -2147483647)));
        assert_eq!(resolve((0, 0), 3), (1, 3));
        assert_eq!(resolve((-2, -1), 3), (2, 3));
        assert_eq!(resolve((0, 0), 0), (1, 0));
    }

    #[test]
    fn failures_group_into_runs() {
        assert_eq!(runs(&[1, 2, 3]), ["partitions 1-3"]);
        assert_eq!(runs(&[1, 3, 4]), ["partition 1", "partitions 3-4"]);
    }

    // A disk with a logical partition: the -l line and the default table
    // (the reference's layout, captured for the primary partitions).
    #[test]
    fn layouts() {
        let rows = [
            entry(1, 2048, 4096, "0x83", "0badcafe-01", "", 0x80),
            entry(5, 8192, 3000, "0x83", "0badcafe-05", "", 0),
        ];
        assert_eq!(
            list_line(&rows[0], 1, 512),
            "# 1:      2048-     6143 (     4096 sectors,      2 MB)\n"
        );
        let cols = columns("NR,START,END,SECTORS,SIZE,NAME,UUID").unwrap();
        let cells: Vec<Vec<String>> = rows
            .iter()
            .map(|e| cols.iter().map(|&c| cell(c, e, Scheme::Dos, 1, 512, false)).collect())
            .collect();
        assert_eq!(
            render(&cells, &cols, Style::Table, true),
            "NR START   END SECTORS SIZE NAME UUID\n 1  2048  6143    4096   2M      0badcafe-01\n 5  8192 11191    3000 1.5M      0badcafe-05\n"
        );
        assert_eq!(columns("nr,bogus"), Err("unknown column: bogus".into()));
    }

    #[test]
    fn extended_partitions_reach_the_kernel_as_1024_bytes() {
        // Observed: partx -a gave BLKPG start=524288 length=1024 for an
        // extended partition at sector 1024 spanning 6144 sectors.
        let extended = entry(2, 1024, 6144, "0x5", "", "", 0);
        assert_eq!(kernel_span(&extended, true, 512), (524288, 1024));
        let logical = entry(5, 1088, 1024, "0x83", "", "", 0);
        assert_eq!(kernel_span(&logical, true, 512), (557056, 524288));
        assert_eq!(kernel_span(&extended, false, 512), (524288, 3145728));
    }

    #[test]
    fn raw_and_pairs_escape_as_the_reference() {
        // Observed: a GPT name "café x" in a UTF-8 locale.
        assert_eq!(escape("café x", false), "caf\\xc3\\xa9\\x20x");
        assert_eq!(escape("café x", true), "caf\\xc3\\xa9 x");
    }

    // Two character devices stand in for a partition and a disk; the
    // kernel's list names them by their device numbers.
    #[test]
    fn the_kernel_names_decide_which_disk() {
        use std::os::unix::fs::MetadataExt;
        let (part, disk) = (OsStr::new("/dev/null"), OsStr::new("/dev/zero"));
        let number = |p: &OsStr| bu_mount::device(std::fs::metadata(p).unwrap().rdev());
        let ((pa, pi), (da, di)) = (number(part), number(disk));
        let list = |p: &str, d: &str| format!("major minor  #blocks  name\n\n {pa} {pi} 8 {p}\n {da} {di} 9 {d}\n");
        assert_eq!(kernel_name(list("sdb1", "sda").as_bytes(), part), Some(b"sdb1".to_vec()));
        assert!(same_disk(Some(list("sda1", "sda").as_bytes()), part, disk, 1, true));
        // A node named like sda1 that is really sdb1 is refused.
        assert!(!same_disk(Some(list("sdb1", "sda").as_bytes()), part, disk, 1, true));
        assert!(!same_disk(Some(list("sda2", "sda").as_bytes()), part, disk, 1, true));
        assert!(!same_disk(Some(format!(" {da} {di} 9 sda\n").as_bytes()), part, disk, 1, true));
        assert!(same_disk(Some(b"major minor  #blocks  name\n"), part, disk, 1, false));
        assert!(same_disk(None, part, disk, 1, false));
        // A change needs the kernel to list both.
        assert!(!same_disk(Some(b"major minor  #blocks  name\n"), part, disk, 1, true));
        assert!(!same_disk(None, part, disk, 1, true));
    }

    // A node whose own name is not the kernel's (here /dev/zero, listed as
    // sda) still finds the kernel's partitions of that disk.
    #[test]
    fn the_kernel_list_follows_the_disks_device_number() {
        let disk = OsStr::new("/dev/zero");
        let (major, minor) = {
            use std::os::unix::fs::MetadataExt;
            bu_mount::device(std::fs::metadata(disk).unwrap().rdev())
        };
        let list = format!(
            "major minor  #blocks  name\n\n {major} {minor} 9 sda\n 8 1 4 sda1\n 8 2 4 sda2\n 8 17 4 sdb1\n"
        );
        let device = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(disk).unwrap().rdev()
        };
        assert_eq!(partitions_of(list.as_bytes(), device), Some(vec![1, 2]));
        // A disk the kernel does not list leaves the range as given.
        assert_eq!(partitions_of(b"major minor  #blocks  name\n\n 8 1 4 sda1\n", device), None);
    }

    #[test]
    fn selections() {
        // -d on a disk with nothing left to remove succeeds with nothing to do.
        assert_eq!(selection((0, 0), 0, true), Ok((1, 0)));
        assert!(selection((0, 0), 0, false).is_err());
        assert_eq!(selection((0, 0), 3, true), Ok((1, 3)));
        assert_eq!(selection((2, 0), 3, true), Ok((2, 3)));
        assert_eq!(selection((1, 9), 3, true), Ok((1, 3)));
        assert_eq!(selection((1, 9), 0, false), Ok((1, 9)));
        assert_eq!(selection((3, 1), 5, true), Err("specified range <3:1> does not make sense".into()));
        assert_eq!(selection((-1, 2), 5, true), Err("specified range <5:2> does not make sense".into()));
    }

    // An alias such as /dev/disk/by-id/...-part1 names the partition by a
    // link; with its links resolved it is the disk's partition.
    #[test]
    fn names_match_through_links() {
        let dir = std::env::temp_dir().join(format!("partx-alias-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("sda"), "").unwrap();
        std::fs::write(dir.join("sda1"), "").unwrap();
        std::fs::write(dir.join("sdb"), "").unwrap();
        std::os::unix::fs::symlink(dir.join("sda1"), dir.join("by-id-part1")).unwrap();
        let path = |name: &str| dir.join(name).into_os_string();
        assert!(names_match(&path("sda1"), &path("sda")));
        assert!(names_match(&path("by-id-part1"), &path("sda")));
        assert!(!names_match(&path("by-id-part1"), &path("sdb")));
        assert!(!names_match(&path("sda1"), &path("sdb")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
