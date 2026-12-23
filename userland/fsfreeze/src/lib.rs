//! fsfreeze(8): suspend or resume writes to a mounted filesystem, through the
//! FIFREEZE and FITHAW requests on its directory (bu-sys's `persona` module
//! names their source). The kernel decides who may freeze (root) and which
//! filesystems can be frozen; the command reports its answer.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    os::unix::fs::MetadataExt,
    path::Path,
    process::ExitCode,
};

const NAME: &str = "fsfreeze";
const HELP: &str = "
Usage:
 fsfreeze [options] <mountpoint>

Suspend writes to the filesystem mounted at <mountpoint>, or resume them.

Options:
 -f, --freeze      freeze the filesystem: wait for writes in progress, flush
                   it, and hold new writers until it is unfrozen
 -u, --unfreeze    unfreeze the filesystem

 -h, --help        show this help and exit
 -V, --version     show the version and exit

See fsfreeze(8).
";

/// What the command asks of the kernel.
pub trait Kernel {
    /// Open the named file for reading, following links.
    fn open(&mut self, path: &OsStr) -> io::Result<File>;
    /// The device and inode numbers of the directory above the open one,
    /// its `..`, looked up in it and not by name, so a mount or rename
    /// since the open cannot put another directory there.
    fn parent(&mut self, directory: &File) -> io::Result<(u64, u64)>;
    /// FIFREEZE (`freeze`) or FITHAW on the open directory.
    fn freeze(&mut self, directory: &File, freeze: bool) -> io::Result<()>;
}

struct System;
impl Kernel for System {
    fn open(&mut self, path: &OsStr) -> io::Result<File> {
        File::open(path)
    }
    fn parent(&mut self, directory: &File) -> io::Result<(u64, u64)> {
        let above = bu_sys::Entry { parent: Some(directory), name: Path::new("..") }.status()?;
        Ok((above.st_dev, above.st_ino))
    }
    fn freeze(&mut self, directory: &File, freeze: bool) -> io::Result<()> {
        bu_sys::persona::freeze(directory, freeze)
    }
}

fn fail(err: &mut dyn Write, message: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}");
    1
}

fn usage(err: &mut dyn Write, reason: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    1
}

pub fn run(args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("freeze", Some('f'), Flag),
        Spec::new("unfreeze", Some('u'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let parsed = match bu_opt::parse_native(&table, args, false, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => return usage(err, reason.to_string_lossy()),
    };
    let mut action = None;
    // Options act as they are read, so a refusal comes before a later -h.
    for option in &parsed.options {
        let freeze = match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "freeze" => true,
            _ => false,
        };
        if action.is_some_and(|earlier| earlier != freeze) {
            return fail(err, "mutually exclusive arguments: --freeze --unfreeze");
        }
        action = Some(freeze);
    }
    let Some(freeze) = action else {
        return fail(err, "neither --freeze or --unfreeze specified");
    };
    let path = match parsed.operands.as_slice() {
        [] => return fail(err, "no filename specified"),
        [path] => *path,
        _ => return usage(err, "unexpected number of arguments"),
    };
    let shown = String::from_utf8_lossy(path.as_bytes());
    let directory = match kernel.open(path) {
        Ok(file) => file,
        Err(e) => return fail(err, format!("cannot open {shown}: {}", bu_diag::file_error(&e))),
    };
    let here = match directory.metadata() {
        Ok(meta) if meta.is_dir() => (meta.dev(), meta.ino()),
        Ok(_) => return fail(err, format!("{shown}: is not a directory")),
        Err(e) => return fail(err, format!("stat of {shown} failed: {}", bu_diag::file_error(&e))),
    };
    // FIFREEZE freezes whichever filesystem holds the directory, so a
    // mount point whose volume is absent would freeze the one below it,
    // perhaps the root. A freeze needs the root of a mount; a thaw goes
    // ahead, as the reference's does.
    if freeze {
        match kernel.parent(&directory) {
            Ok(parent) if mount_root(here, parent) => {}
            Ok(_) => return fail(err, format!("{shown}: is not a mount point")),
            Err(e) => return fail(err, format!("stat of {shown}/.. failed: {}", bu_diag::file_error(&e))),
        }
    }
    match kernel.freeze(&directory, freeze) {
        Ok(()) => 0,
        Err(e) => {
            let what = if freeze { "freeze" } else { "unfreeze" };
            fail(err, format!("{shown}: {what} failed: {}", bu_diag::file_error(&e)))
        }
    }
}

/// Whether a directory, by its device and inode numbers and those of the
/// directory above it, is the root of a mount: the one above is on another
/// device, or is itself, as at `/`.
fn mount_root(here: (u64, u64), parent: (u64, u64)) -> bool {
    parent.0 != here.0 || parent == here
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, &mut System, &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
