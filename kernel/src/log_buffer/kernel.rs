//! Kernel dependencies of the K6 ring, kept out of standalone legacy
//! snapshot tests. The host record test substitutes only these boundaries.
use super::records;
use crate::syscall::SyscallResult;
use crate::task::waitqueue::WaitQueue;

pub(super) fn micros() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds
        .saturating_mul(1_000_000)
        .saturating_add(nanos / 1000)
}

pub(super) fn privileged() -> bool {
    use crate::process::privilege::{require, Operation};
    require(Operation::KernelLog).is_ok()
}

pub(super) fn copy_out(addr: u64, bytes: &[u8]) -> Result<(), u64> {
    crate::syscall::userptr::write_user_bytes(addr, bytes.as_ptr(), bytes.len())
}

/// Who waits for a record: syslog(2)'s READ, and reads and polls of /dev/kmsg.
pub(crate) static READERS: WaitQueue = WaitQueue::new();

/// Sleep until `ready`, a record published since the caller's look, holds.
pub(super) fn wait_read(ready: impl Fn() -> bool) -> Result<(), u64> {
    use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
    match wait_on(&READERS, &IpcDeadline::Never, || !ready()) {
        WaitEnd::Interrupted(e) => Err(e),
        _ => Ok(()),
    }
}

/// A record is there to read, or a seek went back to one. Whoever publishes a
/// record may hold any lock or be an interrupt handler, so this waits for none: it
/// is an interrupt's wake.
pub(crate) fn wake_readers() {
    READERS.try_notify_from_irq(u32::MAX);
}

pub fn sys_syslog(action: u64, buf: u64, len: u64) -> SyscallResult {
    // The action and the length are ints.
    match records::syslog(u64::from(action as u32), buf, u64::from(len as u32)) {
        Ok(n) => SyscallResult::Ok(n),
        Err(e) => SyscallResult::Err(e),
    }
}

// Keep devfs's former log::info!(target: "audit", ...) spelling in the
// legacy byte stream. Re-entering the logger would also create a second,
// incorrectly kernel-attributed structured record.
pub(super) fn audit(line: &str) {
    #[cfg(target_arch = "x86_64")]
    {
        crate::output_accounting::count("[ INFO] audit: \n".len() + line.len(), true);
        crate::serial::SerialLogger::_log_print(None, false, format_args!("[ INFO] audit: {line}\n"));
    }
    #[cfg(target_arch = "aarch64")]
    crate::serial_line::audit(line);
}

/// Map Rust levels by name to syslog(2) Log levels. TRACE shares DEBUG.
pub(crate) fn severity(level: log::Level) -> u8 {
    match level {
        log::Level::Error => 3,
        log::Level::Warn => 4,
        log::Level::Info => 6,
        log::Level::Debug | log::Level::Trace => 7,
    }
}

/// Publish one kernel line at `level`. `debug_record` marks a debug record
/// (`records::publish_kernel`), which the caller names; callers pass false for
/// an unleveled line, whatever printk level it takes.
pub(crate) fn kernel_record(level: u8, line: &[u8], debug_record: bool) {
    if !super::is_ready() {
        return;
    }
    let text = line
        .strip_suffix(b"\r\n")
        .or_else(|| line.strip_suffix(b"\n"))
        .unwrap_or(line);
    records::publish_kernel(level.into(), text, debug_record, log::max_level() >= log::LevelFilter::Debug);
}

/// Mirror formatted records without allocating or formatting a second time.
pub(crate) fn formatted_record(level: u8, args: core::fmt::Arguments, debug_record: bool) -> usize {
    use core::fmt::{self, Write};
    struct Message {
        bytes: [u8; records::MAX_USER_WRITE],
        used: usize,
        total: usize,
        level: u8,
        debug_record: bool,
    }
    impl Message {
        fn finish(&mut self) {
            if self.used != 0 {
                kernel_record(self.level, &self.bytes[..self.used], self.debug_record);
                self.used = 0;
            }
        }
    }
    impl Write for Message {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            self.total += s.len();
            for b in s.bytes() {
                self.bytes[self.used] = b;
                self.used += 1;
                if b == b'\n' || self.used == self.bytes.len() {
                    self.finish()
                }
            }
            Ok(())
        }
    }
    let mut msg = Message {
        bytes: [0; records::MAX_USER_WRITE],
        used: 0,
        total: 0,
        level,
        debug_record,
    };
    let _ = msg.write_fmt(args);
    msg.finish();
    msg.total
}
