//! swapoff(8): stop swapping to devices and files.
#![forbid(unsafe_code)]
use bu_diag::file_error;
use bu_opt::{Arg::*, Spec};
use bu_swap::system::{self, Active, Tag};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "swapoff";
const HELP: &str = "Usage: swapoff [options] [AREA...]
Stop swapping to devices and files, and bring their pages back to memory.

  -a, --all      every area in use, and the swap entries of /etc/fstab
  -v, --verbose  say what is done
  -h, --help     show this help and exit
  -V, --version  show the version and exit

AREA is a path, LABEL=, UUID=, PARTLABEL=, PARTUUID=, -L LABEL, or -U UUID.

Exit status: 0 done, 2 not enough memory, 4 another failure, 16 usage error
or not the superuser, 32 every area of -a failed, 64 some of them failed,
and 255 no such area. The statuses of several areas are combined with a
bitwise OR.
";

// The statuses that swapoff(8) lists.
const NO_MEMORY: u8 = 2;
const FAILED: u8 = 4;
const USAGE: u8 = 16;
const ALL_FAILED: u8 = 32;
const SOME_FAILED: u8 = 64;
/// The status when a tag names no area, which the manual does not list.
const NOT_FOUND: u8 = 255;

// errno(3): the same numbers on every host here, but for ENOSYS.
const EPERM: i32 = 1;
const ENOENT: i32 = 2;
const ENOMEM: i32 = 12;
const EINVAL: i32 = 22;

struct Run<'a> {
    root: &'a Path,
    disable: &'a mut dyn FnMut(&Path) -> io::Result<()>,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    verbose: bool,
}

/// The caller may not stop any area, so the command ends at once.
struct NotAllowed;

impl Run<'_> {
    fn announce(&mut self, name: &OsStr) {
        if self.verbose {
            let _ = self.out.write_all(&[b"swapoff ", name.as_bytes(), b"\n"].concat());
        }
    }

    /// Stop one area, which messages call `name`. For an area of fstab,
    /// `configured`, it is no failure that it is not there or not in use.
    fn disable(&mut self, name: &OsStr, path: &Path, configured: bool) -> Result<u8, NotAllowed> {
        let Err(error) = (self.disable)(path) else { return Ok(0) };
        let code = error.raw_os_error();
        if code == Some(EPERM) {
            let _ = writeln!(self.err, "{NAME}: Not superuser.");
            return Err(NotAllowed);
        }
        if configured && matches!(code, Some(EINVAL | ENOENT)) {
            return Ok(0);
        }
        let _ = write!(self.err, "{NAME}: ");
        let _ = self.err.write_all(name.as_bytes());
        let _ = writeln!(self.err, ": swapoff failed: {}", file_error(&error));
        Ok(if code == Some(ENOMEM) { NO_MEMORY } else { FAILED })
    }

    /// The area a tag names: a file in use whose header has it, or a device.
    /// `shown` is the area's name in the message when there is none.
    fn find(&mut self, tag: Tag, shown: &OsStr) -> Option<PathBuf> {
        // A file in use is not among the devices, so its header tells.
        for area in system::active(self.root).unwrap_or_default().iter().rev().filter(|area| area.kind == "file") {
            match names(area) {
                Ok(Some((uuid, label))) if tag.names(&uuid, &label) => return Some(PathBuf::from(&area.name)),
                Ok(_) => {}
                Err(e) => {
                    let _ = write!(self.err, "{NAME}: ");
                    let _ = self.err.write_all(area.name.as_bytes());
                    let _ = writeln!(self.err, ": unable to probe device: {}", file_error(&e));
                }
            }
        }
        let device = tag.device(self.root);
        if device.is_none() {
            self.missing(shown);
        }
        device
    }

    fn missing(&mut self, name: &OsStr) {
        let _ = write!(self.err, "{NAME}: cannot find the device for ");
        let _ = self.err.write_all(name.as_bytes());
        let _ = writeln!(self.err);
    }

    /// Stop an area given by path or tag.
    fn area(&mut self, spec: &OsStr) -> Result<u8, NotAllowed> {
        self.announce(spec);
        let path = match Tag::parse(spec) {
            Some(tag) => self.find(tag, spec),
            None if spec.is_empty() => {
                self.missing(spec);
                None
            }
            None => Some(spec.into()),
        };
        path.map_or(Ok(NOT_FOUND), |path| self.disable(spec, &path, false))
    }

    /// -a: the areas in use, last first, then what else fstab lists.
    fn all(&mut self) -> Result<u8, NotAllowed> {
        let active = match system::active(self.root) {
            Ok(active) => active,
            // A kernel without swap has no such file, and nothing in use.
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                let _ = writeln!(self.err, "{NAME}: cannot open /proc/swaps: {}", file_error(&e));
                return Ok(FAILED);
            }
        };
        let (mut failed, mut stopped) = (false, false);
        let mut count = |status| if status == 0 { stopped = true } else { failed = true };
        for area in active.iter().rev() {
            self.announce(&area.name);
            count(self.disable(&area.name, Path::new(&area.name), false)?);
        }
        let entries = system::configured(&self.root.join("etc/fstab"), &mut |_| {}).unwrap_or_default();
        for entry in entries {
            let path = match Tag::parse(&entry.source) {
                Some(tag) => self.find(tag, &entry.source),
                None => Some(PathBuf::from(&entry.source)),
            };
            let Some(path) = path else {
                self.announce(&entry.source);
                continue;
            };
            let path = fs::canonicalize(&path).unwrap_or(path);
            if !active.iter().any(|area| area.name == path.as_os_str()) {
                self.announce(&entry.source);
                // Only a failure counts: the area was most likely not in use.
                if self.disable(&entry.source, &path, true)? != 0 {
                    count(FAILED);
                }
            }
        }
        Ok(match (failed, stopped) {
            (false, _) => 0,
            (true, false) => ALL_FAILED,
            (true, true) => SOME_FAILED,
        })
    }
}

/// The UUID and label in the header of an area in use.
fn names(area: &Active) -> io::Result<Option<([u8; 16], Vec<u8>)>> {
    let mut file = File::open(&area.name)?;
    if bu_swap::scan(&mut file, 0)?.is_empty() {
        return Ok(None);
    }
    bu_swap::read_names(&mut file).map(Some)
}

/// Run the command on the system under `root`, with `disable` for the system
/// call, and return its exit status.
pub fn run(
    args: &[OsString],
    root: &Path,
    disable: &mut dyn FnMut(&Path) -> io::Result<()>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let table = [
        Spec::new("all", Some('a'), Flag),
        Spec::new("verbose", Some('v'), Flag),
        Spec::short_value("label", 'L'),
        Spec::short_value("uuid", 'U'),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let (mut all, mut verbose, mut tags) = (false, false, Vec::new());
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => return out.write_all(HELP.as_bytes()).is_err().into(),
            "version" => {
                return writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"))).is_err().into()
            }
            "all" => all = true,
            "verbose" => verbose = true,
            "label" => tags.push(Tag { name: "LABEL", value }),
            _ => tags.push(Tag { name: "UUID", value }),
        }
    }
    let empty = !all && tags.is_empty() && parsed.operands.is_empty();
    let reason = result.err().or_else(|| empty.then(|| "bad usage".into()));
    if let Some(reason) = reason {
        let _ = err.write_all(&[NAME.as_bytes(), b": ", reason.as_bytes(), b"\n"].concat());
        let _ = writeln!(err, "Try '{NAME} --help' for more information.");
        return USAGE;
    }
    let mut run = Run { root, disable, out, err, verbose };
    let stop = || {
        let mut status = 0;
        for tag in tags {
            status |= match run.find(tag, tag.value) {
                Some(path) => {
                    run.announce(path.as_os_str());
                    run.disable(path.as_os_str(), &path, false)?
                }
                None => NOT_FOUND,
            };
        }
        for spec in &parsed.operands {
            status |= run.area(spec)?;
        }
        if all {
            status |= run.all()?;
        }
        Ok(status)
    };
    stop().unwrap_or_else(|NotAllowed| USAGE)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let (out, err) = (&mut io::stdout().lock(), &mut io::LineWriter::new(io::stderr().lock()));
    let status = run(&args, Path::new("/"), &mut bu_sys::swap::off, out, err);
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
