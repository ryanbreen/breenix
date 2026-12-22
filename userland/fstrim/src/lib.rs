//! fstrim(8): ask a mounted filesystem to discard its unused blocks with
//! FITRIM (Breenix need K38). Breenix lets only root ask and answers
//! EOPNOTSUPP until a filesystem implements trimming, which this reports as
//! the reference does for any filesystem without it.
//!
//! The messages and exit statuses follow util-linux 2.41.5's fstrim as
//! observed in the pinned capture image. With -a, -A, and -I the manual has
//! the reference skip devices that cannot discard; this reads no sysfs (which
//! Breenix lacks), so it skips what the tables show (no device, a pseudo
//! filesystem, read-only, X-fstrim.notrim) and reports a filesystem that
//! refuses FITRIM as the reference does when it tries one, without counting
//! it as a failure; --quiet-unsupported silences that.
//!
//! Unlike the reference, which trims whatever is mounted at a listed target
//! (observed: `/dev/example /tmp ext4` trimmed the tmpfs at /tmp), -A and -I
//! trim an entry only when its device is the one mounted there, and send
//! FITRIM through the descriptor that check was made on. Only -A adds the
//! root filesystem from the kernel command line.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_part::units;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("fstab", Some('A'), Arg::Flag),
    Spec::new("listed-in", Some('I'), Arg::Required),
    Spec::new("offset", Some('o'), Arg::Required),
    Spec::new("length", Some('l'), Arg::Required),
    Spec::new("minimum", Some('m'), Arg::Required),
    Spec::new("types", Some('t'), Arg::Required),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("quiet-unsupported", None, Arg::Flag),
    Spec::new("dry-run", Some('n'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const HELP: &str = "Usage: fstrim [OPTION]... (DIRECTORY | -a | -A | -I FILES)
Tell a mounted filesystem to discard the blocks it is not using.
  -a, --all               every mounted filesystem on a device
  -A, --fstab             the mounted filesystems /etc/fstab names
  -I, --listed-in FILES   the first of these colon-separated tables that
                          has entries (fstab or mounts format)
  -t, --types LIST        only these types with -a, -A, or -I ('no' negates)
  -o, --offset BYTES      start this far into the filesystem
  -l, --length BYTES      search this many bytes for free blocks
  -m, --minimum BYTES     skip free runs shorter than this
  -n, --dry-run           do everything except the discard
  -v, --verbose           print how many bytes were discarded
      --quiet-unsupported say nothing when a filesystem cannot discard
  -h, --help              show this help and exit
  -V, --version           show the version and exit
BYTES take KiB, MiB, and larger suffixes (the iB may be left out) or KB,
MB, and larger.
";

const EBADF: i32 = 9;
const ENOTTY: i32 = 25;
const EROFS: i32 = 30;
const EOPNOTSUPP: i32 = 95;
/// statfs(2)'s ST_RDONLY in f_flags.
const READ_ONLY: i64 = 1;

#[derive(Clone, Copy)]
struct Range {
    offset: u64,
    length: u64,
    minimum: u64,
}

struct Settings {
    range: Range,
    verbose: bool,
    quiet: bool,
    dry: bool,
}

/// What one trim did, or why it did not.
enum Outcome {
    Trimmed(u64),
    Unsupported,
    Failed(String, Option<i32>),
}

/// Trim the filesystem `file` is open on.
fn trim(file: &File, s: &Settings) -> Outcome {
    if s.dry {
        return Outcome::Trimmed(0);
    }
    match bu_sys::storage::trim(file, s.range.offset, s.range.length, s.range.minimum) {
        Ok(n) => Outcome::Trimmed(n),
        Err(e) if matches!(e.raw_os_error(), Some(EOPNOTSUPP) | Some(ENOTTY)) => Outcome::Unsupported,
        Err(e) => Outcome::Failed(format!("FITRIM ioctl failed: {}", bu_diag::file_error(&e)), e.raw_os_error()),
    }
}

/// `NAME: 54.2 MiB (56810496 bytes) trimmed`, or `NAME: 0 B (dry run) trimmed`.
pub fn amount(bytes: u64, dry: bool) -> String {
    if dry {
        format!("{} (dry run) trimmed", units::long(0))
    } else {
        format!("{} ({bytes} bytes) trimmed", units::long(bytes))
    }
}

fn single(diag: &Diagnostics, path: &OsStr, s: &Settings) -> ExitCode {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"fstrim: stat of ");
            let _ = err.write_all(path.as_bytes());
            let _ = writeln!(err, " failed: {}", bu_diag::file_error(&e));
            return ExitCode::FAILURE;
        }
    };
    if !meta.is_dir() {
        return diag.plain_operand(path, "not a directory");
    }
    let outcome = match File::open(path) {
        Ok(file) => trim(&file, s),
        Err(e) => Outcome::Failed(format!("cannot open: {}", bu_diag::file_error(&e)), e.raw_os_error()),
    };
    match outcome {
        Outcome::Trimmed(n) => {
            if s.verbose || s.dry {
                let mut out = bu_sys::Stdout;
                let _ = out.write_all(path.as_bytes());
                let _ = writeln!(out, ": {}", amount(n, s.dry));
            }
            ExitCode::SUCCESS
        }
        Outcome::Unsupported if s.quiet => ExitCode::SUCCESS,
        Outcome::Unsupported => diag.plain_operand(path, "the discard operation is not supported"),
        Outcome::Failed(why, _) => diag.plain_operand(path, why),
    }
}

/// One filesystem a table names: its device, mount point, type, and options.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub source: Vec<u8>,
    pub target: Vec<u8>,
    pub kind: Vec<u8>,
    pub options: Vec<u8>,
}

/// fstab(5) and /proc/mounts lines: fields split by blanks, with octal
/// escapes such as `\040` in the names.
pub fn table(data: &[u8]) -> Vec<Entry> {
    fn decode(field: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(field.len());
        let mut i = 0;
        while i < field.len() {
            let octal = field.get(i + 1..i + 4).filter(|d| d.iter().all(|b| (b'0'..=b'7').contains(b)));
            match (field[i], octal) {
                (b'\\', Some(d)) => {
                    out.push(d.iter().fold(0u8, |acc, b| acc.wrapping_mul(8) + (b - b'0')));
                    i += 4;
                }
                (b, _) => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        out
    }
    data.split(|&b| b == b'\n')
        .filter_map(|line| {
            let mut fields = line
                .split(|&b| b == b' ' || b == b'\t')
                .filter(|f| !f.is_empty());
            let source = fields.next()?;
            if source.starts_with(b"#") {
                return None;
            }
            let target = fields.next()?;
            Some(Entry {
                source: decode(source),
                target: decode(target),
                kind: fields.next().map(decode).unwrap_or_default(),
                options: fields.next().map(decode).unwrap_or_default(),
            })
        })
        .collect()
}

/// `-t`: a comma list of types, all forbidden when the list starts with
/// "no", or each forbidden that starts with "no" (mount(8)'s rule).
pub fn type_allowed(list: Option<&[u8]>, kind: &[u8]) -> bool {
    let Some(list) = list else {
        return kind != b"autofs";
    };
    let negated = list.starts_with(b"no");
    let mut named = false;
    for item in list.split(|&b| b == b',') {
        let (no, name) = match item.strip_prefix(b"no") {
            Some(rest) => (true, rest),
            None => (negated, item),
        };
        if name == kind {
            return !no;
        }
        named |= !no;
    }
    !named || negated
}

/// Filesystems with no blocks of their own to discard, which the table modes
/// pass over by the type the mount table gives them.
const PSEUDO: &[&[u8]] = &[
    b"autofs", b"binfmt_misc", b"bpf", b"cgroup", b"cgroup2", b"configfs", b"debugfs",
    b"devpts", b"efivarfs", b"fusectl", b"hugetlbfs", b"mqueue", b"nsfs", b"proc", b"pstore",
    b"securityfs", b"sysfs", b"tracefs",
];

/// Whether -a, -A, or -I passes over a table entry before opening it: not a
/// device, a type -t leaves out, a pseudo filesystem, mounted read-only, or
/// marked X-fstrim.notrim. A device tag that could not be resolved still
/// names a device here; it is left untrimmed because no mount can be shown
/// to be its device (matches_mount).
fn passed_over(entry: &Entry, mounted_kind: &[u8], types: Option<&[u8]>) -> bool {
    !(entry.source.starts_with(b"/dev/") || TAGS.iter().any(|(tag, _)| entry.source.starts_with(tag)))
        || !type_allowed(types, &entry.kind)
        || PSEUDO.contains(&mounted_kind)
        || entry
            .options
            .split(|&b| b == b',')
            .any(|o| o == b"X-fstrim.notrim" || o == b"ro")
}

/// A table entry to trim, with the type of the mount at its target.
struct Candidate {
    entry: Entry,
    kind: Vec<u8>,
}

/// Whether the device a table names is the one mounted where the open
/// directory lies (`dev`, its st_dev): the same device node by number, or
/// the source, with links resolved, of the `mounts` row at `target` that
/// carries that device number (mountinfo, read after the open). A row
/// without the descriptor's number describes some other mount, perhaps
/// the one a later mount at the target replaced, so a source name alone
/// never counts, and with no mountinfo only the device node does. A table
/// entry that names another device (a stale fstab line after a disk swap,
/// say) must not trim whatever is mounted at its target.
fn matches_mount(source: &[u8], target: &[u8], dev: u64, mounts: &[bu_mount::Mount]) -> bool {
    use std::os::unix::{
        ffi::OsStringExt,
        fs::{FileTypeExt, MetadataExt},
    };
    let path = OsStr::from_bytes(source);
    if std::fs::metadata(path).is_ok_and(|m| m.file_type().is_block_device() && m.rdev() == dev) {
        return true;
    }
    let resolved = |p: &[u8]| {
        std::fs::canonicalize(OsStr::from_bytes(p)).map_or_else(|_| p.to_vec(), |r| r.into_os_string().into_vec())
    };
    let device = Some(bu_mount::device(dev));
    mounts
        .iter()
        .rev()
        .find(|m| m.target.as_bytes() == target && m.device == device)
        .is_some_and(|m| resolved(source) == resolved(m.source.as_bytes()))
}

/// Trim each candidate whose device is the one mounted at its target,
/// through the descriptor that check was made on. A filesystem mounted at
/// more than one place, or named twice, is trimmed once.
fn many(entries: Vec<Candidate>, types: Option<&[u8]>, s: &Settings) -> ExitCode {
    use std::os::unix::fs::MetadataExt;
    let mut seen: Vec<u64> = Vec::new();
    let (mut good, mut bad) = (0, 0);
    for Candidate { entry, kind: mounted_kind } in entries {
        if passed_over(&entry, &mounted_kind, types) {
            continue;
        }
        let target = OsStr::from_bytes(&entry.target);
        let Ok(handle) = File::open(target) else { continue };
        let Ok(meta) = handle.metadata() else { continue };
        // Read after the open, so a mount that replaced the one the tables
        // showed is the one these rows describe.
        let mounts = bu_mount::mounts().unwrap_or_default();
        if !meta.is_dir() || !matches_mount(&entry.source, &entry.target, meta.dev(), &mounts) {
            continue;
        }
        match bu_sys::fstatfs(handle.as_fd()) {
            Ok(fs) if fs.f_flags & READ_ONLY == 0 && !seen.contains(&meta.dev()) => {}
            _ => continue,
        }
        seen.push(meta.dev());
        match trim(&handle, s) {
            Outcome::Trimmed(n) => {
                good += 1;
                if s.verbose || s.dry {
                    let mut out = bu_sys::Stdout;
                    let _ = out.write_all(&entry.target);
                    let _ = write!(out, ": {} on ", amount(n, s.dry));
                    let _ = out.write_all(&entry.source);
                    let _ = out.write_all(b"\n");
                }
            }
            // Reported, but not counted as a failure (observed with -I).
            Outcome::Unsupported => {
                if !s.quiet {
                    let mut err = io::stderr().lock();
                    let _ = err.write_all(b"fstrim: ");
                    let _ = err.write_all(&entry.target);
                    let _ = writeln!(err, ": the discard operation is not supported");
                }
            }
            Outcome::Failed(_, Some(EROFS | EBADF)) => {}
            Outcome::Failed(why, _) => {
                bad += 1;
                let mut err = io::stderr().lock();
                let _ = err.write_all(b"fstrim: ");
                let _ = err.write_all(&entry.target);
                let _ = writeln!(err, ": {why}");
            }
        }
    }
    match (good, bad) {
        (_, 0) => ExitCode::SUCCESS,
        (0, _) => ExitCode::from(32),
        _ => ExitCode::from(64),
    }
}

/// The entries of the first file in a colon-separated list that has any.
/// Missing and empty files are passed over. None when no file could be
/// read, an empty list when the files hold no entries.
pub fn first_table(files: &[u8]) -> Option<Vec<Entry>> {
    let mut read = false;
    for name in files.split(|&b| b == b':') {
        if let Ok(data) = std::fs::read(OsStr::from_bytes(name)) {
            read = true;
            let entries = table(&data);
            if !entries.is_empty() {
                return Some(entries);
            }
        }
    }
    read.then(Vec::new)
}

/// -A (`fstab`) and -I: the first file of the list with entries, the
/// mounted ones only, each trimmed only where its device is the one mounted
/// there. As observed, no readable file at all exits 32 and no entries 255.
fn listed(files: &[u8], fstab: bool, types: Option<&[u8]>, s: &Settings) -> ExitCode {
    let cmdline = if fstab { std::fs::read("/proc/cmdline").unwrap_or_default() } else { Vec::new() };
    let entries = match listed_entries(files, fstab, &cmdline) {
        Ok(e) => e,
        Err(code) => return ExitCode::from(code),
    };
    chosen(entries, types, s)
}

/// The entries -A (`fstab`) or -I reads, or the exit status when there are
/// none. -A also takes the root filesystem from the kernel command line
/// `cmdline` when the table leaves it out; -I trims only what it lists.
pub fn listed_entries(files: &[u8], fstab: bool, cmdline: &[u8]) -> Result<Vec<Entry>, u8> {
    let mut entries = match first_table(files) {
        None => return Err(32),
        Some(e) if e.is_empty() => return Err(255),
        Some(e) => e,
    };
    if fstab && !entries.iter().any(|e| e.target == b"/") {
        if let Some(root) = cmdline
            .split(|b| b.is_ascii_whitespace())
            .find_map(|w| w.strip_prefix(b"root="))
        {
            entries.insert(
                0,
                Entry {
                    source: root.to_vec(),
                    target: b"/".to_vec(),
                    kind: Vec::new(),
                    options: Vec::new(),
                },
            );
        }
    }
    Ok(entries)
}

fn chosen(entries: Vec<Entry>, types: Option<&[u8]>, s: &Settings) -> ExitCode {
    // Without a mount table (a host with no /proc), a target is mounted when
    // it is a directory on another device than its parent, or the root.
    let mounted = std::fs::read("/proc/mounts").ok().map(|d| table(&d));
    let chosen = entries
        .into_iter()
        .filter_map(|mut e| {
            let kind = match &mounted {
                Some(list) => list.iter().rev().find(|m| m.target == e.target)?.kind.clone(),
                None if mount_point(&e.target) => e.kind.clone(),
                None => return None,
            };
            // A tag no /dev/disk link resolves stays as written; it names
            // no device that can be shown to be the mounted one, so it is
            // not trimmed.
            if let Some(device) = tagged_device(&e.source) {
                e.source = device;
            }
            Some(Candidate { entry: e, kind })
        })
        .collect();
    many(chosen, types, s)
}

/// The device tags a table's source may carry, and their /dev/disk links.
const TAGS: [(&[u8], &str); 4] = [
    (b"UUID=", "by-uuid"),
    (b"LABEL=", "by-label"),
    (b"PARTUUID=", "by-partuuid"),
    (b"PARTLABEL=", "by-partlabel"),
];

/// A table's `UUID=`, `LABEL=`, `PARTUUID=`, or `PARTLABEL=` source as a
/// device: the target of its /dev/disk/by-* link, where the host has one.
fn tagged_device(source: &[u8]) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStringExt;
    let (value, dir) = TAGS.iter().find_map(|(tag, dir)| Some((source.strip_prefix(*tag)?, *dir)))?;
    let mut link = format!("/dev/disk/{dir}/").into_bytes();
    link.extend_from_slice(value.strip_prefix(b"\"").and_then(|v| v.strip_suffix(b"\"")).unwrap_or(value));
    let device = std::fs::canonicalize(OsStr::from_bytes(&link)).ok()?;
    Some(device.into_os_string().into_vec())
}

/// Whether `target` is the root or a directory on another device than its
/// parent's.
fn mount_point(target: &[u8]) -> bool {
    use std::os::unix::fs::MetadataExt;
    let path = Path::new(OsStr::from_bytes(target));
    match (std::fs::metadata(path), std::fs::metadata(path.join(".."))) {
        (Ok(m), Ok(parent)) => m.is_dir() && (m.dev() != parent.dev() || m.ino() == parent.ino()),
        _ => false,
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("fstrim");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut settings = Settings {
        range: Range { offset: 0, length: u64::MAX, minimum: 0 },
        verbose: false,
        quiet: false,
        dry: false,
    };
    let (mut all, mut fstab, mut listed_in, mut types) = (false, false, None, None);
    for o in &parsed.options {
        let value = o.value.map(OsStr::as_bytes);
        let number = |what: &str| {
            let text = value.unwrap_or_default();
            std::str::from_utf8(text).ok().and_then(units::parse).ok_or_else(|| {
                diag.error(
                    format_args!(
                        "failed to parse {what}: '{}': Invalid argument",
                        String::from_utf8_lossy(text)
                    ),
                    1,
                )
            })
        };
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "all" => all = true,
            "fstab" => fstab = true,
            "listed-in" => listed_in = value,
            "types" => types = value,
            "verbose" => settings.verbose = true,
            "quiet-unsupported" => settings.quiet = true,
            "dry-run" => settings.dry = true,
            "offset" => match number("offset") {
                Ok(n) => settings.range.offset = n,
                Err(code) => return code,
            },
            "length" => match number("length") {
                Ok(n) => settings.range.length = n,
                Err(code) => return code,
            },
            _ => match number("minimum extent length") {
                Ok(n) => settings.range.minimum = n,
                Err(code) => return code,
            },
        }
    }
    let table_mode = all || fstab || listed_in.is_some();
    match (table_mode, parsed.operands.len()) {
        (false, 0) => return diag.error("no mountpoint specified", 1),
        (true, 0) | (false, 1) => {}
        _ => return diag.usage("unexpected number of arguments", 1),
    }
    if let Some(files) = listed_in {
        return listed(files, false, types, &settings);
    }
    if fstab {
        return listed(b"/etc/fstab", true, types, &settings);
    }
    if all {
        // -a has no other list of filesystems, so a missing table is an error.
        let mounted = match std::fs::read("/proc/mounts") {
            Ok(d) => table(&d),
            Err(e) => return diag.plain_operand("/proc/mounts", bu_diag::file_error(&e)),
        };
        let entries = mounted
            .into_iter()
            .map(|e| Candidate { kind: e.kind.clone(), entry: e })
            .collect();
        return many(entries, types, &settings);
    }
    single(&diag, parsed.operands[0], &settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_decode_names_and_skip_comments() {
        let rows = table(b"# UNCONFIGURED FSTAB\n/dev/disk0p1\t/my\\040disk ext2 rw,X-fstrim.notrim 0 0\n\nproc /proc proc rw 0 0\n");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].target, b"/my disk");
        assert_eq!(rows[0].options, b"rw,X-fstrim.notrim");
        assert_eq!(rows[1].source, b"proc");
    }

    #[test]
    fn types_follow_the_mount_rule() {
        assert!(type_allowed(None, b"ext4"));
        assert!(!type_allowed(None, b"autofs"));
        assert!(type_allowed(Some(b"ext4"), b"ext4"));
        assert!(!type_allowed(Some(b"ext4"), b"ext2"));
        assert!(!type_allowed(Some(b"noext4"), b"ext4"));
        assert!(type_allowed(Some(b"noext4"), b"ext2"));
        assert!(!type_allowed(Some(b"noext4,ext2"), b"ext2"));
    }

    #[test]
    fn table_modes_pass_over_what_the_tables_rule_out() {
        let rows = table(
            b"/dev/vda1 /a ext4 defaults 0 0\n/dev/vda1 /b ext4 defaults,ro 0 0\n\
              /dev/vda1 /c ext4 X-fstrim.notrim 0 0\ntmpfs /d tmpfs rw 0 0\n\
              /dev/vda1 /proc ext4 rw 0 0\n",
        );
        let kinds: [&[u8]; 5] = [b"ext4", b"ext4", b"ext4", b"tmpfs", b"proc"];
        let kept: Vec<bool> =
            rows.iter().zip(kinds).map(|(e, k)| !passed_over(e, k, None)).collect();
        assert_eq!(kept, [true, false, false, false, false]);
        // -t applies to the type the table gives, not the mounted one.
        assert!(passed_over(&rows[0], b"tmpfs", Some(b"noext4")));
        assert!(!passed_over(&rows[0], b"tmpfs", Some(b"ext4")));
    }

    #[test]
    fn tags_name_only_the_device_their_link_resolves() {
        assert_eq!(tagged_device(b"UUID=no-such-uuid-w1"), None);
        assert_eq!(tagged_device(b"LABEL=\"no such label\""), None);
        assert_eq!(tagged_device(b"/dev/sda1"), None);
        assert!(mount_point(b"/"));
        assert!(!mount_point(b"/no-such-directory-w1"));
        // With no mount table, an unresolved tag still names a device.
        let entry = |source: &[u8]| Entry {
            source: source.to_vec(),
            target: b"/".to_vec(),
            kind: b"ext4".to_vec(),
            options: b"defaults".to_vec(),
        };
        assert!(!passed_over(&entry(b"UUID=no-such-uuid-w1"), b"ext4", None));
        assert!(passed_over(&entry(b"tmpfs"), b"ext4", None));
    }

    #[test]
    fn listed_files_skip_missing_and_empty_ones() {
        let dir = std::env::temp_dir().join(format!("fstrim-listed-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (empty, tab) = (dir.join("empty"), dir.join("tab"));
        std::fs::write(&empty, "# none\n").unwrap();
        std::fs::write(&tab, "/dev/vda1 /tmp ext4 defaults 0 0\n").unwrap();
        let list = |names: &[&Path]| {
            let joined: Vec<&[u8]> = names.iter().map(|p| p.as_os_str().as_bytes()).collect();
            first_table(&joined.join(&b':'))
        };
        let missing = dir.join("missing");
        assert_eq!(list(&[&missing]), None);
        assert_eq!(list(&[&missing, &empty]), Some(Vec::new()));
        assert_eq!(list(&[&empty, &missing, &tab]).unwrap()[0].target, b"/tmp");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The device a table names must be the one mounted at its target: by
    // the mount table's source, or by device number where it is a node.
    #[test]
    fn listed_devices_must_be_the_mounted_ones() {
        // Two device numbers, written into mountinfo rows as this host
        // splits them into major and minor.
        let (old, new) = (0x0801, 0x0811);
        let row = |dev: u64, source: &str| {
            let (major, minor) = bu_mount::device(dev);
            format!("36 25 {major}:{minor} / /srv rw,relatime shared:1 - ext4 {source} rw\n")
        };
        let info = |text: String| bu_mount::parse(text.as_bytes(), true).unwrap();
        let at = |source: &[u8], dev, mounts: &[bu_mount::Mount]| matches_mount(source, b"/srv", dev, mounts);

        let here = info(row(old, "/dev/vda1"));
        assert!(at(b"/dev/vda1", old, &here));
        assert!(!at(b"/dev/example", old, &info(row(old, "tmpfs"))));
        assert!(!at(b"/dev/example", old, &here));
        assert!(!at(b"UUID=no-such-uuid-w1", old, &here));
        // The row names the listed device, but the open directory is on
        // another file system: a disk mounted at /srv after the table was
        // read. Equal names do not make it the listed device.
        assert!(!at(b"/dev/vda1", new, &here));
        // Stacked mounts: only the row carrying the descriptor's device
        // number describes what the descriptor is on.
        let stacked = info(row(old, "/dev/vda1") + &row(new, "/dev/vdb1"));
        assert!(!at(b"/dev/vda1", new, &stacked));
        assert!(at(b"/dev/vdb1", new, &stacked));
        // /proc/mounts rows carry no device number, so a name there cannot
        // be tied to the descriptor.
        let plain = bu_mount::parse(b"/dev/vda1 /srv ext4 rw 0 0\n", false).unwrap();
        assert!(!at(b"/dev/vda1", old, &plain));
        // With no mount table, only a device node of the same number counts;
        // /dev/null is a character device, never a mounted disk.
        assert!(!at(b"/dev/example", 0, &[]));
        use std::os::unix::fs::MetadataExt;
        let null = std::fs::metadata("/dev/null").unwrap().rdev();
        assert!(!at(b"/dev/null", null, &[]));
    }

    // -I trims only what its tables list; the root filesystem from the
    // kernel command line is -A's addition alone.
    #[test]
    fn only_fstab_adds_the_root_filesystem() {
        let path = std::env::temp_dir().join(format!("fstrim-root-{}", std::process::id()));
        std::fs::write(&path, "/dev/vda1 /srv ext4 defaults 0 0\n").unwrap();
        let name = path.as_os_str().as_bytes();
        let cmdline = b"console=hvc0 root=/dev/vda2 ro";
        let targets = |fstab| -> Vec<Vec<u8>> {
            listed_entries(name, fstab, cmdline).unwrap().into_iter().map(|e| e.target).collect()
        };
        assert_eq!(targets(false), [b"/srv".to_vec()]);
        assert_eq!(targets(true), [b"/".to_vec(), b"/srv".to_vec()]);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn amounts_match_the_reference() {
        assert_eq!(amount(56810496, false), "54.2 MiB (56810496 bytes) trimmed");
        assert_eq!(amount(0, false), "0 B (0 bytes) trimmed");
        assert_eq!(amount(57333760, true), "0 B (dry run) trimmed");
    }
}
