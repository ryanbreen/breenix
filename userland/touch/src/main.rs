use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use bu_time::{Timestamp, Zone};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

const DIAG: Diagnostics<'static> = Diagnostics("touch");
const HELP: &str = "Usage: touch [OPTION]... FILE...
Update timestamps, creating absent files by default. Use - for stdout.
  -a, -m                  Select access time, modification time or both
      --time=WORD         Select access (atime, use) or modify (mtime)
  -c, --no-create         Leave missing names alone
  -h, --no-dereference    Update the link itself without creating it
  -d, --date=WHEN         Interpret WHEN relative to now or the reference
  -r, --reference=FILE    Start from FILE's two timestamps
  -t [[CC]YY]MMDDhhmm[.ss]  Use local calendar time
  -f                      Accepted for compatibility
      --help              Display this guide
      --version           Display the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("-a", Some('a'), Arg::Flag),
    Spec::new("-m", Some('m'), Arg::Flag),
    Spec::new("-f", Some('f'), Arg::Flag),
    Spec::new("no-create", Some('c'), Arg::Flag),
    Spec::new("no-dereference", Some('h'), Arg::Flag),
    Spec::new("date", Some('d'), Arg::Required),
    Spec::new("reference", Some('r'), Arg::Required),
    Spec::new("-t", Some('t'), Arg::Required),
    Spec::new("time", None, Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

type Stamp = (i64, i64);
// The kernel resolves NOW atomically. OMIT avoids losing concurrent changes.
const NOW: Stamp = (0, 0x3fff_ffff);
const OMIT: Stamp = (0, 0x3fff_fffe);

fn update(
    path: &Path,
    [a, m]: [Stamp; 2],
    no_create: bool,
    link: bool,
) -> Result<(), (&'static str, io::Error)> {
    if path == Path::new("-") {
        return bu_sys::datetime::set_fd_times(1, a, m).map_err(|e| ("setting times of", e));
    }
    match bu_sys::set_file_times(path, a, m, link) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound && no_create => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotADirectory && !no_create && !link => {
            return Err(("cannot touch", e))
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound || link => {
            return Err(("setting times of", e))
        }
        Err(_) => (),
    }
    // Keep the descriptor through the update so a rename cannot redirect it.
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| ("cannot touch", e))?;
    bu_sys::datetime::set_fd_times(file.as_raw_fd(), a, m).map_err(|e| ("setting times of", e))
}

fn main() -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return DIAG.usage(e, 1),
    };
    let (mut access, mut modify, mut no_create, mut link) = (false, false, false, false);
    let (mut numeric, mut date, mut reference) = (None, None, None);
    for opt in parsed.options {
        let arg = opt.value.unwrap_or(OsStr::new(""));
        match opt.name {
            "-a" => access = true,
            "-m" => modify = true,
            "-f" => (),
            "no-create" => no_create = true,
            "no-dereference" => link = true,
            "time" => {
                let word = arg.to_string_lossy();
                if !word.is_empty()
                    && ["access", "atime", "use"]
                        .iter()
                        .any(|s| s.starts_with(word.as_ref()))
                {
                    access = true;
                } else if !word.is_empty()
                    && ["modify", "mtime"]
                        .iter()
                        .any(|s| s.starts_with(word.as_ref()))
                {
                    modify = true;
                } else {
                    let description =
                        "Valid arguments are:\n  - ‘atime’, ‘access’, ‘use’\n  - ‘mtime’, ‘modify’";
                    let quoted = Style::Locale.quote(&word);
                    return DIAG.usage(
                        format!("invalid argument {quoted} for ‘--time’\n{description}"),
                        1,
                    );
                }
            }
            "-t" => numeric = Some(arg.to_string_lossy()),
            "date" => date = Some(arg.to_string_lossy()),
            "reference" => reference = Some(arg),
            "help" => return DIAG.help(HELP, 0),
            "version" => return DIAG.version(env!("CARGO_PKG_VERSION"), 0),
            _ => unreachable!(),
        }
    }
    if numeric.is_some() && (date.is_some() || reference.is_some()) {
        return DIAG.usage("cannot specify times from more than one source", 1);
    }
    if parsed.operands.is_empty() {
        return DIAG.usage("missing file operand", 1);
    }
    let mut times = [NOW; 2];
    if let Some(name) = reference {
        let metadata = if link {
            fs::symlink_metadata(name)
        } else {
            fs::metadata(name)
        };
        match metadata {
            Ok(st) => times = [(st.atime(), st.atime_nsec()), (st.mtime(), st.mtime_nsec())],
            Err(e) => {
                return DIAG.error(
                    format!(
                        "failed to get attributes of {}: {}",
                        Style::ShellAlways.quote(&name.to_string_lossy()),
                        bu_diag::file_error(&e)
                    ),
                    1,
                )
            }
        }
    }
    if let Some(input) = numeric.as_ref().or(date.as_ref()) {
        let zone = match Zone::load(std::env::var("TZ").ok().as_deref()) {
            Ok(z) => z,
            Err(_) => return DIAG.error("invalid time zone", 1),
        };
        if reference.is_none() {
            let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
                return DIAG.error("clock out of range", 1);
            };
            times = [(now.as_secs() as i64, now.subsec_nanos() as i64); 2];
        }
        for stamp in &mut times {
            let result = Timestamp::new(stamp.0, stamp.1 as u32).and_then(|base| {
                if numeric.is_some() {
                    zone.parse_numeric(input, base, true)
                } else {
                    zone.parse(input, base)
                }
            });
            match result {
                Ok(time) => *stamp = (time.seconds(), i64::from(time.nanoseconds())),
                Err(_) => {
                    let kind = if numeric.is_some() {
                        "date format"
                    } else {
                        "date"
                    };
                    return DIAG.error(format!("invalid {kind} {}", Style::Locale.quote(input)), 1);
                }
            }
        }
    }
    if access != modify {
        times[usize::from(access)] = OMIT;
    }
    let mut result = ExitCode::SUCCESS;
    for name in parsed.operands {
        if let Err((context, e)) = update(Path::new(name), times, no_create, link) {
            result = DIAG.error(
                format!(
                    "{context} {}: {}",
                    Style::ShellAlways.quote(&name.to_string_lossy()),
                    bu_diag::file_error(&e)
                ),
                1,
            );
        }
    }
    result
}
