//! mkswap(8): set up a swap area on a file or a disk node, writing the header
//! that swapon(2) reads (`bu_swap`).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_swap::{Found, Header, HEADER, MIN_PAGES};
use bu_uuid::Uuid;
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    process::ExitCode,
    time::{Duration, SystemTime},
};

const NAME: &str = "mkswap";
const HELP: &str = "Usage: mkswap [options] device [size]
Set up a Linux swap area.

  -c, --check               check the device for unreadable pages first
  -f, --force               allow a size larger than the device, and erase
                            the boot sectors of a partitioned device
  -p, --pagesize SIZE       use pages of SIZE bytes, not the system's
  -L, --label LABEL         label the area (at most 15 bytes)
  -v, --swapversion NUM     the header version; only 1 is supported
  -U, --uuid UUID           the area's UUID: a UUID, clear, random, or time
  -e, --endianness WHICH    byte order of the header: native, little, or big
  -o, --offset OFFSET       start the area OFFSET bytes into the device
  -s, --size SIZE           with --file, the new file's size
  -F, --file                create the file first (mode 0600)
  -q, --quiet               print only errors
      --verbose             list each hole of a swap file
      --lock[=MODE]         lock the device: yes, no, or nonblock
  -h, --help                show this help and exit
  -V, --version             show the version and exit

SIZE is the number of KiB to use, by default the whole device. OFFSET and
the --size SIZE take K, M, G, and T suffixes.
";

/// What the command asks of the system beyond its file.
pub trait System {
    /// The system's page size in bytes.
    fn page_size(&self) -> u64;
    /// Fill `buf` with random bytes.
    fn random(&mut self, buf: &mut [u8]) -> io::Result<()>;
    /// The time since the Unix epoch.
    fn now(&self) -> Duration;
    /// -F has created `path` and is about to format it. Nothing happens
    /// here on a real system; the tests move the file meanwhile.
    fn created(&mut self, _path: &Path) {}
}

struct Host;
impl System for Host {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
    fn page_size(&self) -> u64 {
        match bu_sys::configuration::system(30) {
            Ok(Some(n @ 1..)) => n as u64,
            _ => 4096,
        }
    }
    // Breenix's user page size on both architectures.
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    fn page_size(&self) -> u64 {
        4096
    }
    fn random(&mut self, buf: &mut [u8]) -> io::Result<()> {
        bu_sys::random_bytes(buf).map(|_| ())
    }
    fn now(&self) -> Duration {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default()
    }
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
use bu_sys::seek_extent;
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn seek_extent(_: &File, _: u64, _: bool) -> io::Result<Option<u64>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lock {
    No,
    Yes,
    Nonblock,
}

fn lock_mode(value: Option<&OsStr>) -> Option<Lock> {
    match value.map(OsStr::as_bytes) {
        None | Some(b"yes" | b"1") => Some(Lock::Yes),
        Some(b"no" | b"0") => Some(Lock::No),
        Some(b"nonblock") => Some(Lock::Nonblock),
        _ => None,
    }
}

/// A size the way the reference prints one: the largest binary unit the
/// value reaches, with one rounded decimal when it is not whole.
fn human(bytes: u64) -> String {
    let units = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let Some(step) = (0..units.len()).rev().find(|&i| bytes >> (10 * (i + 1)) > 0) else {
        return format!("{bytes} B");
    };
    let shift = 10 * (step as u32 + 1);
    let unit = 1u128 << shift;
    let mut whole = u128::from(bytes) >> shift;
    let mut tenth = ((u128::from(bytes) & (unit - 1)) * 10 + unit / 2) / unit;
    if tenth == 10 {
        whole += 1;
        tenth = 0;
    }
    if tenth == 0 {
        format!("{whole} {}", units[step])
    } else {
        format!("{whole}.{tenth} {}", units[step])
    }
}

struct Options<'a> {
    check: bool,
    force: bool,
    quiet: bool,
    verbose: bool,
    create: bool,
    page_size: u64,
    label: Option<&'a OsStr>,
    version: Option<&'a OsStr>,
    uuid: Option<&'a OsStr>,
    endianness: Option<&'a OsStr>,
    offset: u64,
    size: Option<u64>,
    lock: Lock,
}

/// Report a problem and give the exit status 1.
macro_rules! fail {
    ($err:expr, $($arg:tt)*) => {{
        let _ = writeln!($err, "{NAME}: {}", format_args!($($arg)*));
        return 1;
    }};
}

fn usage(err: &mut dyn Write, reason: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    1
}

pub fn run(args: &[OsString], system: &mut dyn System, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("check", Some('c'), Flag),
        Spec::new("force", Some('f'), Flag),
        Spec::new("pagesize", Some('p'), Required),
        Spec::new("label", Some('L'), Required),
        Spec::new("swapversion", Some('v'), Required),
        Spec::new("uuid", Some('U'), Required),
        Spec::new("endianness", Some('e'), Required),
        Spec::new("offset", Some('o'), Required),
        Spec::new("size", Some('s'), Required),
        Spec::new("file", Some('F'), Flag),
        Spec::new("quiet", Some('q'), Flag),
        Spec::new("verbose", None, Flag),
        Spec::new("lock", None, Optional),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let environment_lock = std::env::var_os("LOCK_BLOCK_DEVICE");
    let mut o = Options {
        check: false,
        force: false,
        quiet: false,
        verbose: false,
        create: false,
        page_size: 0,
        label: None,
        version: None,
        uuid: None,
        endianness: None,
        offset: 0,
        size: None,
        lock: environment_lock.as_deref().and_then(|v| lock_mode(Some(v))).unwrap_or(Lock::No),
    };
    // Options act in order, as getopt(3) hands them over, so a bad value
    // stops the command before any later option is read.
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "check" => o.check = true,
            "force" => o.force = true,
            "file" => o.create = true,
            "quiet" => o.quiet = true,
            "verbose" => o.verbose = true,
            "label" => o.label = Some(value),
            "swapversion" => o.version = Some(value),
            "uuid" => o.uuid = Some(value),
            "endianness" => o.endianness = Some(value),
            "pagesize" => match bu_intarg::decimal(value, 0, u32::MAX.into()) {
                Ok(n) => o.page_size = n as u64,
                Err(bad) => fail!(err, "{}", bu_intarg::message("parsing page size failed", value, bad)),
            },
            "offset" => match bu_intarg::size(value) {
                Ok(n) => o.offset = n,
                Err(bad) => fail!(err, "{}", bu_intarg::message("Invalid offset", value, bad)),
            },
            "size" => match bu_intarg::size(value) {
                Ok(n) => o.size = Some(n),
                Err(bu_intarg::Bad::Range) => {
                    fail!(err, "{}", bu_intarg::message("Invalid size", value, bu_intarg::Bad::Range))
                }
                Err(bu_intarg::Bad::Invalid) => {
                    fail!(err, "Invalid size: '{}': Invalid argument", value.to_string_lossy())
                }
            },
            "lock" => match lock_mode(option.value) {
                Some(mode) => o.lock = mode,
                None => fail!(err, "unsupported lock mode: {}", value.to_string_lossy()),
            },
            _ => {}
        }
    }
    if let Err(reason) = result {
        return usage(err, reason.to_string_lossy());
    }
    if let Some(version) = o.version {
        if bu_intarg::decimal(version, 0, i64::MAX) != Ok(1) {
            fail!(err, "swapspace version {} is not supported", version.to_string_lossy());
        }
    }
    let big_endian = match o.endianness.map(OsStr::as_bytes) {
        None | Some(b"native") => cfg!(target_endian = "big"),
        Some(b"little") => false,
        Some(b"big") => true,
        Some(_) => fail!(
            err,
            "invalid endianness {} is not supported",
            o.endianness.unwrap_or_default().to_string_lossy()
        ),
    };
    let device = match parsed.operands[..] {
        [] => return usage(err, "error: Nowhere to set up swap on?"),
        [device] | [device, _] => Path::new(device),
        _ => return usage(err, "only one device argument is currently supported"),
    };
    let blocks = match parsed.operands.get(1) {
        None => 0,
        Some(arg) => match bu_intarg::decimal(arg, 0, i64::MAX) {
            Ok(n) => n as u64,
            Err(bad) => fail!(err, "{}", bu_intarg::message("invalid block count argument", arg, bad)),
        },
    };
    let system_page = system.page_size();
    let page_size = if o.page_size == 0 {
        system_page
    } else {
        if o.page_size < 2048 || !o.page_size.is_power_of_two() {
            fail!(err, "Bad user-specified page size {}", o.page_size);
        }
        if o.page_size != system_page && !o.quiet {
            let _ = writeln!(
                err,
                "{NAME}: Using user-specified page size {}, instead of the system value {system_page}",
                o.page_size
            );
        }
        o.page_size
    };
    let uuid = match o.uuid.map(OsStr::as_bytes) {
        Some(b"clear") => Uuid([0; 16]),
        Some(b"time") => {
            let mut random = [0; 16];
            if let Err(e) = system.random(&mut random) {
                fail!(err, "cannot generate a UUID: {}", bu_diag::file_error(&e));
            }
            Uuid::v1(system.now(), random)
        }
        None | Some(b"random") => {
            let mut random = [0; 16];
            if let Err(e) = system.random(&mut random) {
                fail!(err, "cannot generate a UUID: {}", bu_diag::file_error(&e));
            }
            Uuid::v4(random)
        }
        Some(text) => match Uuid::parse(text) {
            Some(uuid) => uuid,
            None => fail!(err, "error: parsing UUID failed"),
        },
    };
    let shown = device.display();
    // The reference reports an existing file under -F this way, with
    // ENOENT's text, and leaves the file alone.
    let existing = |err: &mut dyn Write| {
        let _ = writeln!(err, "{NAME}: cannot set permissions on swap file {shown}: No such file or directory");
        1
    };
    let (mut file, block) = if o.create {
        // -F only ever formats the file it creates, and without -s it
        // creates none: an existing file is refused, a missing one is
        // not opened.
        let Some(size) = o.size else {
            if fs::symlink_metadata(device).is_ok() {
                return existing(err);
            }
            fail!(err, "cannot open {shown}: No such file or directory");
        };
        match create(device, size) {
            Ok(file) => {
                system.created(device);
                (file, false)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return existing(err),
            Err(e) => fail!(err, "cannot create swap file {shown}: {}", bu_diag::file_error(&e)),
        }
    } else {
        let before = match fs::metadata(device) {
            Ok(meta) => meta,
            Err(e) => fail!(err, "cannot open {shown}: {}", bu_diag::file_error(&e)),
        };
        let kind = before.file_type();
        let block = kind.is_block_device();
        if !block && !kind.is_file() {
            fail!(err, "cannot determine size of {shown}: Block device required");
        }
        match open_checked(device, &before) {
            Ok(file) => (file, block),
            Err(e) => fail!(err, "cannot open {shown}: {}", bu_diag::file_error(&e)),
        }
    };
    if o.lock != Lock::No {
        if let Err(e) = lock(&file, o.lock) {
            fail!(err, "{shown}: cannot lock the device: {}", bu_diag::file_error(&e));
        }
    }
    let meta = match file.metadata() {
        Ok(meta) => meta,
        Err(e) => fail!(err, "cannot determine size of {shown}: {}", bu_diag::file_error(&e)),
    };
    let size = if block { device_size(&file) } else { Ok(meta.len()) };
    let size = match size {
        Ok(size) => size,
        Err(e) => fail!(err, "cannot determine size of {shown}: {}", bu_diag::file_error(&e)),
    };
    if o.offset >= size {
        fail!(err, "error: offset larger than file size");
    }
    let device_pages = (size - o.offset) / page_size;
    let mut pages = device_pages;
    if blocks != 0 {
        let wanted = (u128::from(blocks) * 1024 / u128::from(page_size)) as u64;
        if wanted > device_pages && !o.force {
            fail!(
                err,
                "error: size {} KiB is larger than device size {} KiB",
                u128::from(wanted) * u128::from(page_size) / 1024,
                u128::from(device_pages) * u128::from(page_size) / 1024
            );
        }
        pages = wanted;
    }
    if pages < MIN_PAGES {
        fail!(err, "error: swap area needs to be at least {} KiB", MIN_PAGES * page_size / 1024);
    }
    let Ok(last_page) = u32::try_from(pages - 1) else {
        fail!(err, "error: swap area too large: at most {} pages", u64::from(u32::MAX) + 1);
    };
    let quiet = o.quiet;
    let warn = |err: &mut dyn Write, text: std::fmt::Arguments| {
        if !quiet {
            let _ = writeln!(err, "{NAME}: {text}");
        }
    };
    if o.check {
        if block {
            if let Err((page, e)) = check(&mut file, o.offset, pages, page_size) {
                fail!(err, "{shown}: cannot read page {page}: {}", bu_diag::file_error(&e));
            }
        } else {
            warn(err, format_args!("warning: checking bad blocks from swap file is not supported: {shown}"));
        }
    }
    if !block && meta.permissions().mode() & 0o077 != 0 {
        let mode = meta.permissions().mode() & 0o7777;
        warn(err, format_args!("{shown}: insecure permissions {mode:04o}, fix with: chmod 0600 {shown}"));
    }
    if !block && !o.quiet {
        let holes = holes(&file, size);
        if !holes.is_empty() {
            let _ = write!(
                err,
                "\n{NAME}: {shown} contains holes or other unsupported extents.\n        \
                 This swap file can be rejected by kernel on swap activation!\n"
            );
            if o.verbose {
                let _ = writeln!(err);
                for hole in holes {
                    let _ = writeln!(err, " - hole detected at offset {hole}");
                }
                let _ = writeln!(err);
            } else {
                let _ = write!(err, "        Use --verbose for more details.\n\n");
            }
        }
    }
    let (label, truncated) = bu_swap::label(o.label.map(OsStr::as_bytes).unwrap_or_default());
    let result = (|| -> io::Result<()> {
        // Find a disk label before anything is written, so that no write
        // reaches it unless -f asks.
        // The pinned reference keeps no BSD label (the suite's README);
        // mkswap(8) names BSD among the labels it should keep, so this
        // one does.
        let mut boot = [0; HEADER as usize];
        file.seek(SeekFrom::Start(0))?;
        let disk_label = match file.read_exact(&mut boot) {
            Ok(()) if sun_label(boot[..512].try_into().expect("512 bytes")) => Some("sun"),
            Ok(()) if bsd_label(&boot) => Some("bsd"),
            Ok(()) => None,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => None,
            Err(e) => return Err(e),
        };
        // Old signatures go first, so that the new area alone identifies
        // the device.
        for found in bu_swap::scan(&mut file, o.offset)? {
            if matches!(found, Found::Area { .. } | Found::Old { .. }) {
                file.seek(SeekFrom::Start(o.offset + found.page_size() - 10))?;
                file.write_all(&[0; 10])?;
                warn(err, format_args!("{shown}: warning: wiping old swap signature."));
            }
        }
        let signatures = bu_probe::probe(&mut file)?;
        let table = signatures.iter().find(|s| s.partition).map(|s| s.kind).or(disk_label);
        let keep_boot = table.is_some() && !o.force;
        let mut wiped = BTreeSet::new();
        for signature in signatures.iter().filter(|s| !s.partition) {
            if keep_boot && signature.offset < HEADER {
                continue;
            }
            bu_probe::erase(&mut file, signature)?;
            if wiped.insert(signature.kind) {
                warn(err, format_args!("{shown}: warning: wiping old {} signature.", signature.kind));
            }
        }
        if let (Some(kind), true) = (table, keep_boot) {
            warn(err, format_args!(
                "{shown}: warning: don't erase bootbits sectors\n        \
                 ({kind} partition table detected). Use -f to force."
            ));
        } else {
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&[0; HEADER as usize])?;
        }
        let header = Header { last_page, uuid: uuid.0, label, big_endian };
        file.seek(SeekFrom::Start(o.offset + HEADER))?;
        file.write_all(&header.page(page_size))?;
        file.sync_all()
    })();
    if truncated {
        warn(err, format_args!("Label was truncated."));
    }
    if let Err(e) = result {
        fail!(err, "{shown}: cannot write the swap header: {}", bu_diag::file_error(&e));
    }
    if !o.quiet {
        let bytes = (pages - 1) * page_size;
        let _ = writeln!(out, "Setting up swapspace version 1, size = {} ({bytes} bytes)", human(bytes));
        match o.label {
            Some(_) => {
                let end = label.iter().position(|&b| b == 0).unwrap_or(label.len());
                let _ = writeln!(out, "LABEL={}, UUID={uuid}", String::from_utf8_lossy(&label[..end]));
            }
            None => {
                let _ = writeln!(out, "no label, UUID={uuid}");
            }
        }
    }
    0
}

/// Create a swap file of `size` zero bytes, written out so that it has no
/// holes, readable and writable by its owner alone. The caller formats
/// through the handle returned, so whatever takes the name meanwhile is
/// never touched.
fn create(path: &Path, size: u64) -> io::Result<File> {
    let mut file = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(path)?;
    let zeros = vec![0; 65536];
    let mut left = size;
    while left > 0 {
        let n = left.min(zeros.len() as u64) as usize;
        file.write_all(&zeros[..n])?;
        left -= n as u64;
    }
    file.sync_all()?;
    Ok(file)
}

/// Open an existing device or file for writing, and refuse it unless it
/// is still the object `before` describes, of the same type: the open
/// flags were chosen from that type.
fn open_checked(path: &Path, before: &fs::Metadata) -> io::Result<File> {
    use std::os::unix::fs::MetadataExt;
    // O_EXCL without O_CREAT refuses a block device that is in use.
    let flags = if before.file_type().is_block_device() { bu_sys::OpenFlags::EXCL as i32 } else { 0 };
    let file = OpenOptions::new().read(true).write(true).custom_flags(flags).open(path)?;
    let after = file.metadata()?;
    if (after.dev(), after.ino()) != (before.dev(), before.ino()) || after.file_type() != before.file_type() {
        return Err(io::Error::other("the file changed while it was being opened"));
    }
    Ok(file)
}

/// The partition table that a Sun (SMI, VTOC) disk label in sector 0
/// holds. The mkswap(8) WARNING section names SPARC labels among those
/// whose first block is kept. The layout is Solaris's published
/// `struct dk_label` (dkio(4I) and `<sys/dklabel.h>`): 512 bytes,
/// big-endian, the magic 0xDABE in the 16-bit word at byte 508, and at
/// byte 510 the checksum that makes the XOR of all 256 words zero.
fn sun_label(sector: &[u8; 512]) -> bool {
    let word = |i: usize| u16::from_be_bytes([sector[i], sector[i + 1]]);
    word(508) == 0xDABE && (0..512).step_by(2).fold(0, |x, i| x ^ word(i)) == 0
}

/// Whether the first 1,024 bytes hold a BSD disklabel, which the
/// mkswap(8) WARNING section names among the labels to keep. Per
/// disklabel(5), the label opens with the 32-bit magic 0x82564557
/// (DISKMAGIC) and repeats it 132 bytes in (`d_magic2`), in the disk's
/// byte order. It sits in sector 1 on PCs, and at byte 64 of sector 0
/// elsewhere; the suite's `bsd` and `bsd64` fixtures hold one at each.
fn bsd_label(boot: &[u8; HEADER as usize]) -> bool {
    const MAGIC: u32 = 0x8256_4557;
    let magic = |i: usize| {
        let word: [u8; 4] = boot[i..i + 4].try_into().expect("4 bytes");
        u32::from_le_bytes(word) == MAGIC || u32::from_be_bytes(word) == MAGIC
    };
    [512, 64].into_iter().any(|at| magic(at) && magic(at + 132))
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
fn device_size(file: &File) -> io::Result<u64> {
    use std::os::fd::AsFd;
    bu_sys::disk::Block::Size.apply(file.as_fd())
}
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn device_size(file: &File) -> io::Result<u64> {
    let mut file = file;
    file.seek(SeekFrom::End(0))
}

/// Take the device's lock, waiting for it unless asked not to.
fn lock(file: &File, mode: Lock) -> io::Result<()> {
    use std::os::fd::AsFd;
    loop {
        match bu_sys::lock_exclusive(file.as_fd()) {
            Err(e) if mode == Lock::Yes && e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

/// Read every page of the area. The header has no room this command fills
/// for a list of bad pages, so a page that cannot be read stops it.
fn check(file: &mut File, offset: u64, pages: u64, page_size: u64) -> Result<(), (u64, io::Error)> {
    let mut page = vec![0; page_size as usize];
    for n in 0..pages {
        file.seek(SeekFrom::Start(offset + n * page_size))
            .and_then(|_| file.read_exact(&mut page))
            .map_err(|e| (n, e))?;
    }
    Ok(())
}

/// Where each hole of a regular file starts, before `size`.
fn holes(file: &File, size: u64) -> Vec<u64> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < size {
        let Ok(Some(hole)) = seek_extent(file, at, true) else { break };
        if hole >= size {
            break;
        }
        found.push(hole);
        match seek_extent(file, hole, false) {
            Ok(Some(data)) if data > hole => at = data,
            _ => break,
        }
    }
    found
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &mut Host, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
