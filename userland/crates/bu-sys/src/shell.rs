//! Process, descriptor, and limit calls for the shell. A shell names
//! descriptors by number, as its scripts do, and some of them are closed.
//!
//! The caller must run one thread, and must not hold a std handle on a
//! number it closes or replaces here.
#[cfg(not(target_os = "breenix"))]
use super::os;
use super::{flag_word, FlagWord};
use std::{
    ffi::{c_char, CStr, CString},
    io,
    os::unix::process::ExitStatusExt,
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
    extern "C" {
        fn execve(
            path: *const c_char,
            args: *const *const c_char,
            env: *const *const c_char,
        ) -> i32;
    }
    fn vector(strings: &[CString]) -> Vec<*const c_char> {
        strings
            .iter()
            .map(|s| s.as_ptr())
            .chain([ptr::null()])
            .collect()
    }
    let (args, env) = (vector(args), vector(env));
    // SAFETY: execve(2) only reads the terminated path and two
    // null-terminated arrays of terminated strings, which outlive the call.
    // Std cannot pass an entry that is not NAME=VALUE.
    unsafe { execve(path.as_ptr(), args.as_ptr(), env.as_ptr()) };
    io::Error::last_os_error()
}

/// Wait for one child, or for any when `pid` is -1. An empty result means that a child still runs and `hang` was false.
pub fn wait(pid: i32, hang: bool) -> io::Result<Option<(i32, ExitStatus)>> {
    extern "C" {
        fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    }
    // waitpid(2). The four systems share this value.
    const WNOHANG: i32 = 1;
    let mut status = 0;
    // SAFETY: waitpid(2) writes one i32 to the exclusive local. Std waits only
    // for a child it spawned.
    let pid = check(unsafe { waitpid(pid, &mut status, if hang { 0 } else { WNOHANG }) })?;
    Ok((pid != 0).then(|| (pid, ExitStatus::from_raw(status))))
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
