//! System logging, from POSIX.1-2024 XSH closelog(), XBD <syslog.h>, and syslog(3).
//!
//! A message goes to the system log at /dev/log, with the time in the form of
//! RFC 3164. While nothing listens there, as before syslogd starts, or syslogd
//! does not read, it goes to the kernel log, whose privilege and single-record restrictions then apply.
//!
//! No descriptor stays open between calls, unless the program asks for that with LOG_NDELAY. Each
//! message has a socket of its own: socket, setsockopt, connect, sendto, and close.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, CStr, VaList};
use core::fmt::{self, Write};

use crate::locale::calendar::{localtime_r, time, Tm};
use crate::pthread::{errno, set_errno, RecursiveLock};

const LOG_PID: c_int = 0x01;
const LOG_CONS: c_int = 0x02;
const LOG_NDELAY: c_int = 0x08;
const LOG_USER: c_int = 1 << 3;
const FACILITY_MASK: c_int = 0xf8;
const PRIORITY_MASK: c_int = 7;
const ALL_PRIORITIES: c_int = 0xff;
const OPEN_FLAGS: c_int = 0o2004401; // O_CLOEXEC | O_NONBLOCK | O_NOCTTY | O_WRONLY
const EAGAIN: c_int = 11;
const MAX_RECORD: usize = 1024; // The Breenix kmsg record limit.
/// "Mmm dd hh:mm:ss ", RFC 3164 4.1.2.
const STAMP: usize = 16;

/// 0, 1, and 2 are the program's, also while they are closed: another thread
/// can send stderr to a file during a call.
const FIRST_FD: c_int = 3;

/// The file that was just opened at `fd`, at a number of the library's.
fn above_stderr(fd: c_int) -> Option<c_int> {
    if fd < 0 || fd >= FIRST_FD {
        return (fd >= 0).then_some(fd);
    }
    let moved = crate::duplicate_from(fd, FIRST_FD);
    crate::close(fd);
    (moved >= 0).then_some(moved)
}

/// A socket connected to the system log.
fn connect() -> Option<c_int> {
    let fd = above_stderr(crate::datagram_socket())?;
    if crate::connect_datagram(fd, b"/dev/log") {
        return Some(fd);
    }
    crate::close(fd);
    None
}

/// The connection that LOG_NDELAY keeps, and what fstat(2) says of it. A
/// daemon that closes every descriptor it has can have another file at the
/// number since, which is not the library's to send to or to close.
#[derive(Clone, Copy)]
struct Kept {
    fd: c_int,
    file: (u64, u64),
}

impl Kept {
    fn new(fd: c_int) -> Option<Self> {
        Some(Self { fd, file: crate::file_identity(fd)? })
    }
}

struct State {
    ident: [u8; 128],
    ident_len: usize,
    options: c_int,
    facility: c_int,
    /// The priorities that are logged, one bit for each (setlogmask).
    mask: c_int,
    /// Only with LOG_NDELAY, for a program that calls chroot(2) after openlog.
    kept: Option<Kept>,
    /// The last message found the system log full, for all of the time that a
    /// message may wait. No other one waits until there is room again.
    full: bool,
}

impl State {
    const fn new() -> Self {
        Self {
            ident: [0; 128],
            ident_len: 0,
            options: 0,
            facility: LOG_USER,
            mask: ALL_PRIORITIES,
            kept: None,
            full: false,
        }
    }

    /// The descriptor of the kept connection, if it is still that.
    fn kept(&mut self) -> Option<c_int> {
        self.kept = self.kept.filter(|kept| crate::file_identity(kept.fd) == Some(kept.file));
        self.kept.map(|kept| kept.fd)
    }

    fn close(&mut self) {
        if let Some(fd) = self.kept() {
            crate::close(fd);
        }
        self.kept = None;
        self.options &= !LOG_NDELAY;
    }

    /// Send to the system log. If syslogd ended after the connection was made,
    /// there is a second try. One that does not read holds up a single
    /// message, and only for a second (`send_datagram`): the callers of
    /// every other thread wait for this one.
    fn send(&mut self, message: &[u8]) -> bool {
        for _ in 0..2 {
            let Some(fd) = self.kept().or_else(connect) else { return false };
            let sent = crate::send_datagram(fd, message, !self.full);
            let connected = matches!(sent, Ok(()) | Err(EAGAIN));
            if connected && (self.kept.is_some() || self.options & LOG_NDELAY != 0) {
                self.kept = self.kept.or_else(|| Kept::new(fd));
            } else {
                crate::close(fd);
                self.kept = None;
            }
            if connected {
                self.full = sent.is_err();
                return sent.is_ok();
            }
        }
        false
    }
}

/// Write one record to a device, without a wait.
fn write_to(path: &CStr, record: &[u8]) -> bool {
    // SAFETY: the device pathname is NUL terminated and flags take no mode.
    // O_NOCTTY prevents acquiring the console as a controlling terminal.
    let Some(fd) = above_stderr(unsafe { crate::open(path.as_ptr().cast(), OPEN_FLAGS, 0) }) else {
        return false;
    };
    // SAFETY: record is readable for its length.
    let written = unsafe { crate::write(fd, record.as_ptr(), record.len()) };
    crate::close(fd);
    written == record.len() as isize
}

struct Log {
    lock: RecursiveLock,
    state: UnsafeCell<State>,
}

// SAFETY: the lock serializes mutable access across threads. The operations
// inside use libc's internal non-cancelling file calls and formatter.
unsafe impl Sync for Log {}

static LOG: Log = Log {
    lock: RecursiveLock::new(),
    state: UnsafeCell::new(State::new()),
};

fn with_log(action: impl FnOnce(&mut State)) {
    let saved_errno = errno();
    LOG.lock.lock();
    // SAFETY: only the holder of LOG.lock accesses the state.
    action(unsafe { &mut *LOG.state.get() });
    LOG.lock.unlock();
    set_errno(saved_errno);
}

#[cfg_attr(not(test), no_mangle)]
pub unsafe extern "C" fn openlog(ident: *const c_char, options: c_int, facility: c_int) {
    with_log(|log| {
        if !ident.is_null() {
            // SAFETY: the caller supplies a readable, NUL-terminated identifier.
            let ident = unsafe { CStr::from_ptr(ident) }.to_bytes();
            log.ident_len = ident.len().min(log.ident.len());
            log.ident[..log.ident_len].copy_from_slice(&ident[..log.ident_len]);
        }
        log.options = options;
        log.facility = facility & FACILITY_MASK;
        if options & LOG_NDELAY != 0 && log.kept().is_none() {
            log.kept = connect().and_then(Kept::new);
        }
    });
}

#[cfg_attr(not(test), no_mangle)]
pub extern "C" fn closelog() {
    with_log(State::close);
}

/// Zero asks for the mask, and changes nothing.
#[cfg_attr(not(test), no_mangle)]
pub extern "C" fn setlogmask(mask: c_int) -> c_int {
    let mut old = 0;
    with_log(|log| {
        old = log.mask;
        if mask != 0 {
            log.mask = mask;
        }
    });
    old
}

/// A message with the time, which the kernel log's record does not have.
struct Record {
    bytes: [u8; MAX_RECORD + STAMP],
    len: usize,
}

impl Record {
    fn append(&mut self, bytes: &[u8]) {
        let count = bytes.len().min(self.bytes.len() - 1 - self.len);
        self.bytes[self.len..self.len + count].copy_from_slice(&bytes[..count]);
        self.len += count;
    }

    /// The local time.
    fn stamp(&mut self) {
        const MONTHS: [&str; 12] =
            ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let mut now = Tm::default();
        // SAFETY: time takes no result pointer, and both arguments of localtime_r are valid.
        unsafe { localtime_r(&time(core::ptr::null_mut()), &mut now) };
        let month = MONTHS[now.mon.rem_euclid(12) as usize];
        let _ = write!(self, "{month} {:2} {:02}:{:02}:{:02} ", now.mday, now.hour, now.min, now.sec);
    }

    /// The record for a device, without the time at `stamp`.
    fn finish(&mut self, stamp: usize) -> &[u8] {
        self.bytes.copy_within(stamp + STAMP..self.len, stamp);
        self.len -= STAMP;
        // /dev/kmsg accepts UTF-8 and one record. Escape control characters
        // and invalid bytes in place so arbitrary C strings cannot split it.
        let record = &mut self.bytes[..self.len];
        for byte in record.iter_mut() {
            if byte.is_ascii_control() {
                *byte = b' ';
            }
        }
        let mut rest = record;
        while let Err(error) = core::str::from_utf8(rest) {
            let invalid = &mut rest[error.valid_up_to()..];
            let count = error.error_len().unwrap_or(invalid.len());
            invalid[..count].fill(b'?');
            rest = &mut invalid[count..];
        }
        self.bytes[self.len] = b'\n';
        &self.bytes[..=self.len]
    }
}

impl Write for Record {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.append(text.as_bytes());
        Ok(())
    }
}

// Replace only complete %m conversions, leaving %% and the argument order
// intact. Literal percent bytes in the errno message are themselves escaped.
fn expand_errno(format: &[u8], saved_errno: c_int, expanded: &mut [u8]) -> Option<usize> {
    let mut description = [0u8; 128];
    let mut cached_error = None;
    let mut written = 0;
    let mut remaining = format;
    while let Some((&first, tail)) = remaining.split_first() {
        if let (b'%', Some((&next @ (b'm' | b'%'), rest))) = (first, tail.split_first()) {
            remaining = rest;
            let literal: &[u8] = if next == b'm' {
                let len = *cached_error.get_or_insert_with(|| {
                    // SAFETY: description is writable for the given length.
                    unsafe {
                        crate::string::strerror_r(saved_errno, description.as_mut_ptr(), description.len());
                    }
                    description.iter().position(|&byte| byte == 0).unwrap_or(description.len())
                });
                &description[..len]
            } else {
                b"%"
            };
            for &byte in literal {
                *expanded.get_mut(written)? = byte;
                written += 1;
                if byte == b'%' {
                    *expanded.get_mut(written)? = byte;
                    written += 1;
                }
            }
        } else {
            *expanded.get_mut(written)? = first;
            written += 1;
            remaining = tail;
        }
    }
    *expanded.get_mut(written)? = 0;
    Some(written)
}

unsafe fn format_body(
    record: &mut Record,
    format: *const c_char,
    args: VaList<'_, '_>,
    saved_errno: c_int,
) -> bool {
    // SAFETY: syslog's caller provides a NUL-terminated printf format.
    let bytes = unsafe { CStr::from_ptr(format) }.to_bytes();
    let mut expanded = [0u8; MAX_RECORD * 4];
    let format = if bytes.windows(2).any(|pair| pair == b"%m") {
        if expand_errno(bytes, saved_errno, &mut expanded).is_none() {
            return false;
        }
        expanded.as_ptr()
    } else {
        format.cast()
    };
    let body = &mut record.bytes[record.len..];
    // SAFETY: the format has the original argument conversions and body is
    // writable for the given capacity, including its terminator.
    let written = unsafe {
        crate::stdio::format::vsnprintf(body.as_mut_ptr(), body.len(), format, args)
    };
    if written < 0 {
        return false;
    }
    record.len += (written as usize).min(body.len() - 1);
    true
}

#[cfg_attr(not(test), no_mangle)]
pub unsafe extern "C" fn syslog(priority: c_int, format: *const c_char, mut args: ...) {
    let saved_errno = errno();
    with_log(|log| {
        if log.mask & (1 << (priority & PRIORITY_MASK)) == 0 {
            return;
        }
        let priority = (priority & PRIORITY_MASK)
            | if priority & FACILITY_MASK == 0 {
                log.facility
            } else {
                priority & FACILITY_MASK
            };
        let mut record = Record { bytes: [0; MAX_RECORD + STAMP], len: 0 };
        let _ = write!(record, "<{priority}>");
        let stamp = record.len;
        record.stamp();
        if log.ident_len == 0 {
            record.append(b"syslog");
        } else {
            record.append(&log.ident[..log.ident_len]);
        }
        if log.options & LOG_PID != 0 {
            let _ = write!(record, "[{}]", crate::getpid());
        }
        record.append(b": ");
        // SAFETY: the caller supplies printf arguments matching the format.
        if !unsafe { format_body(&mut record, format, args.as_va_list(), saved_errno) } {
            return;
        }
        if log.send(&record.bytes[..record.len]) {
            return;
        }
        let message = record.finish(stamp);
        if !write_to(c"/dev/kmsg", message) && log.options & LOG_CONS != 0 {
            write_to(c"/dev/console", message);
        }
    });
}
