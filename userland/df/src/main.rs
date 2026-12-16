// Stage 2 removes this boundary when the command's formatter accepts bytes.
fn legacy_text(value: std::ffi::OsString) -> String {
    value
        .into_string()
        .unwrap_or_else(|s| s.to_string_lossy().into_owned())
}

use bu_diag::Diagnostics;
use bu_human::{BlockSize, Display, Scale};
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use bu_sys::{Mount, Statfs};
use std::{
    collections::{HashMap, HashSet},
    env,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

const DIAG: Diagnostics<'static> = Diagnostics("df");
const HELP: &str = "Usage: df [OPTION]... [FILE]...
Show the space on each mounted filesystem or the ones containing FILE.
  -a, --all                Include empty and duplicate filesystems
  -B, --block-size=SIZE    Report counts in units of SIZE
  -h, --human-readable     Choose binary units
  -H, --si                 Choose decimal units
  -k, -m                   Use 1024 or 1048576 byte units
  -i, --inodes             Show inode counts
  -l, --local              Omit remote mounts
  -P, --portability        Use the POSIX table
  -T, --print-type         Include filesystem types
  -t, --type=TYPE          Select one filesystem type (repeatable)
  -x, --exclude-type=TYPE  Omit this type (repeatable)
      --sync, --no-sync    Flush before measuring, or skip it (default)
      --total              Append totals across the selected mounts
      --output[=FIELDS]    Print all fields or a comma-separated list of
                           source,fstype,itotal,iused,iavail,ipcent,
                           size,used,avail,pcent,file,target
      --help, --version    Show usage or release
";
const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("block-size", Some('B'), Arg::Required),
    Spec::new("human-readable", Some('h'), Arg::Flag),
    Spec::new("si", Some('H'), Arg::Flag),
    Spec::new("inodes", Some('i'), Arg::Flag),
    Spec::new("-k", Some('k'), Arg::Flag),
    Spec::new("local", Some('l'), Arg::Flag),
    Spec::new("-m", Some('m'), Arg::Flag),
    Spec::new("no-sync", None, Arg::Flag),
    Spec::new("output", None, Arg::Optional),
    Spec::new("portability", Some('P'), Arg::Flag),
    Spec::new("sync", None, Arg::Flag),
    Spec::new("type", Some('t'), Arg::Required),
    Spec::new("print-type", Some('T'), Arg::Flag),
    Spec::new("total", None, Arg::Flag),
    Spec::new("exclude-type", Some('x'), Arg::Required),
    Spec::new("-v", Some('v'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const FIELDS: &[&str] = &[
    "source", "fstype", "itotal", "iused", "iavail", "ipcent", "size", "used", "avail", "pcent",
    "file", "target",
];

#[derive(Default)]
struct Settings {
    all: bool,
    local: bool,
    total: bool,
    sync: bool,
    portable: bool,
    inodes: bool,
    types: bool,
    include: HashSet<std::ffi::OsString>,
    exclude: HashSet<std::ffi::OsString>,
    fields: Vec<&'static str>,
}

impl Settings {
    fn output(&mut self, fields: Option<&str>) -> Result<(), String> {
        let list = fields.map_or_else(|| FIELDS.to_vec(), |s| s.split(',').collect());
        for name in list {
            let Some(&field) = FIELDS.iter().find(|&&f| f == name) else {
                return Err(format!(
                    "option --output: field {} unknown",
                    Style::Locale.quote(name)
                ));
            };
            if self.fields.contains(&field) {
                return Err(format!(
                    "option --output: field {} used more than once",
                    Style::Locale.quote(field)
                ));
            }
            self.fields.push(field);
        }
        Ok(())
    }
    fn columns(&mut self) -> Result<(), String> {
        if !self.fields.is_empty() {
            for (used, flag) in [(self.inodes, 'i'), (self.portable, 'P'), (self.types, 'T')] {
                if used {
                    return Err(format!(
                        "options -{flag} and --output are mutually exclusive"
                    ));
                }
            }
        } else {
            self.fields.push("source");
            if self.types {
                self.fields.push("fstype");
            }
            if self.inodes {
                self.fields.extend_from_slice(&FIELDS[2..6]);
            } else {
                self.fields.extend_from_slice(&FIELDS[6..10]);
            }
            self.fields.push("target");
        }
        Ok(())
    }
    fn selected(&self, m: &Mount) -> bool {
        (self.include.is_empty() || self.include.contains(&m.kind))
            && !self.exclude.contains(&m.kind)
            && !(self.local
                && (m.source.as_encoded_bytes().contains(&b':')
                    || m.source.as_encoded_bytes().starts_with(b"//")))
    }
    fn headers(&self, unit: &BlockSize) -> Vec<String> {
        self.fields
            .iter()
            .map(|&field| {
                match field {
                    "source" => "Filesystem",
                    "fstype" => "Type",
                    "itotal" => "Inodes",
                    "iused" => "IUsed",
                    "iavail" => "IFree",
                    "ipcent" => "IUse%",
                    "size" => {
                        return match unit {
                            BlockSize::Human(_) => "Size".into(),
                            BlockSize::Fixed(n, _) if self.portable => format!("{n}-blocks"),
                            BlockSize::Fixed(n, _) => {
                                let mut count = n.get();
                                let mut suffix = "";
                                for label in ["K", "M", "G", "T", "P", "E", "Z", "Y", "R", "Q"] {
                                    if !count.is_multiple_of(1024) {
                                        break;
                                    }
                                    count /= 1024;
                                    suffix = label;
                                }
                                format!("{count}{suffix}-blocks")
                            }
                        }
                    }
                    "used" => "Used",
                    "avail" if matches!(unit, BlockSize::Human(_)) => "Avail",
                    "avail" => "Available",
                    "pcent" if self.portable => "Capacity",
                    "pcent" => "Use%",
                    "file" => "File",
                    "target" => "Mounted on",
                    _ => unreachable!(),
                }
                .to_owned()
            })
            .collect()
    }
}

// Sum unrounded byte counts, even across mounts with different fragment sizes.
// Reserved blocks reduce the space available to ordinary users.
#[derive(Default)]
struct Counts {
    size: u128,
    used: u128,
    avail: u128,
    files: u128,
    allocated: u128,
    free: u128,
}
impl Counts {
    fn add(&mut self, s: &Statfs) {
        let scale = if s.f_frsize > 0 {
            s.f_frsize
        } else {
            s.f_bsize.max(1)
        } as u128;
        self.size += u128::from(s.f_blocks) * scale;
        self.used += u128::from(s.f_blocks.saturating_sub(s.f_bfree)) * scale;
        self.avail += u128::from(s.f_bavail) * scale;
        self.files += u128::from(s.f_files);
        self.allocated += u128::from(s.f_files.saturating_sub(s.f_ffree));
        self.free += u128::from(s.f_ffree);
    }
    fn row(&self, settings: &Settings, unit: &BlockSize, mount: &Mount, file: &str) -> Vec<String> {
        let inode = |count: u128| match unit {
            BlockSize::Human(_) => unit.format(count),
            _ => count.to_string(),
        };
        settings
            .fields
            .iter()
            .map(|&field| match field {
                "source" => legacy_text(mount.source.clone()),
                "fstype" => legacy_text(mount.kind.clone()),
                "target" => legacy_text(mount.target.clone()),
                "file" => file.to_owned(),
                "size" => unit.format(self.size),
                "used" => unit.format(self.used),
                "avail" => unit.format(self.avail),
                "pcent" => percent(self.used, self.used + self.avail),
                "itotal" => inode(self.files),
                "iused" => inode(self.allocated),
                "iavail" => inode(self.free),
                "ipcent" => percent(self.allocated, self.files),
                _ => unreachable!(),
            })
            .collect()
    }
}
fn percent(used: u128, total: u128) -> String {
    if total == 0 {
        "-".into()
    } else {
        format!("{}%", (used * 100).div_ceil(total))
    }
}

fn width(s: &str) -> usize {
    s.chars()
        .map(|c| bu_locale::wcwidth(c).max(0) as usize)
        .sum()
}
fn table(out: &mut impl Write, fields: &[&str], rows: &[Vec<String>]) -> io::Result<()> {
    let widths: Vec<_> = (0..fields.len())
        .map(|i| rows.iter().map(|r| width(&r[i])).max().unwrap_or(0))
        .collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                write!(out, " ")?;
            }
            let padding = widths[i] - width(cell);
            if matches!(fields[i], "source" | "fstype" | "file" | "target") {
                write!(out, "{cell}")?;
                if i + 1 < fields.len() {
                    write!(out, "{:padding$}", "")?;
                }
            } else {
                write!(out, "{:padding$}{cell}", "")?;
            }
        }
        writeln!(out)?;
    }
    Ok(())
}

fn find_mount<'a>(mounts: &'a [Mount], path: &Path) -> io::Result<&'a Mount> {
    let resolved = path.canonicalize()?;
    if let Some(device) = mounts.iter().find(|m| Path::new(&m.source) == resolved) {
        return Ok(device);
    }
    mounts
        .iter()
        .filter(|m| resolved.starts_with(&m.target))
        .max_by_key(|m| m.target.len())
        .ok_or_else(|| io::Error::other("no matching mount"))
}

fn first_mount(
    seen: &mut HashSet<Result<u64, [i32; 2]>>,
    target: impl AsRef<Path>,
    stat: &Statfs,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    // Binds have distinct statfs IDs but share the writer's native device.
    // Retain mount identity if only statfs was accessible.
    seen.insert(
        std::fs::metadata(target)
            .map(|m| m.dev())
            .map_err(|_| stat.f_fsid),
    )
}

#[test]
fn bind_mounts_share_capacity() {
    let mut seen = HashSet::new();
    let mut stat = Statfs {
        f_fsid: [1, 0],
        ..Statfs::default()
    };
    assert!(first_mount(&mut seen, ".", &stat));
    stat.f_fsid = [2, 0];
    assert!(!first_mount(&mut seen, "src", &stat));
}

fn main() -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, 1);
    }
    let args: Vec<_> = env::args_os().skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return DIAG.usage(e, 1),
    };
    let mut settings = Settings::default();
    let mut requested = None;
    for opt in parsed.options {
        let arg = opt.value.map(|s| s.to_string_lossy());
        let text = arg.as_deref().unwrap_or_default();
        match opt.name {
            "help" => return DIAG.help(HELP, 0),
            "version" => return DIAG.version(env!("CARGO_PKG_VERSION"), 0),
            "all" => settings.all = true,
            "inodes" => settings.inodes = true,
            "total" => settings.total = true,
            "portability" => settings.portable = true,
            "local" => settings.local = true,
            "sync" => settings.sync = true,
            "no-sync" => settings.sync = false,
            "type" => {
                settings
                    .include
                    .insert(opt.value.unwrap_or_default().to_owned());
            }
            "exclude-type" => {
                settings
                    .exclude
                    .insert(opt.value.unwrap_or_default().to_owned());
            }
            "print-type" => settings.types = true,
            "block-size" => match bu_human::parse(text) {
                Some(unit) => requested = Some(unit),
                None => {
                    return DIAG.error(
                        format!("invalid -B argument {}", Style::Locale.quote(text)),
                        1,
                    )
                }
            },
            "human-readable" => requested = Some(BlockSize::Human(Scale::Iec)),
            "si" => requested = Some(BlockSize::Human(Scale::Si)),
            "-k" => requested = bu_human::parse("1024"),
            "-m" => requested = bu_human::parse("1048576"),
            "output" => {
                if let Err(e) = settings.output(arg.as_deref()) {
                    return DIAG.usage(e, 1);
                }
            }
            "-v" => {} // Accepted for compatibility with older df invocations.
            _ => unreachable!(),
        }
    }
    if let Err(e) = settings.columns() {
        return DIAG.usage(e, 1);
    }
    if let Some(kind) = settings.include.intersection(&settings.exclude).next() {
        return DIAG.error(
            format!(
                "file system type {} both selected and excluded",
                Style::Locale.quote(&legacy_text(kind.clone()))
            ),
            1,
        );
    }
    let unit = requested.unwrap_or_else(|| {
        let vars: HashMap<_, _> = env::vars_os().collect();
        Display::Df.resolve(|k| {
            if settings.portable && k != "POSIXLY_CORRECT" {
                None
            } else {
                vars.get(std::ffi::OsStr::new(k)).and_then(|s| s.to_str())
            }
        })
    });
    let mounts = match bu_sys::mounts() {
        Ok(m) => m,
        Err(e) => return DIAG.error(format!("cannot read table of mounted file systems: {e}"), 1),
    };
    let mut status = 0;
    let mut rows = vec![settings.headers(&unit)];
    let mut total = Counts::default();
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    let explicit = !parsed.operands.is_empty();
    if explicit {
        for operand in parsed.operands {
            match find_mount(&mounts, Path::new(operand)) {
                Ok(m) => selected.push((m, operand.to_string_lossy())),
                Err(e) => {
                    DIAG.error(
                        format!(
                            "{}: {}",
                            Style::Locale.quote(&operand.to_string_lossy()),
                            bu_diag::file_error(&e)
                        ),
                        1,
                    );
                    status = 1;
                }
            }
        }
    } else {
        selected.extend(mounts.iter().map(|m| (m, "-".into())));
    }
    if settings.sync {
        bu_sys::sync_storage();
    }
    for (mount, file) in selected {
        if !settings.selected(mount) {
            continue;
        }
        let stat = match bu_sys::statfs(Path::new(&mount.target)) {
            Ok(s) => s,
            Err(e) => {
                DIAG.operand(&mount.target, bu_diag::file_error(&e));
                status = 1;
                continue;
            }
        };
        if !explicit
            && !settings.all
            && (stat.f_blocks == 0 || !first_mount(&mut seen, &mount.target, &stat))
        {
            continue;
        }
        let mut counts = Counts::default();
        counts.add(&stat);
        rows.push(counts.row(&settings, &unit, mount, &file));
        total.add(&stat);
    }
    if rows.len() == 1 {
        if status == 0 {
            return DIAG.error("no file systems processed", 1);
        }
        return ExitCode::FAILURE;
    }
    if settings.total {
        let label = Mount {
            source: "total".into(),
            kind: "-".into(),
            target: if settings.fields.contains(&"source") {
                "-"
            } else {
                "total"
            }
            .into(),
        };
        rows.push(total.row(&settings, &unit, &label, "-"));
    }
    DIAG.finish(
        bu_io::stdout(|out| table(out, &settings.fields, &rows)),
        status,
    )
}
