//! getino(1): print the inode number of a process's pidfd, or of one of its
//! namespaces.
//!
//! A process descriptor comes from pidfd_open(2). Where the kernel gives each
//! process's descriptors their own inode (Linux 6.9), that number names the
//! process even after its ID is used again, so `PID:INODE` picks a process
//! only while it is still the same one. The messages are util-linux 2.42.4's,
//! observed as a black box (tools/bcapture/getino.Dockerfile).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_sys::namespace::{filesystem_type, PIDFS_MAGIC};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    process::ExitCode,
};

const NAME: &str = "getino";

/// The namespace options with their names under /proc/PID/ns (namespaces(7)).
const NAMESPACES: &[(&str, &str)] = &[
    ("cgroupns", "cgroup"),
    ("ipcns", "ipc"),
    ("mntns", "mnt"),
    ("netns", "net"),
    ("pidns", "pid"),
    ("timens", "time"),
    ("userns", "user"),
    ("utsns", "uts"),
];

const TABLE: &[Spec] = &[
    Spec::new("pidfs", None, Flag),
    Spec::new("cgroupns", None, Flag),
    Spec::new("ipcns", None, Flag),
    Spec::new("mntns", None, Flag),
    Spec::new("netns", None, Flag),
    Spec::new("pidns", None, Flag),
    Spec::new("timens", None, Flag),
    Spec::new("userns", None, Flag),
    Spec::new("utsns", None, Flag),
    Spec::new("print-pid", Some('p'), Flag),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];

const HELP: &str = "
Usage:
 getino [options] PID[:INODE]...

Print the inode number of each process's pidfd, or of one of its namespaces.

Options:
     --pidfs      the pidfd (the default)
     --cgroupns   the cgroup namespace
     --ipcns      the IPC namespace
     --mntns      the mount namespace
     --netns      the network namespace
     --pidns      the PID namespace
     --timens     the time namespace
     --userns     the user namespace
     --utsns      the UTS namespace
 -p, --print-pid  print each PID and a colon before its inode number

 -h, --help       show this help and exit
 -V, --version    show the version and exit

See getino(1).
";

/// What the command asks of the kernel.
pub trait Kernel {
    /// A held process, so its ID keeps its meaning.
    type Process;
    fn open(&mut self, pid: i32) -> io::Result<Self::Process>;
    /// The inode number of the process descriptor, or None where the kernel
    /// gives a process no number of its own.
    fn inode(&mut self, process: &Self::Process) -> io::Result<Option<u64>>;
    /// The inode number of a namespace of the process.
    fn namespace(&mut self, process: &Self::Process, pid: i32, kind: &str) -> io::Result<u64>;
    /// Whether the held process has not ended, so that its ID is still its own.
    fn alive(&mut self, process: &Self::Process) -> io::Result<bool>;
}

struct System;
impl Kernel for System {
    type Process = File;
    fn open(&mut self, pid: i32) -> io::Result<File> {
        bu_sys::namespace::open_process(pid).map(File::from)
    }
    fn inode(&mut self, process: &File) -> io::Result<Option<u64>> {
        // Elsewhere all process descriptors share one inode.
        if filesystem_type(process.as_fd())? != PIDFS_MAGIC {
            return Ok(None);
        }
        process.metadata().map(|m| Some(m.ino()))
    }
    fn alive(&mut self, process: &File) -> io::Result<bool> {
        // A process descriptor turns readable when its process ends:
        // pidfd_open(2).
        Ok(!bu_sys::terminal::poll_inputs(&[process.as_fd()], 0)?[0])
    }
    fn namespace(&mut self, _: &File, pid: i32, kind: &str) -> io::Result<u64> {
        // The link leads to a file on nsfs, whose inode names the namespace.
        std::fs::metadata(format!("/proc/{pid}/ns/{kind}")).map(|m| m.ino())
    }
}

/// `PID` or `PID:INODE`, each a positive number.
fn operand(arg: &OsStr) -> Result<(i32, Option<u64>), bu_intarg::Bad> {
    let mut parts = arg.as_bytes().splitn(2, |&b| b == b':');
    let mut number = |max: i64| parts.next().map(|part| positive(part, max)).transpose();
    let pid = number(i32::MAX.into())?.unwrap_or_default();
    let inode = number(i64::MAX)?;
    Ok((pid as i32, inode.map(|n| n as u64)))
}

/// A positive decimal number. One that starts with 0 and goes on as something
/// else is out of range rather than malformed, as strtol(3) reads its 0 first.
fn positive(text: &[u8], max: i64) -> Result<i64, bu_intarg::Bad> {
    match bu_intarg::decimal(OsStr::from_bytes(text), 1, max) {
        Err(bu_intarg::Bad::Invalid) if text.first() == Some(&b'0') => Err(bu_intarg::Bad::Range),
        result => result,
    }
}

/// Run getino with `args`, its arguments after its name.
pub fn run<K: Kernel>(args: &[OsString], kernel: &mut K, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let mut fail = |message: String| {
        let _ = writeln!(err, "{NAME}: {message}");
        1
    };
    let usage = |reason: String| format!("{reason}\nTry '{NAME} --help' for more information.");
    let parsed = match bu_opt::getopt_native(TABLE, args) {
        Ok(parsed) => parsed,
        Err(reason) => return fail(usage(reason.to_string_lossy().into_owned())),
    };
    let mut chosen: Option<&str> = None;
    let mut print_pid = false;
    for option in &parsed.options {
        match option.name {
            "help" => return u8::from(out.write_all(HELP.as_bytes()).is_err()),
            "version" => {
                return u8::from(writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"))).is_err())
            }
            "print-pid" => print_pid = true,
            name => match chosen {
                Some(first) if first != name => {
                    return fail(format!("options --{first} and --{name} cannot be combined"))
                }
                _ => chosen = Some(name),
            },
        }
    }
    if parsed.operands.is_empty() {
        return fail(usage("no process specified".into()));
    }
    let kind = NAMESPACES.iter().find(|(option, _)| Some(*option) == chosen).map(|(_, kind)| *kind);
    for arg in parsed.operands {
        let shown = arg.to_string_lossy();
        let (pid, expected) = match operand(arg) {
            Ok(operand) => operand,
            Err(bu_intarg::Bad::Invalid) => return fail(format!("invalid PID argument '{shown}': Invalid argument")),
            Err(bu_intarg::Bad::Range) => {
                return fail(format!("invalid PID argument '{shown}': {}", bu_intarg::RANGE_TEXT))
            }
        };
        let unavailable = |reason: &str| format!("failed to obtain a valid file descriptor for PID {pid}: {reason}");
        let process = match kernel.open(pid) {
            Ok(process) => process,
            Err(e) => return fail(unavailable(&bu_diag::file_error(&e))),
        };
        const GONE: &str = "No such process";
        let own = match kernel.inode(&process) {
            Ok(inode) => inode,
            Err(e) => return fail(unavailable(&bu_diag::file_error(&e))),
        };
        if own.is_none() && (kind.is_none() || expected.is_some()) {
            return fail(format!(
                "the kernel gives PID {pid} no inode number of its own, which needs pidfs (Linux 6.9)"
            ));
        }
        // Another inode number means that the PID names another process now.
        if expected.is_some() && expected != own {
            return fail(unavailable(GONE));
        }
        let inode = match kind {
            None => own.unwrap_or_default(),
            Some(kind) => {
                let found = kernel.namespace(&process, pid, kind);
                // The PID was this process's own all along if the process is
                // still there. If not, the answer can be about another one.
                match kernel.alive(&process) {
                    Ok(true) => {}
                    Ok(false) => return fail(unavailable(GONE)),
                    Err(e) => return fail(unavailable(&bu_diag::file_error(&e))),
                }
                match found {
                    Ok(inode) => inode,
                    Err(e) => {
                        let reason = bu_diag::file_error(&e);
                        return fail(format!("failed to read the {kind} namespace of PID {pid}: {reason}"));
                    }
                }
            }
        };
        let written = if print_pid { writeln!(out, "{pid}:{inode}") } else { writeln!(out, "{inode}") };
        if let Err(e) = written {
            return fail(format!("write error: {}", bu_diag::file_error(&e)));
        }
    }
    0
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, &mut System, &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
