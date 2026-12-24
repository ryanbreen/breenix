//! Process, directory, and memory operations for the benchmark probe.
use std::ffi::{c_void, CString};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{self, NonNull};

pub use crate::bench_dir::visit as visit_tree;

#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub(crate) fn syscall_result(value: u64) -> io::Result<u64> {
    let signed = value as i64;
    if signed < 0 {
        return Err(io::Error::from_raw_os_error(-signed as i32));
    }
    Ok(value)
}

extern "C" {
    fn getpagesize() -> i32;
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64)
        -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
extern "C" {
    fn fork() -> i32;
    fn execv(path: *const std::ffi::c_char, argv: *const *const std::ffi::c_char) -> i32;
    fn _exit(status: i32) -> !;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
pub fn fork_exec_wait(path: &Path, count: usize) -> io::Result<()> {
    let binary = CString::new(path.as_os_str().as_bytes())?;
    let argv = [binary.as_ptr(), ptr::null()];
    for _ in 0..count {
        // SAFETY: The probe is single-threaded. The child uses only execv and
        // _exit, with the pathname and argv allocated before fork.
        let pid = unsafe { fork() };
        if pid == 0 {
            unsafe {
                execv(binary.as_ptr(), argv.as_ptr());
                _exit(127);
            }
        }
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut status = 0;
        loop {
            // SAFETY: pid is this iteration's child and status is writable.
            if unsafe { waitpid(pid, &mut status, 0) } == pid {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        if status != 0 {
            return Err(io::Error::other(format!(
                "tiny child wait status {status:#x}"
            )));
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub fn fork_exec_wait(path: &Path, count: usize) -> io::Result<()> {
    use libbreenix::syscall::{nr, raw};

    const SIGCHLD: u64 = 17;
    let binary = CString::new(path.as_os_str().as_bytes())?;
    let argv = [binary.as_ptr(), ptr::null()];
    let envp = [ptr::null::<std::ffi::c_char>()];
    for _ in 0..count {
        // SAFETY: Single-threaded probe. A clone with only SIGCHLD is a fork;
        // the child uses its copy of the parent stack and only calls exec/exit.
        let pid = syscall_result(unsafe { raw::syscall5(nr::CLONE, SIGCHLD, 0, 0, 0, 0) })?;
        if pid == 0 {
            // SAFETY: The pathname, argv and envp are valid and NUL-terminated.
            unsafe {
                raw::syscall3(
                    nr::EXEC,
                    binary.as_ptr() as u64,
                    argv.as_ptr() as u64,
                    envp.as_ptr() as u64,
                );
                raw::syscall1(nr::EXIT, 127);
            }
            unreachable!("exit returned in fork-exec child");
        }
        let mut status = 0i32;
        loop {
            // SAFETY: The status pointer is writable, and no rusage was requested.
            let result = syscall_result(unsafe {
                raw::syscall4(nr::WAIT4, pid, (&mut status as *mut i32) as u64, 0, 0)
            });
            match result {
                Ok(reaped) if reaped == pid => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
                Ok(other) => {
                    return Err(io::Error::other(format!(
                        "wait4 returned {other}, expected {pid}"
                    )))
                }
            }
        }
        if status != 0 {
            return Err(io::Error::other(format!(
                "tiny child wait status {status:#x}"
            )));
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct ReclaimObservation {
    pub polls: u64,
    pub read_ns: u64,
}

pub fn settle_reclamation() -> io::Result<ReclaimObservation> {
    use std::time::{Duration, Instant};

    let start = Instant::now();
    let mut observation = ReclaimObservation::default();
    loop {
        let read = Instant::now();
        let result = std::fs::read_to_string("/proc/breenix/frames");
        observation.read_ns += read.elapsed().as_nanos() as u64;
        let report = match result {
            Ok(report) => report,
            // Linux has already released the exiting address space by the
            // time wait4 returns. The Mac reference also has no Breenix queue.
            Err(error)
                if !cfg!(target_os = "breenix") && error.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(observation);
            }
            Err(error) => return Err(error),
        };
        observation.polls += 1;
        // The manager's outstanding count covers queued, parked and in-flight
        // receipts. A queue-only census can miss an active drain.
        let outstanding = report
            .lines()
            .find_map(|line| line.strip_prefix("reclaim outstanding="))
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| {
                io::Error::other("missing reclaim outstanding count in /proc/breenix/frames")
            })?;
        if outstanding == 0 {
            return Ok(observation);
        }
        if start.elapsed() >= Duration::from_secs(5) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("child reclamation did not settle ({outstanding} outstanding)"),
            ));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The `outstanding` count of `/proc/breenix/reclaim`.
fn outstanding_receipts(report: &str) -> io::Result<u64> {
    report
        .lines()
        .find_map(|line| line.strip_prefix("outstanding "))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .ok_or_else(|| io::Error::other("missing outstanding count in /proc/breenix/reclaim"))
}

/// Wait inside a timed window until no retirement receipt is outstanding,
/// with no sleep, so the window ends within one read of the last settle rather
/// than at the next poll period (RIG.md, fork-exec). `/proc/breenix/reclaim`
/// is one atomic load, read without PM or the frame census. Between reads the
/// probe yields, so a drain thread queued on its CPU runs there; with no thread
/// queued on any CPU, the yield returns at once. Linux has no such file: its
/// wait is the one failed open, as with `settle_reclamation`.
pub fn await_reclamation() -> io::Result<ReclaimObservation> {
    use std::time::{Duration, Instant};

    let start = Instant::now();
    let mut observation = ReclaimObservation::default();
    loop {
        let read = Instant::now();
        let result = std::fs::read_to_string("/proc/breenix/reclaim");
        observation.read_ns += read.elapsed().as_nanos() as u64;
        let report = match result {
            Ok(report) => report,
            Err(error)
                if !cfg!(target_os = "breenix") && error.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(observation);
            }
            Err(error) => return Err(error),
        };
        observation.polls += 1;
        let outstanding = outstanding_receipts(&report)?;
        if outstanding == 0 {
            return Ok(observation);
        }
        if start.elapsed() >= Duration::from_secs(5) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("child reclamation did not settle ({outstanding} outstanding)"),
            ));
        }
        std::thread::yield_now();
    }
}

/// getpid through the system-call instruction itself, with no libc wrapper in
/// between, so Breenix and Linux run the same instructions to the kernel. Both
/// use the Linux syscall numbers: 172 on AArch64 (the asm-generic table) and 39
/// on x86-64, as libbreenix's `syscall::nr::GETPID` records.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub fn getpid_syscall() -> u64 {
    let pid: u64;
    // SAFETY: getpid takes no arguments, reads and writes no user memory and
    // cannot fail. Only the result register (and on x86-64 the two registers
    // SYSCALL overwrites) changes.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("svc #0", in("x8") 172u64, lateout("x0") pid, options(nostack));
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("syscall", inlateout("rax") 39u64 => pid, lateout("rcx") _,
                         lateout("r11") _, options(nostack));
    }
    pid
}

/// Elsewhere (the macOS column of the R240 report) the syscall ABI is
/// private, so the probe goes through libc.
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
pub fn getpid_syscall() -> u64 {
    u64::from(std::process::id())
}

/// sync(2): returns once the filesystems' dirty data and metadata, including
/// work a filesystem deferred to a background thread, is on its device. Issued
/// through the system-call instruction, as getpid is: 81 on AArch64 and 162 on
/// x86-64 (libbreenix's `syscall::nr::SYNC`), since Breenix's static libc
/// carries no sync wrapper.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub fn sync_filesystems() {
    // SAFETY: sync takes no arguments, touches no user memory and cannot fail.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("svc #0", in("x8") 81u64, lateout("x0") _, options(nostack));
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("syscall", inlateout("rax") 162u64 => _, lateout("rcx") _,
                         lateout("r11") _, options(nostack));
    }
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
pub fn sync_filesystems() {
    extern "C" {
        fn sync();
    }
    // SAFETY: sync takes no arguments and cannot fail.
    unsafe { sync() }
}

pub fn page_size() -> usize {
    // SAFETY: getpagesize takes no arguments.
    unsafe { getpagesize() as usize }
}

pub struct Mapping {
    address: NonNull<u8>,
    len: usize,
}

impl Mapping {
    pub fn new(len: usize, file: Option<&File>) -> io::Result<Self> {
        const PRIVATE: i32 = 2;
        const READ: i32 = 1;
        const WRITE: i32 = 2;
        #[cfg(target_os = "macos")]
        const ANONYMOUS: i32 = 0x1000;
        #[cfg(not(target_os = "macos"))]
        const ANONYMOUS: i32 = 0x20;
        let (prot, flags, fd) = match file {
            Some(file) => (READ, PRIVATE, file.as_raw_fd()),
            None => (READ | WRITE, PRIVATE | ANONYMOUS, -1),
        };
        // SAFETY: The kernel chooses a private address range. The file, when
        // supplied, stays open for this call.
        let address = unsafe { mmap(ptr::null_mut(), len, prot, flags, fd, 0) };
        if address as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            address: NonNull::new(address.cast()).ok_or_else(|| io::Error::other("null mmap"))?,
            len,
        })
    }

    pub fn touch_read(&self, stride: usize) -> u64 {
        (0..self.len)
            .step_by(stride)
            // SAFETY: Each offset is inside this live readable mapping.
            .map(|offset| unsafe { self.address.as_ptr().add(offset).read_volatile() as u64 })
            .sum()
    }
}

/// Map `len` bytes of private anonymous memory and write one byte per
/// `stride` bytes: from the start up (`descending` false), or from the last
/// stride down, so that no fault lands just past the previous one.
pub fn touch_anonymous(len: usize, stride: usize, descending: bool) -> io::Result<()> {
    let mapping = Mapping::new(len, None)?;
    let touch = |offset: usize| {
        // SAFETY: This is a writable anonymous mapping and offset < len.
        unsafe { mapping.address.as_ptr().add(offset).write_volatile(0xa5) }
    };
    if descending {
        (0..len).step_by(stride).rev().for_each(touch);
    } else {
        (0..len).step_by(stride).for_each(touch);
    }
    Ok(())
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: This owns the indicated mmap range.
        unsafe { munmap(self.address.as_ptr().cast(), self.len) };
    }
}
