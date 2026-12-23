//! swapon(8): start swapping to devices and files, or list the areas in use.
#![forbid(unsafe_code)]
use bu_diag::file_error;
use bu_opt::{Arg::*, Spec};
use bu_swap::{
    system::{self, option, Tag},
    Found,
};
use bu_sys::swap::{DISCARD, DISCARD_ONCE, DISCARD_PAGES, PREFER, PRIORITY_MAX};
use std::{
    ffi::{OsStr, OsString},
    fmt::Display,
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
};
mod list;
mod order;

const NAME: &str = "swapon";
/// The status of a usage error.
const USAGE: u8 = 1;
/// The status when an area cannot be used, the reference's.
const FAILED: u8 = 255;

const HELP: &str = "Usage: swapon [options] [AREA...]
Start swapping to devices and files, or list the areas in use.

  -a, --all                every swap entry of /etc/fstab without noauto
  -d, --discard[=POLICY]   tell the device about pages that are not in use:
                             once (all at first), pages (as they are freed),
                             or by default both
  -e, --ifexists           skip areas that do not exist
  -f, --fixpgsz            run mkswap on an area for another page size
  -o, --options LIST       fstab options: pri=N, discard[=POLICY], nofail
  -p, --priority N         use the area before those with a lower N (0-32767)
  -T, --fstab PATH         read this file, or the *.fstab files of this
                             directory, instead of /etc/fstab
  -v, --verbose            say what is done
  -s, --summary            list the areas as /proc/swaps does (deprecated)
      --show[=COLUMNS]     list the areas in a table
      --output-all         every column
      --noheadings         no headings
      --raw                no alignment
      --bytes              sizes in bytes
  -h, --help               show this help and exit
  -V, --version            show the version and exit

AREA is a path, LABEL=, UUID=, PARTLABEL=, PARTUUID=, -L LABEL, or -U UUID.
With no AREA and no -a, list the areas in use.
Columns: NAME, TYPE, SIZE, USED, PRIO, UUID, and LABEL
";

const OPTIONS: [Spec; 18] = [
    Spec::new("all", Some('a'), Flag),
    Spec::new("discard", Some('d'), Optional),
    Spec::new("ifexists", Some('e'), Flag),
    Spec::new("fixpgsz", Some('f'), Flag),
    Spec::new("options", Some('o'), Required),
    Spec::new("priority", Some('p'), Required),
    Spec::new("fstab", Some('T'), Required),
    Spec::new("verbose", Some('v'), Flag),
    Spec::new("summary", Some('s'), Flag),
    Spec::new("show", None, Optional),
    Spec::new("output-all", None, Flag),
    Spec::new("noheadings", None, Flag),
    Spec::new("raw", None, Flag),
    Spec::new("bytes", None, Flag),
    Spec::short_value("label", 'L'),
    Spec::short_value("uuid", 'U'),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];
/// Options that exclude each other.
const EXCLUSIVE: [&str; 4] = ["all", "options", "summary", "show"];

/// What the command asks of the kernel, and of mkswap(8).
pub trait Kernel {
    fn page_size(&self) -> u64;
    fn swapon(&mut self, path: &Path, flags: u32) -> io::Result<()>;
    /// Run mkswap with these arguments. False is a run that failed.
    fn mkswap(&mut self, args: &[&OsStr]) -> io::Result<bool>;
}

struct Running;
impl Kernel for Running {
    fn page_size(&self) -> u64 {
        system::page_size()
    }
    fn swapon(&mut self, path: &Path, flags: u32) -> io::Result<()> {
        bu_sys::swap::on(path, flags)
    }
    fn mkswap(&mut self, args: &[&OsStr]) -> io::Result<bool> {
        Ok(std::process::Command::new("mkswap").args(args).status()?.success())
    }
}

/// How to use one area.
#[derive(Clone, Copy, Default)]
struct Properties {
    priority: Option<u32>,
    discard: u32,
    /// Skip an area that does not exist.
    optional: bool,
}

fn policy(name: &[u8]) -> Option<u32> {
    match name {
        b"once" => Some(DISCARD | DISCARD_ONCE),
        b"pages" => Some(DISCARD | DISCARD_PAGES),
        _ => None,
    }
}

impl Properties {
    /// Apply an fstab option list over what is set. A discard policy with an
    /// unknown name is both policies, and a priority that is not a number
    /// leaves the priority as it is.
    fn apply(&mut self, list: &OsStr) {
        let priority = option(list, "pri").flatten().and_then(|n| std::str::from_utf8(n).ok()?.parse::<i64>().ok());
        if let Some(priority) = priority {
            self.priority = u32::try_from(priority.min(PRIORITY_MAX.into())).ok();
        }
        if let Some(name) = option(list, "discard") {
            self.discard = name.and_then(policy).unwrap_or(DISCARD);
        }
        self.optional |= option(list, "nofail").is_some();
    }

    fn flags(&self) -> u32 {
        self.priority.map_or(0, |priority| PREFER | priority) | self.discard
    }
}

struct Run<'a> {
    root: &'a Path,
    kernel: &'a mut dyn Kernel,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    verbose: bool,
    fix_page_size: bool,
}

impl Run<'_> {
    fn error(&mut self, reason: impl Display) {
        let _ = writeln!(self.err, "{NAME}: {reason}");
    }

    /// A message about an area, with its name's bytes as they are.
    fn about(&mut self, path: &Path, reason: impl Display) {
        let _ = write!(self.err, "{NAME}: ");
        let _ = self.err.write_all(path.as_os_str().as_bytes());
        let _ = writeln!(self.err, ": {reason}");
    }

    /// An error about a name that follows the reason for it.
    fn cannot(&mut self, what: &str, name: &OsStr, reason: &str) {
        let _ = write!(self.err, "{NAME}: cannot {what} ");
        let _ = self.err.write_all(name.as_bytes());
        let _ = writeln!(self.err, "{reason}");
    }

    /// The path of an area given by path or tag. None when a tag names no
    /// device, or for an empty name.
    fn locate(&self, spec: &OsStr) -> Option<PathBuf> {
        match Tag::parse(spec) {
            Some(tag) => tag.device(self.root),
            None => Some(spec.into()).filter(|_| !spec.is_empty()),
        }
    }

    /// Enable an area by path or tag.
    fn area(&mut self, spec: &OsStr, properties: Properties) -> bool {
        match self.locate(spec) {
            Some(path) => self.enable(&path, properties),
            None => {
                if !properties.optional {
                    self.cannot("find the device for", spec, "");
                }
                properties.optional
            }
        }
    }

    fn enable(&mut self, given: &Path, properties: Properties) -> bool {
        // The path without links is the name to report, and the kernel's.
        let path = fs::canonicalize(given).unwrap_or_else(|_| given.into());
        // Do not wait for the writer of a FIFO.
        let opened = OpenOptions::new().read(true).custom_flags(bu_sys::OpenFlags::NONBLOCK as i32).open(&path);
        let mut file = match opened {
            Ok(file) => file,
            Err(e) if properties.optional && e.kind() == io::ErrorKind::NotFound => return true,
            Err(e) => {
                self.cannot("open", path.as_os_str(), &format!(": {}", file_error(&e)));
                return false;
            }
        };
        if !self.check(&path, &mut file).unwrap_or_else(|_| self.unreadable(&path)) {
            return false;
        }
        if self.verbose {
            let _ = self.out.write_all(&[b"swapon ", path.as_os_str().as_bytes(), b"\n"].concat());
        }
        match self.kernel.swapon(&path, properties.flags()) {
            Ok(()) => true,
            Err(e) => {
                self.about(&path, format_args!("swapon failed: {}", file_error(&e)));
                false
            }
        }
    }

    /// Report that the header cannot be read, or that there is none.
    fn unreadable(&mut self, path: &Path) -> bool {
        self.about(path, "read swap header failed");
        false
    }

    /// Look at an area before the kernel does, and repair what can be
    /// repaired. False means that the area cannot be used, and is reported.
    fn check(&mut self, path: &Path, file: &mut File) -> io::Result<bool> {
        let status = file.metadata()?;
        let block = status.file_type().is_block_device();
        let (extra, suggested) = if block { (0o7007, 0o660) } else { (0o7077, 0o600) };
        let mode = status.mode() & 0o7777;
        if mode & extra != 0 {
            self.about(path, format_args!("insecure permissions {mode:04o}, {suggested:04o} suggested."));
        }
        if status.is_file() {
            if status.uid() != 0 {
                self.about(path, format_args!("insecure file owner {}, 0 (root) suggested.", status.uid()));
            }
            if status.blocks().saturating_mul(512) < status.len() {
                self.about(path, "skipping - it appears to have holes.");
                return Ok(false);
            }
        }
        let found = bu_swap::scan(file, 0)?.into_iter().find(|found| !matches!(found, Found::Old { .. }));
        let Some(found) = found else {
            let Some(page_size) = bu_swap::suspended(file)? else { return Ok(self.unreadable(path)) };
            return Ok(self.resume(path, &status, page_size));
        };
        let page_size = found.page_size();
        let big_endian = matches!(found, Found::Area { big_endian: true, .. });
        let area = (u64::from(bu_swap::read_last_page(file, big_endian)?) + 1) * page_size;
        if self.verbose {
            let device = file.seek(SeekFrom::End(0))?;
            self.about(path, format_args!("found signature [pagesize={page_size}, signature=swap]"));
            self.about(path, format_args!("pagesize={page_size}, swapsize={area}, devsize={device}"));
            if area > device {
                self.about(path, format_args!("last_page {area:#010x} is larger than actual size of swapspace"));
            }
        }
        if page_size == self.kernel.page_size() {
            return Ok(true);
        }
        if !self.fix_page_size {
            self.about(path, "swap format pagesize does not match. (Use --fixpgsz to reinitialize it.)");
            return Ok(true);
        }
        self.about(path, "swap format pagesize does not match.");
        let names = bu_swap::read_names(file)?;
        Ok(self.initialize(path, names))
    }

    /// Run mkswap over the area, which keeps its UUID and label.
    fn initialize(&mut self, path: &Path, (uuid, label): ([u8; 16], Vec<u8>)) -> bool {
        self.about(path, "reinitializing the swap.");
        // mkswap writes to the same output.
        let _ = self.out.flush();
        let uuid = OsString::from(bu_uuid::Uuid(uuid).to_string());
        let label = OsStr::from_bytes(&label);
        let mut args = vec![OsStr::new("-U"), &uuid];
        if !label.is_empty() {
            args.extend([OsStr::new("-L"), label]);
        }
        args.extend([OsStr::new("--"), path.as_os_str()]);
        match self.kernel.mkswap(&args) {
            Ok(true) => true,
            Ok(false) => {
                self.about(path, "mkswap failed");
                false
            }
            Err(e) => {
                self.about(path, format_args!("cannot run mkswap: {}", file_error(&e)));
                false
            }
        }
    }

    /// Give an area that holds a suspended system its own signature back. The
    /// system could otherwise wake later, and overwrite what is swapped now.
    fn resume(&mut self, path: &Path, checked: &fs::Metadata, page_size: u64) -> bool {
        if self.verbose {
            self.about(path, format_args!("found signature [pagesize={page_size}, signature=suspend]"));
        }
        self.about(path, "software suspend data detected. Rewriting the swap signature.");
        let written = OpenOptions::new().write(true).open(path).and_then(|mut file| {
            let status = file.metadata()?;
            if (status.dev(), status.ino()) != (checked.dev(), checked.ino()) {
                return Err(io::Error::other("the file was replaced"));
            }
            bu_swap::write_magic(&mut file, page_size)?;
            file.sync_all()
        });
        if let Err(e) = &written {
            self.about(path, format_args!("cannot rewrite the swap signature: {}", file_error(e)));
        }
        written.is_ok()
    }

    /// The fstab files that -T names, or the system's.
    fn tables(&self, given: &[&OsStr]) -> io::Result<Vec<(PathBuf, OsString)>> {
        if given.is_empty() {
            let path = self.root.join("etc/fstab");
            return Ok(vec![(path, "/etc/fstab".into())]);
        }
        let mut tables = Vec::new();
        for name in given {
            let path = Path::new(name);
            if !path.is_dir() {
                tables.push((path.into(), name.into()));
                continue;
            }
            let entries: io::Result<Vec<OsString>> = fs::read_dir(path)?.map(|entry| Ok(entry?.file_name())).collect();
            let mut names = entries?;
            names.retain(|name| !name.as_bytes().starts_with(b".") && name.as_bytes().ends_with(b".fstab"));
            names.sort_by(|a, b| order::versions(a.as_bytes(), b.as_bytes()));
            tables.extend(names.into_iter().map(|name| (path.join(&name), name)));
        }
        Ok(tables)
    }

    /// -a: every swap entry that is not in use yet. False when any fails.
    fn all(&mut self, given: &[&OsStr], defaults: Properties) -> Result<bool, u8> {
        let tables = self.tables(given).map_err(|e| {
            self.cannot("read the directory of", OsStr::new("fstab files"), &format!(": {}", file_error(&e)));
            USAGE
        })?;
        let mut entries = Vec::new();
        for (path, name) in tables {
            let mut ignored = Vec::new();
            let read = system::configured(&path, &mut |line| ignored.push(line));
            for line in ignored {
                self.about(Path::new(&name), format_args!("parse error at line {line} -- ignored"));
            }
            match read {
                Ok(found) => entries.extend(found),
                Err(e) => {
                    self.error(format_args!("failed to parse {}: {}", name.to_string_lossy(), file_error(&e)));
                    return Err(USAGE);
                }
            }
        }
        // A kernel that does not list its areas has none to skip.
        let active = system::active(self.root).unwrap_or_default();
        let mut good = true;
        for entry in entries {
            let mut properties = defaults;
            properties.apply(&entry.options);
            let found = self.locate(&entry.source);
            let given = found.clone().unwrap_or_else(|| PathBuf::from(&entry.source));
            let path = fs::canonicalize(&given).unwrap_or(given);
            let skipped = if option(&entry.options, "noauto").is_some() {
                "noauto option"
            } else if found.is_none() {
                good &= self.area(&entry.source, properties);
                continue;
            } else if active.iter().any(|area| area.name == path.as_os_str()) {
                "already active"
            } else if properties.optional && !path.exists() {
                "inaccessible"
            } else {
                good &= self.enable(&path, properties);
                continue;
            };
            if self.verbose {
                self.about(&path, format_args!("{skipped} -- ignored"));
            }
        }
        Ok(good)
    }
}

/// What the options ask for.
#[derive(Default)]
struct Request<'a> {
    all: bool,
    summary: bool,
    show: bool,
    table: list::Layout,
    /// The option of the exclusive ones that came first.
    first: Option<&'static str>,
    list: Option<&'a OsStr>,
    fstab: Vec<&'a OsStr>,
    /// Areas from -L and -U, as tags with the value to report.
    tags: Vec<Tag<'a>>,
    properties: Properties,
    fix_page_size: bool,
    verbose: bool,
}

/// Run the command on the system under `root`, and return its exit status.
pub fn run(args: &[OsString], root: &Path, kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let mut o = Request::default();
    let (parsed, result) = bu_opt::getopt_partial(&OPTIONS, args);
    // Options act in order, so what comes before a bad one counts.
    for given in &parsed.options {
        let value = given.value.unwrap_or_default();
        if EXCLUSIVE.contains(&given.name) && *o.first.get_or_insert(given.name) != given.name {
            let _ = writeln!(err, "{NAME}: mutually exclusive arguments: --all --options --summary --show");
            return USAGE;
        }
        match given.name {
            "help" => return out.write_all(HELP.as_bytes()).is_err().into(),
            "version" => {
                return writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"))).is_err().into()
            }
            "all" => o.all = true,
            "ifexists" => o.properties.optional = true,
            "fixpgsz" => o.fix_page_size = true,
            "verbose" => o.verbose = true,
            "options" => o.list = Some(value),
            "fstab" => o.fstab.push(value),
            "label" => o.tags.push(Tag { name: "LABEL", value }),
            "uuid" => o.tags.push(Tag { name: "UUID", value }),
            "discard" => {
                let Some(policy) = given.value.map_or(Some(DISCARD), |name| policy(name.as_bytes())) else {
                    let _ = writeln!(err, "{NAME}: unsupported discard policy: {}", value.to_string_lossy());
                    return USAGE;
                };
                // Both policies, one by one, are the default.
                let other = o.properties.discard != 0 && o.properties.discard != policy;
                o.properties.discard = if other { DISCARD } else { policy };
            }
            "priority" => match bu_intarg::decimal(value, i16::MIN.into(), PRIORITY_MAX.into()) {
                Ok(priority) => o.properties.priority = u32::try_from(priority).ok(),
                Err(bad) => {
                    let _ = writeln!(err, "{NAME}: {}", bu_intarg::message("failed to parse priority", value, bad));
                    return USAGE;
                }
            },
            "summary" => o.summary = true,
            "show" => {
                o.show = true;
                if let Some(names) = given.value {
                    match list::columns(names.as_bytes()) {
                        Ok(columns) => o.table.columns = columns,
                        Err(reason) => {
                            if let Some(reason) = reason {
                                let _ = writeln!(err, "{NAME}: {reason}");
                            }
                            return USAGE;
                        }
                    }
                }
            }
            "output-all" => o.table.columns = list::ALL.to_vec(),
            "noheadings" => o.table.headings = false,
            "raw" => o.table.raw = true,
            "bytes" => o.table.bytes = true,
            _ => unreachable!(),
        }
    }
    if let Err(reason) = result {
        let _ = err.write_all(&[NAME.as_bytes(), b": ", reason.as_bytes(), b"\n"].concat());
        let _ = writeln!(err, "Try '{NAME} --help' for more information.");
        return USAGE;
    }
    let areas = !parsed.operands.is_empty() || !o.tags.is_empty();
    if o.summary || o.show || !(o.all || areas) {
        let shown = system::active(root).map(|active| match o.summary {
            true => list::summary(&active, out),
            false => o.table.print(&active, out),
        });
        return match shown {
            Ok(written) => written.is_err().into(),
            Err(e) => {
                let _ = writeln!(err, "{NAME}: cannot open /proc/swaps: {}", file_error(&e));
                FAILED
            }
        };
    }
    let mut run = Run { root, kernel, out, err, verbose: o.verbose, fix_page_size: o.fix_page_size };
    let mut good = true;
    if o.all {
        match run.all(&o.fstab, o.properties) {
            Ok(all) => good = all,
            Err(status) => return status,
        }
    }
    let mut properties = o.properties;
    if let Some(list) = o.list {
        properties.apply(list);
    }
    for tag in o.tags {
        good &= match tag.device(root) {
            Some(path) => run.enable(&path, properties),
            None => {
                if !properties.optional {
                    run.cannot("find the device for", tag.value, "");
                }
                properties.optional
            }
        };
    }
    for spec in &parsed.operands {
        good &= run.area(spec, properties);
    }
    if good { 0 } else { FAILED }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, Path::new("/"), &mut Running, &mut io::stdout().lock(), &mut io::LineWriter::new(io::stderr().lock()));
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
