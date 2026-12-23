//! Process, descriptor, and limit calls for the shell. A shell names
//! descriptors by number, as its scripts do, and some of them are closed.
//!
//! The caller must run one thread, and must not hold a std handle on a
//! number it closes or replaces here.
#[cfg(not(target_os = "breenix"))]
use super::os;
use super::{flag_word, FlagWord, Signal, SignalSet};
use std::{
    ffi::{c_char, CStr, CString},
    io,
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
        unix::process::ExitStatusExt,
    },
    process::ExitStatus,
    ptr,
};

#[cfg(not(target_os = "breenix"))]
use os::abi as limits;

/// getrlimit(2) numbers of our own kernel, which are Linux's.
#[cfg(target_os = "breenix")]
mod limits {
    pub const RLIMIT_CPU: i32 = 0;
    pub const RLIMIT_FSIZE: i32 = 1;
    pub const RLIMIT_DATA: i32 = 2;
    pub const RLIMIT_STACK: i32 = 3;
    pub const RLIMIT_CORE: i32 = 4;
    pub const RLIMIT_NPROC: i32 = 6;
    pub const RLIMIT_NOFILE: i32 = 7;
    pub const RLIMIT_AS: i32 = 9;
    pub const RLIM_INFINITY: u64 = u64::MAX;
}

#[cfg(target_os = "breenix")]
const F_DUPFD_CLOEXEC: i32 = 1030;
#[cfg(not(target_os = "breenix"))]
use os::abi::F_DUPFD_CLOEXEC;

/// open(2) flags. Our own kernel uses Linux's numbers.
#[cfg(target_os = "breenix")]
mod open_flags {
    pub const O_CREAT: u32 = 0x40;
    pub const O_EXCL: u32 = 0x80;
    pub const O_TRUNC: u32 = 0x200;
    pub const O_APPEND: u32 = 0x400;
    pub const O_CLOEXEC: u32 = 0x80000;
}
#[cfg(target_os = "breenix")]
use open_flags::O_CLOEXEC;
#[cfg(target_os = "breenix")]
pub use open_flags::{O_APPEND, O_CREAT, O_EXCL, O_TRUNC};
#[cfg(not(target_os = "breenix"))]
use os::abi::O_CLOEXEC;
#[cfg(not(target_os = "breenix"))]
pub use os::abi::{O_APPEND, O_CREAT, O_EXCL, O_TRUNC};
/// The access modes are the same everywhere.
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;

fn check(result: i32) -> io::Result<i32> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

/// Close the standard descriptors the caller left closed, which std opens at
/// startup.
pub fn close_missing_stdio() {
    crate::stdio::close_missing();
}

pub enum Fork {
    Child,
    Parent(i32),
}

/// Copy the calling process.
pub fn fork() -> io::Result<Fork> {
    extern "C" {
        fn fork() -> i32;
    }
    // SAFETY: fork(2) takes no arguments. The caller runs one thread, so the
    // child inherits no lock held by another one. Std only spawns programs.
    Ok(match check(unsafe { fork() })? {
        0 => Fork::Child,
        pid => Fork::Parent(pid),
    })
}

/// Replace the process. Std's exec would also reset the signal mask and
/// SIGPIPE. This returns only on failure.
pub fn execute(path: &CStr, args: &[CString], env: &[CString]) -> io::Error {
    replace_program(path, &Strings::new(args.to_vec()), &Strings::new(env.to_vec()))
}

/// Terminated strings with the null-terminated array of pointers to them that
/// execve(2) reads.
struct Strings {
    pointers: Vec<*const c_char>,
    /// The pointers lead into these, whose bytes stay where they are when the
    /// vector moves.
    _owned: Vec<CString>,
}
impl Strings {
    fn new(owned: Vec<CString>) -> Self {
        let pointers = owned.iter().map(|s| s.as_ptr()).chain([ptr::null()]).collect();
        Self { pointers, _owned: owned }
    }
}

fn replace_program(path: &CStr, args: &Strings, env: &Strings) -> io::Error {
    extern "C" {
        fn execve(
            path: *const c_char,
            args: *const *const c_char,
            env: *const *const c_char,
        ) -> i32;
    }
    // SAFETY: execve(2) only reads the terminated path and two
    // null-terminated arrays of terminated strings, which outlive the call.
    // Std cannot pass an entry that is not NAME=VALUE.
    unsafe { execve(path.as_ptr(), args.pointers.as_ptr(), env.pointers.as_ptr()) };
    io::Error::last_os_error()
}

/// An environment to start a program with, at an address that is known before
/// the execve(2) call.
pub struct Environment {
    strings: Strings,
    path: Option<std::ffi::OsString>,
}

impl Environment {
    /// A copy of this process's environment.
    pub fn current() -> Self {
        Self::new(&std::env::vars_os().collect::<Vec<_>>())
    }

    pub fn new(entries: &[(std::ffi::OsString, std::ffi::OsString)]) -> Self {
        let string = |(name, value): &(std::ffi::OsString, std::ffi::OsString)| {
            let bytes = [name.as_encoded_bytes(), b"=", value.as_encoded_bytes()].concat();
            // The environment and the account files hold no NUL.
            CString::new(bytes).ok()
        };
        Self {
            strings: Strings::new(entries.iter().filter_map(string).collect()),
            path: entries.iter().find(|(name, _)| name == "PATH").map(|(_, value)| value.clone()),
        }
    }

    /// The third argument of the execve(2) calls that `exec` makes.
    pub fn address(&self) -> u64 {
        self.strings.pointers.as_ptr() as u64
    }

    /// Replace the process with the program `words` names, found through this
    /// environment's PATH as execvp(3) finds it. This returns only on failure.
    pub fn exec(&self, words: &[&std::ffi::OsStr]) -> io::Error {
        let Some(name) = words.first().map(|name| name.as_encoded_bytes()) else {
            return io::ErrorKind::NotFound.into();
        };
        let paths = match &self.path {
            _ if name.contains(&b'/') => vec![name.to_vec()],
            _ if name.is_empty() => Vec::new(),
            path => path
                .as_ref()
                .map_or(&b"/bin:/usr/bin"[..], |path| path.as_encoded_bytes())
                .split(|&b| b == b':')
                .map(|dir| if dir.is_empty() { name.to_vec() } else { [dir, b"/", name].concat() })
                .collect(),
        };
        self.exec_first(&paths, words)
    }

    /// Replace the process with the first of the programs `paths` names that
    /// starts. Its arguments are `words`, whose first is its name. This returns
    /// only on failure.
    pub fn exec_first(&self, paths: &[Vec<u8>], words: &[&std::ffi::OsStr]) -> io::Error {
        let string = |bytes: &[u8]| CString::new(bytes).map_err(io::Error::from);
        let args: io::Result<Vec<CString>> = words.iter().map(|word| string(word.as_encoded_bytes())).collect();
        let args = match args {
            Ok(args) => Strings::new(args),
            Err(e) => return e,
        };
        let mut found = io::Error::from_raw_os_error(2);
        for path in paths {
            let error = match string(path) {
                Ok(path) => replace_program(&path, &args, &self.strings),
                Err(e) => return e,
            };
            match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {}
                // Go on looking, but report this if nothing else is found.
                io::ErrorKind::PermissionDenied => found = error,
                _ => return error,
            }
        }
        found
    }
}

/// Wait for one child, or for any when `pid` is -1. An empty result means that
/// a child still runs and `hang` was false. With `changes`, a child that stops
/// or continues counts too. A status without a code or a signal means that it
/// continued.
pub fn wait(pid: i32, hang: bool, changes: bool) -> io::Result<Option<(i32, ExitStatus)>> {
    extern "C" {
        fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    }
    // waitpid(2). The four systems share the first two values.
    const WNOHANG: i32 = 1;
    const WUNTRACED: i32 = 2;
    const WCONTINUED: i32 = if cfg!(target_os = "macos") {
        0x10
    } else if cfg!(target_os = "freebsd") {
        4
    } else {
        8
    };
    let hang = if hang { 0 } else { WNOHANG };
    let changes = if changes { WUNTRACED | WCONTINUED } else { 0 };
    let mut status = 0;
    // SAFETY: waitpid(2) writes one i32 to the exclusive local. Std waits only
    // for a child it spawned.
    let pid = check(unsafe { waitpid(pid, &mut status, hang | changes) })?;
    Ok((pid != 0).then(|| (pid, ExitStatus::from_raw(status))))
}

/// The process group of the caller.
pub fn own_group() -> i32 {
    extern "C" {
        fn getpgrp() -> i32;
    }
    // SAFETY: getpgrp(2) only returns an integer and cannot fail. Std does
    // not report process groups.
    unsafe { getpgrp() }
}

/// Move a process, or the caller if `pid` is 0, into a group. The group 0
/// stands for a new one that the process leads.
pub fn set_group(pid: i32, group: i32) -> io::Result<()> {
    extern "C" {
        fn setpgid(pid: i32, group: i32) -> i32;
    }
    // SAFETY: setpgid(2) takes two integers and checks both. Std sets a group
    // only for a program that it spawns.
    check(unsafe { setpgid(pid, group) }).map(|_| ())
}

/// The session of a process, or of the caller if `pid` is 0.
pub fn session_of(pid: i32) -> io::Result<i32> {
    #[cfg(target_os = "breenix")]
    return libbreenix::process::getsid(pid)
        .map(|sid| sid.raw() as i32)
        .map_err(|libbreenix::error::Error::Os(errno)| io::Error::from_raw_os_error(errno as i32));
    #[cfg(not(target_os = "breenix"))]
    {
        extern "C" {
            fn getsid(pid: i32) -> i32;
        }
        // SAFETY: getsid(2) takes one integer and checks it. Std does not
        // report sessions.
        check(unsafe { getsid(pid) })
    }
}

/// The foreground group of a terminal, or -1 if `fd` is not our terminal.
pub fn foreground_group(fd: i32) -> i32 {
    extern "C" {
        fn tcgetpgrp(fd: i32) -> i32;
    }
    // SAFETY: tcgetpgrp(3) takes one integer and checks it. Std has no job
    // control.
    unsafe { tcgetpgrp(fd) }
}

/// Put a group in the foreground. A caller in the background stops, unless it
/// blocks or ignores SIGTTOU.
pub(crate) fn set_foreground_group(fd: i32, group: i32) -> io::Result<()> {
    extern "C" {
        fn tcsetpgrp(fd: i32, group: i32) -> i32;
    }
    // SAFETY: tcsetpgrp(3) takes two integers and checks both. Std has no
    // job control.
    check(unsafe { tcsetpgrp(fd, group) }).map(|_| ())
}

/// Put a group in the foreground, also from the background.
pub fn give_terminal(fd: i32, group: i32) -> io::Result<()> {
    let mut stops = SignalSet::default();
    stops.insert(Signal::TTOU);
    let old = stops.block()?;
    let result = set_foreground_group(fd, group);
    old.restore()?;
    result
}

/// Open a file, closed on exec. Unlike std, this returns when a signal
/// interrupts it, as it can while a FIFO waits for its other end.
pub fn open(path: &CStr, flags: u32) -> io::Result<OwnedFd> {
    extern "C" {
        fn open(path: *const c_char, flags: i32, ...) -> i32;
    }
    const MODE: u32 = 0o666;
    let flags = (flags | O_CLOEXEC) as i32;
    // SAFETY: open(2) only reads the terminated path, and takes the mode as an
    // integer. Std retries an interrupted call.
    let fd = check(unsafe { open(path.as_ptr(), flags, MODE) })?;
    // SAFETY: the call above returned this new descriptor, so this is its
    // only owner. Std has no safe way to own a number.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Make `to` another name for `from` that stays open across exec.
pub fn replace(from: i32, to: i32) -> io::Result<()> {
    extern "C" {
        fn dup2(from: i32, to: i32) -> i32;
    }
    if from == to {
        // dup2(2) would leave the flag as it is.
        return crate::launch::inherit(from, false);
    }
    // SAFETY: dup2(2) takes two integers and checks both. The caller holds no
    // handle on the replaced number. Std duplicates only to a new number.
    check(unsafe { dup2(from, to) }).map(|_| ())
}

/// Duplicate a descriptor to the first free number from `least` up, closed on
/// exec.
pub fn duplicate(fd: i32, least: i32) -> io::Result<i32> {
    extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
    }
    // Our own C library reads the argument as a 64-bit word.
    #[cfg(target_os = "breenix")]
    let least = least as u64;
    // SAFETY: the command takes an integer, not a pointer, and fcntl(2) checks
    // both numbers. Std cannot choose the new number.
    check(unsafe { fcntl(fd, F_DUPFD_CLOEXEC, least) })
}

/// Scripts can use the numbers 0 to 9 freely, so a shell keeps its own
/// descriptors above them.
pub const FIRST_COPY: i32 = 10;

/// Duplicate a descriptor for the shell itself, out of the way of scripts.
pub fn duplicate_owned(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    let copy = duplicate(fd.as_raw_fd(), FIRST_COPY)?;
    // SAFETY: the call above returned this new descriptor, so this is its
    // only owner. Std cannot choose the new number.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

pub fn close(fd: i32) {
    extern "C" {
        fn close(fd: i32) -> i32;
    }
    // SAFETY: close(2) takes one integer and checks it. The caller holds no
    // handle on the number. Std closes only a descriptor it owns.
    unsafe { close(fd) };
}

/// Whether the number is open, and if so whether for reading and writing.
pub fn access(fd: i32) -> io::Result<(bool, bool)> {
    // fcntl(2) and open(2). O_ACCMODE and its values are the same everywhere.
    let mode = flag_word(fd, FlagWord::GetStatus, 0)? & 3;
    Ok((mode != 1, mode != 0))
}

pub fn read(fd: i32, bytes: &mut [u8]) -> io::Result<usize> {
    extern "C" {
        fn read(fd: i32, buffer: *mut u8, count: usize) -> isize;
    }
    // SAFETY: read(2) writes at most bytes.len() bytes to the exclusive slice.
    // Std's own handle buffers input that a child should read.
    let count = unsafe { read(fd, bytes.as_mut_ptr(), bytes.len()) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count as usize)
}

pub fn write(fd: i32, bytes: &[u8]) -> io::Result<usize> {
    extern "C" {
        fn write(fd: i32, buffer: *const u8, count: usize) -> isize;
    }
    // SAFETY: write(2) only reads bytes.len() bytes of the live slice. Std's
    // own handles hide a closed descriptor.
    let count = unsafe { write(fd, bytes.as_ptr(), bytes.len()) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count as usize)
}

/// Return unread bytes to a seekable file. A pipe or terminal fails.
pub fn seek_back(fd: i32, count: usize) -> io::Result<()> {
    extern "C" {
        fn lseek(fd: i32, offset: i64, from: i32) -> i64;
    }
    const SEEK_CUR: i32 = 1;
    // SAFETY: lseek(2) takes three integers and checks them. Std seeks only in
    // a File it owns.
    if unsafe { lseek(fd, -(count as i64), SEEK_CUR) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn parent_id() -> u32 {
    std::os::unix::process::parent_id()
}

/// User and system seconds of this process, then of its reaped children.
pub fn times() -> io::Result<[f64; 4]> {
    #[cfg(not(target_os = "breenix"))]
    extern "C" {
        fn getrusage(who: i32, usage: *mut Record) -> i32;
    }
    // getrusage(2). A timeval is two 64-bit words, and macOS pads the second,
    // which child_usage checks for the same record from wait4(2).
    #[repr(C)]
    #[derive(Default)]
    struct Time {
        sec: i64,
        usec: [i32; 2],
    }
    #[repr(C)]
    #[derive(Default)]
    struct Record {
        times: [Time; 2],
        rest: [i64; 14],
    }
    const RUSAGE_SELF: i32 = 0;
    const RUSAGE_CHILDREN: i32 = -1;
    let mut seconds = [0.0; 4];
    for (who, out) in [RUSAGE_SELF, RUSAGE_CHILDREN]
        .into_iter()
        .zip(seconds.chunks_mut(2))
    {
        let mut record = Record::default();
        #[cfg(not(target_os = "breenix"))]
        // SAFETY: getrusage(2) writes one 144-byte record to the exclusive
        // local. Std does not report CPU time.
        check(unsafe { getrusage(who, &mut record) })?;
        // Our C library defines getrusage(2) only for the hosted toolchain.
        #[cfg(target_os = "breenix")]
        {
            use libbreenix::{raw, syscall::nr};
            let usage: *mut Record = &mut record;
            // SAFETY: as above, with the arguments in the kernel's registers.
            let status = unsafe { raw::syscall2(nr::GETRUSAGE, who as u64, usage as u64) } as i64;
            if status < 0 {
                return Err(io::Error::from_raw_os_error(-status as i32));
            }
        }
        for (out, Time { sec, usec }) in out.iter_mut().zip(record.times) {
            // Microseconds are below one million, and the targets are little-endian, so the low half holds them.
            *out = sec as f64 + f64::from(usec[0]) / 1e6;
        }
    }
    Ok(seconds)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Cpu = limits::RLIMIT_CPU as isize,
    FileSize = limits::RLIMIT_FSIZE as isize,
    Data = limits::RLIMIT_DATA as isize,
    Stack = limits::RLIMIT_STACK as isize,
    Core = limits::RLIMIT_CORE as isize,
    Processes = limits::RLIMIT_NPROC as isize,
    Files = limits::RLIMIT_NOFILE as isize,
    AddressSpace = limits::RLIMIT_AS as isize,
}

/// The soft and hard limits, where an absent one is unlimited.
pub fn limit(which: Limit) -> io::Result<[Option<u64>; 2]> {
    extern "C" {
        fn getrlimit(which: i32, limits: *mut [u64; 2]) -> i32;
    }
    let mut values = [0; 2];
    // SAFETY: getrlimit(2) writes two 64-bit words to the exclusive array. Std
    // has no resource limits.
    check(unsafe { getrlimit(which as i32, &mut values) })?;
    Ok(values.map(|v| (v < limits::RLIM_INFINITY).then_some(v)))
}

pub fn set_limit(which: Limit, values: [Option<u64>; 2]) -> io::Result<()> {
    extern "C" {
        fn setrlimit(which: i32, limits: *const [u64; 2]) -> i32;
    }
    let values = values.map(|v| v.unwrap_or(limits::RLIM_INFINITY));
    // SAFETY: setrlimit(2) only reads two 64-bit words of the live array. Std
    // has no resource limits.
    check(unsafe { setrlimit(which as i32, &values) }).map(|_| ())
}

/// The home directory in a user's account entry.
pub fn home_directory(name: &[u8]) -> Option<Vec<u8>> {
    #[cfg(not(target_os = "breenix"))]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(os::posix::identity::user_by_name(name)?.home.into_vec())
    }
    #[cfg(target_os = "breenix")]
    {
        use io::BufRead;
        let table = std::fs::File::open("/etc/passwd").ok()?;
        for line in io::BufReader::new(table).split(b'\n') {
            let line = line.ok()?;
            let entry = crate::identity::parse::Passwd::parse(&line);
            if let Some(entry) = entry.filter(|entry| entry.fields[0] == name) {
                return Some(entry.fields[5].to_vec());
            }
        }
        None
    }
}
