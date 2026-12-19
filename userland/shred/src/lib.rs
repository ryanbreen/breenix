#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_sys::Entry;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
use std::{
    fs::{self, File},
    io::{Read, Seek},
    os::{
        fd::AsFd,
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::Path,
};

const HELP: &str = "Usage: shred [OPTION]... FILE...
Overwrite each file in place. A dash selects standard output.
  -n, --iterations N   Make N random passes (default 3)
  -z, --zero           Finish with an additional pass of zeros
  -s, --size SIZE      Write only SIZE bytes per pass
  -x, --exact          Leave the final partial block at its original length
  -v, --verbose        Describe progress on standard error
  -u, --remove[=HOW]   Remove after writing. HOW is unlink, wipe, or wipesync
  -f, --force          Make a protected file writable if necessary
      --random-source FILE  Read overwrite bytes from FILE
      --help, --version     Show usage or release
Copies can survive on snapshots, copy-on-write filesystems, and flash media.
";

#[derive(Clone, Copy, PartialEq)]
enum Remove {
    Unlink,
    Wipe,
    Sync,
}

struct Plan {
    passes: u32,
    zero: bool,
    exact: bool,
    force: bool,
    verbose: bool,
    remove: Option<Remove>,
    size: Option<u64>,
    source: Option<File>,
}

fn label(path: &Path) -> String {
    String::from_utf8(bu_quote::Style::ShellEscape.quote_bytes(path.as_os_str().as_bytes()))
        .unwrap()
}
fn open(path: &Path, force: bool) -> io::Result<File> {
    if path == Path::new("-") {
        return Ok(File::from(io::stdout().as_fd().try_clone_to_owned()?));
    }
    let write = || File::options().write(true).open(path);
    match write() {
        Err(e) if force && e.kind() == io::ErrorKind::PermissionDenied => {
            let mode = fs::metadata(path)?.mode();
            fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200))?;
            write()
        }
        result => result,
    }
}
impl Plan {
    fn overwrite(&mut self, file: &mut File, path: &Path) -> io::Result<()> {
        let meta = file.metadata()?;
        if !meta.is_file() && self.size.is_none() {
            return Err(io::Error::other("cannot determine file size"));
        }
        let len = match self.size {
            Some(n) => n,
            None if self.exact => meta.len(),
            None => meta
                .len()
                .checked_next_multiple_of(meta.blksize().max(1))
                .ok_or(io::ErrorKind::InvalidInput)?,
        };
        let mut buf = [0; 16384];
        let total = u64::from(self.passes) + u64::from(self.zero);
        for pass in 1..=total {
            let zero = pass > u64::from(self.passes);
            if self.verbose {
                writeln!(
                    io::stderr(),
                    "shred: {}: pass {pass}/{total} ({})...",
                    label(path),
                    if zero { "000000" } else { "random" }
                )?;
            }
            file.rewind()?;
            let mut left = len;
            while left > 0 {
                let n = left.min(buf.len() as u64) as usize;
                if zero {
                    buf[..n].fill(0)
                } else if let Some(source) = &mut self.source {
                    source.read_exact(&mut buf[..n])?
                } else if bu_sys::random_bytes(&mut buf[..n])? != n {
                    return Err(io::Error::other("incomplete random input"));
                }
                file.write_all(&buf[..n])?;
                left -= n as u64;
            }
            file.sync_all()?;
        }
        if let Some(how) = self.remove.filter(|_| path != Path::new("-")) {
            file.set_len(0)?;
            file.sync_all()?;
            self.erase_name(path, how)?;
        }
        Ok(())
    }

    fn erase_name(&self, path: &Path, how: Remove) -> io::Result<()> {
        let original = label(path);
        if self.verbose {
            writeln!(io::stderr(), "shred: {original}: removing")?;
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let dir = File::open(parent)?;
        let mut name = path
            .file_name()
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_owned();
        if how != Remove::Unlink {
            for width in (1..=name.as_bytes().len()).rev() {
                // Atomic no-replace publication prevents destroying a neighboring file.
                let old = Entry {
                    parent: Some(&dir),
                    name: Path::new(&name),
                };
                for digit in '0'..='9' {
                    let next = format!("{}{digit}", "0".repeat(width - 1));
                    let entry = Entry {
                        parent: Some(&dir),
                        name: Path::new(&next),
                    };
                    match old.publish(&entry, false) {
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        result => result?,
                    }
                    if how == Remove::Sync {
                        dir.sync_all()?;
                    }
                    if self.verbose {
                        writeln!(
                            io::stderr(),
                            "shred: {}: renamed to {}",
                            label(&path.with_file_name(&name)),
                            label(&path.with_file_name(&next))
                        )?;
                    }
                    name = next.into();
                    break;
                }
            }
        }
        Entry {
            parent: Some(&dir),
            name: Path::new(&name),
        }
        .remove(false)?;
        if how == Remove::Sync {
            dir.sync_all()?;
        }
        if self.verbose {
            writeln!(io::stderr(), "shred: {original}: removed")?;
        }
        Ok(())
    }
}
fn size(s: &str) -> Option<u64> {
    if s == "0" {
        return Some(0);
    }
    match bu_human::BlockSize::parse(s)? {
        bu_human::BlockSize::Fixed(n, _) => n.get().try_into().ok(),
        _ => None,
    }
}

const OPTIONS: &[Spec] = &[
    Spec::new("iterations", Some('n'), Arg::Required),
    Spec::new("zero", Some('z'), Arg::Flag),
    Spec::new("exact", Some('x'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("size", Some('s'), Arg::Required),
    Spec::short_only("remove", 'u'),
    Spec::new("remove", None, Arg::Optional),
    Spec::new("random-source", None, Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("shred");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }

    let mut plan = Plan {
        passes: 3,
        zero: false,
        exact: false,
        force: false,
        verbose: false,
        remove: None,
        size: None,
        source: None,
    };
    for o in parsed.options {
        match o.name {
            "iterations" => {
                let Some(n) = o.value.and_then(OsStr::to_str).and_then(|s| s.parse().ok()) else {
                    return diag.error("invalid number of passes", 1);
                };
                plan.passes = n;
            }
            "zero" => plan.zero = true,
            "exact" => plan.exact = true,
            "force" => plan.force = true,
            "verbose" => plan.verbose = true,
            "size" => {
                plan.size = o.value.and_then(OsStr::to_str).and_then(size);
                if plan.size.is_none() {
                    return diag.error("invalid file size", 1);
                }
            }
            "remove" => {
                plan.remove = Some(match o.value.map(OsStr::as_bytes) {
                    None | Some(b"wipesync") => Remove::Sync,
                    Some(b"unlink") => Remove::Unlink,
                    Some(b"wipe") => Remove::Wipe,
                    _ => return diag.usage("invalid removal method", 1),
                })
            }
            "random-source" => {
                let path = o.value.unwrap();
                plan.source = Some(match File::open(path) {
                    Ok(f) => f,
                    Err(e) => return diag.operand(path, bu_diag::file_error(&e)),
                });
            }
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        return diag.usage("missing file operand", 1);
    }
    let mut status = ExitCode::SUCCESS;
    for operand in parsed.operands {
        let path = Path::new(operand);
        let mut file = match open(path, plan.force) {
            Ok(f) => f,
            Err(e) => {
                status = diag.error(
                    format_args!(
                        "{}: failed to open for writing: {}",
                        label(path),
                        bu_diag::file_error(&e)
                    ),
                    1,
                );
                continue;
            }
        };
        if let Err(e) = plan.overwrite(&mut file, path) {
            status = diag.error(
                format_args!("{}: {}", label(path), bu_diag::file_error(&e)),
                1,
            );
        }
    }
    status
}
