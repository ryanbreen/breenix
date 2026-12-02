//! BREENIX_MALLOC_STATS: when the variable is in the environment at startup,
//! count the calls that take the central heap by reason
//! (alloc_cache::CENTRAL_REASONS), and at exit append one line to the file the
//! variable names. A diagnostic for measurement runs; with the variable unset,
//! a central call pays one load and branch for it and exit makes no system
//! call for it. The line format is in docs/abi/libc-abi.md.
use super::alloc_cache::{central_entries, count_central_entries, CENTRAL_REASONS};
use libbreenix::{raw, syscall::nr};

const O_RDONLY: u64 = 0;
const O_WRONLY: u64 = 1;
const O_CREAT: u64 = 0o100;
const O_APPEND: u64 = 0o2000;
const O_CLOEXEC: u64 = 0o2000000;
const AT_FDCWD: u64 = (-100i32) as u32 as u64;

/// A line under construction, in a fixed buffer: exit cannot rely on malloc.
struct Line {
    bytes: [u8; 512],
    len: usize,
}

impl Line {
    fn text(&mut self, text: &[u8]) {
        let n = text.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&text[..n]);
        self.len += n;
    }

    fn number(&mut self, mut value: u64) {
        let mut digits = [0u8; 20];
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.text(&digits[at..]);
    }
}

/// Called by libc's startup once the environment is set.
pub(crate) fn init() {
    if crate::env::getenv_bytes(b"BREENIX_MALLOC_STATS").is_some() {
        count_central_entries();
    }
}

/// Called by exit after the atexit handlers and the stdio flush.
pub(crate) fn report() {
    let Some(path) = crate::env::getenv_bytes(b"BREENIX_MALLOC_STATS") else {
        return;
    };
    let mut name = [0u8; 256];
    if path.is_empty() || path.len() >= name.len() {
        return;
    }
    name[..path.len()].copy_from_slice(path);
    let mut line = Line { bytes: [0; 512], len: 0 };
    line.text(b"malloc-central pid=");
    line.number(crate::getpid() as u64);
    line.text(b" comm=");
    let comm = comm();
    line.text(&comm.bytes[..comm.len]);
    for (operation, counts) in [&b"take"[..], b"put"].into_iter().zip(central_entries()) {
        line.text(b" ");
        line.text(operation);
        line.text(b":");
        for (reason, count) in CENTRAL_REASONS.iter().zip(counts) {
            line.text(b" ");
            line.text(reason.as_bytes());
            line.text(b"=");
            line.number(count);
        }
    }
    line.text(b"\n");
    unsafe {
        let fd = raw::syscall4(nr::OPENAT, AT_FDCWD, name.as_ptr() as u64,
                               O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0o644) as i64;
        if fd >= 0 {
            // One write with O_APPEND: lines from concurrent exits stay whole.
            raw::syscall3(nr::WRITE, fd as u64, line.bytes.as_ptr() as u64, line.len as u64);
            raw::syscall1(nr::CLOSE, fd as u64);
        }
    }
}


/// The process's name from /proc/self/comm, without its newline; `?` when it
/// cannot be read.
fn comm() -> Line {
    let mut out = Line { bytes: [0; 512], len: 0 };
    unsafe {
        let fd = raw::syscall4(nr::OPENAT, AT_FDCWD, b"/proc/self/comm\0".as_ptr() as u64,
                               O_RDONLY | O_CLOEXEC, 0) as i64;
        if fd >= 0 {
            let n = raw::syscall3(nr::READ, fd as u64, out.bytes.as_mut_ptr() as u64, 32) as i64;
            raw::syscall1(nr::CLOSE, fd as u64);
            if n > 0 {
                out.len = n as usize;
            }
        }
    }
    while out.len > 0 && matches!(out.bytes[out.len - 1], b'\n' | b'\0') {
        out.len -= 1;
    }
    if out.len == 0 {
        out.text(b"?");
    }
    out
}
