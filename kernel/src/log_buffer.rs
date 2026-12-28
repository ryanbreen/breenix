//! Kernel log ring buffers for /proc/kmsg and /proc/kmsg-sequence
//!
//! Captures serial output bytes into lock-free ring buffers so that userspace
//! programs can read kernel logs.
//!
//! Both architectures feed them from their serial log writers. There are two
//! rings (DEV-587). `LOG` takes the captured bytes, debug records included: `/proc/kmsg`, which
//! test readers such as `suite_console` read, and the panic and boot screens.
//! `VIEW` takes the same bytes less the debug records (the per-process exit
//! lines and the census lines tests read) unless the kernel log level asks for
//! debug records: `/proc/kmsg-sequence`, which blogd keeps in
//! /var/log/kernel.log for the desktop's log viewer. A writer says which a
//! record is by capturing it with [`capture_byte`] or [`capture_debug_byte`].

use alloc::{collections::TryReserveError, string::String, vec::Vec};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

// The legacy stream below also feeds the single-producer x86 boot ribbon.
// K6 publishes independently of that stream's capture exclusion.
#[cfg(any(target_os = "none", target_os = "breenix"))]
mod records;
#[cfg(any(target_os = "none", target_os = "breenix"))]
mod kernel;
#[cfg(any(target_os = "none", target_os = "breenix"))]
use crate::syscall::errno;
#[cfg(any(target_os = "none", target_os = "breenix"))]
use kernel::{audit, copy_out, micros, privileged, wait_read, wake_readers};
#[cfg(any(target_os = "none", target_os = "breenix"))]
use crate::console::console_audit;
#[cfg(any(target_os = "none", target_os = "breenix"))]
pub use kernel::sys_syslog;
#[cfg(any(target_os = "none", target_os = "breenix"))]
pub(crate) use kernel::{formatted_record, kernel_record, severity, READERS};
#[cfg(any(target_os = "none", target_os = "breenix"))]
pub use records::{clear_cursor, end_cursor, oldest_cursor, printk, read_record, record_ready,
    set_printk, visible, write_user, MAX_USER_WRITE};

/// Size of the log ring buffer (32 KB).
const LOG_BUFFER_SIZE: usize = 32 * 1024;

/// One log ring. Bytes are atomics so readers on other CPUs (/proc/kmsg, the
/// panic diagnostics screen) do not race a writer; relaxed byte loads and
/// stores compile to plain ones.
struct Ring {
    bytes: [AtomicU8; LOG_BUFFER_SIZE],
    /// Read index (consumer).
    head: AtomicUsize,
    /// Write index (producer).
    tail: AtomicUsize,
    // Even values count completed bytes twice; odd means a byte is being changed.
    // The existing serial writers serialize capture_byte, so this needs no lock.
    sequence: AtomicUsize,
}

impl Ring {
    const fn new() -> Self {
        Self {
            bytes: [const { AtomicU8::new(0) }; LOG_BUFFER_SIZE],
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            sequence: AtomicUsize::new(0),
        }
    }

    fn put(&self, byte: u8) {
        let sequence = self.sequence.load(Ordering::Relaxed);
        self.sequence.store(sequence.wrapping_add(1), Ordering::SeqCst);
        let tail = self.tail.load(Ordering::Relaxed);
        let next_tail = (tail + 1) % LOG_BUFFER_SIZE;
        let head = self.head.load(Ordering::Acquire);

        if next_tail == head {
            // Buffer full — advance head to drop oldest byte
            self.head.store((head + 1) % LOG_BUFFER_SIZE, Ordering::Release);
        }

        self.bytes[tail].store(byte, Ordering::Relaxed);
        self.tail.store(next_tail, Ordering::Release);
        self.sequence.store(sequence.wrapping_add(2), Ordering::Release);
    }

    /// The oldest byte's index and how many bytes the ring holds.
    fn span(&self) -> (usize, usize) {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        (head, (tail + LOG_BUFFER_SIZE - head) % LOG_BUFFER_SIZE)
    }

    fn copy_tail(&self, buf: &mut [u8]) -> usize {
        let (_, available) = self.span();
        let tail = self.tail.load(Ordering::Acquire);
        let count = available.min(buf.len());
        let start = (tail + LOG_BUFFER_SIZE - count) % LOG_BUFFER_SIZE;
        for (i, slot) in buf[..count].iter_mut().enumerate() {
            *slot = self.bytes[(start + i) % LOG_BUFFER_SIZE].load(Ordering::Relaxed);
        }
        count
    }
}

/// The captured bytes, debug records included (`/proc/kmsg`).
static LOG: Ring = Ring::new();
/// The captured bytes less debug records (`/proc/kmsg-sequence`).
static VIEW: Ring = Ring::new();

/// Whether the buffer is initialized.
static LOG_READY: AtomicBool = AtomicBool::new(false);

/// Initialize the log buffer.
pub fn init() {
    LOG_READY.store(true, Ordering::SeqCst);
}

/// Check if the log buffer is ready.
#[inline]
pub fn is_ready() -> bool {
    LOG_READY.load(Ordering::Relaxed)
}

/// Capture a single byte into both log rings.
///
/// Called from the serial write path. Must be safe with interrupts disabled.
#[inline]
pub fn capture_byte(byte: u8) {
    #[cfg(target_arch = "x86_64")]
    crate::boot_ribbon::byte(byte);
    if !is_ready() {
        return;
    }
    LOG.put(byte);
    VIEW.put(byte);
}

/// Capture a byte of a debug record: into `/proc/kmsg`'s ring only. The
/// writer decides, from the kernel log level, whether a debug record is
/// captured this way or with [`capture_byte`].
#[inline]
pub fn capture_debug_byte(byte: u8) {
    #[cfg(target_arch = "x86_64")]
    crate::boot_ribbon::byte(byte);
    if !is_ready() {
        return;
    }
    LOG.put(byte);
}

/// Held by whoever captures through `capture_bytes` or `capture_fmt`: x86 has
/// two log paths (COM1's queue, and the log UART's ring), each under a lock of
/// its own, so `capture_byte`'s single writer is made here. Taken with
/// interrupts masked, for one record.
static CAPTURING: AtomicBool = AtomicBool::new(false);

fn capturing(f: impl FnOnce()) {
    while CAPTURING
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    f();
    CAPTURING.store(false, Ordering::Release);
}

/// Capture one record's bytes, uninterrupted by another record.
/// Call with interrupts masked.
pub fn capture_bytes<'a>(bytes: impl IntoIterator<Item = &'a u8>) {
    if is_ready() {
        capturing(|| bytes.into_iter().copied().for_each(capture_byte));
    }
}

/// Capture the native UART producer stream, keeping terminal text out of kmsg.
/// The same exclusion as kernel log capture serializes the ribbon's byte producer
/// across COM1 and the separate log UART. Call with interrupts masked.
#[cfg(target_arch = "x86_64")]
pub fn capture_serial_output<'a>(
    writer: crate::serial_writer::Writer,
    bytes: impl IntoIterator<Item = &'a u8>,
) {
    use crate::serial_writer::Writer;
    match writer {
        Writer::Kernel => capture_bytes(bytes),
        Writer::Tty | Writer::Console => capturing(|| {
            bytes
                .into_iter()
                .copied()
                .for_each(crate::boot_ribbon::byte);
        }),
        Writer::Evidence => {}
    }
}

/// Capture the line `args` formats to, uninterrupted by another record: the
/// x86 log's records, as they enter the ring the log UART is written from,
/// so `/proc/kmsg` has a record as soon as its call returns, as on ARM64.
/// Call with interrupts masked.
pub fn capture_fmt(args: core::fmt::Arguments) {
    capture_fmt_as(args, false);
}

/// [`capture_fmt`] for a debug record (x86's `diag_println!`), into the ring
/// [`capture_debug_byte`] feeds. Call with interrupts masked.
#[cfg(target_arch = "x86_64")]
pub fn capture_debug_fmt(args: core::fmt::Arguments) {
    capture_fmt_as(args, true);
}

fn capture_fmt_as(args: core::fmt::Arguments, debug: bool) {
    struct Capture(bool);
    impl core::fmt::Write for Capture {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            if self.0 {
                s.bytes().for_each(capture_debug_byte);
            } else {
                s.bytes().for_each(capture_byte);
            }
            Ok(())
        }
    }
    if is_ready() {
        capturing(|| {
            let _ = core::fmt::Write::write_fmt(&mut Capture(debug), args);
        });
    }
}

/// Read available log data into a String.
///
/// This is a non-destructive read that returns all available data
/// but does NOT advance the head pointer, so the same data can be
/// read again (useful for /proc/kmsg which should show full log).
pub fn read_all() -> Result<String, TryReserveError> {
    if !is_ready() {
        return Ok(String::new());
    }

    let (head, available) = LOG.span();

    let mut bytes = Vec::new();
    bytes.try_reserve_exact(available)?;
    for i in 0..available {
        bytes.push(LOG.bytes[(head + i) % LOG_BUFFER_SIZE].load(Ordering::Relaxed));
    }

    // Reuse the snapshot allocation for valid UTF-8. Otherwise count the
    // replacement bytes before writing, preserving the lossy text format.
    let bytes = match String::from_utf8(bytes) {
        Ok(text) => return Ok(text),
        Err(error) => error.into_bytes(),
    };
    let mut text = String::new();
    let length = bytes.utf8_chunks().map(|chunk| {
        chunk.valid().len() + 3 * usize::from(!chunk.invalid().is_empty())
    }).sum();
    text.try_reserve_exact(length)?;
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            text.push('�');
        }
    }
    Ok(text)
}

/// Copy the most recent log bytes (up to `buf.len()`) into `buf`, oldest first.
///
/// Allocation-free and lock-free, for the panic diagnostics screen. A write racing
/// the copy can overwrite the oldest bytes mid-copy (the bytes are atomics, so
/// that is a stale line, not a data race); the caller treats it as best effort.
pub fn copy_tail(buf: &mut [u8]) -> usize {
    if !is_ready() || buf.is_empty() {
        return 0;
    }
    LOG.copy_tail(buf)
}

/// Root-only proc snapshot of the log view (debug records left out, see the
/// module comment): absolute byte offsets let a reader distinguish new
/// bytes in a full ring from an unchanged snapshot. Retry a concurrent capture;
/// a busy ring returns no snapshot and the reader retries on its next pass.
pub fn sequenced_snapshot() -> Result<String, TryReserveError> {
    const PAYLOAD: usize = LOG_BUFFER_SIZE - 1;
    // Two usize decimals (up to 20 digits each), the fixed header and both
    // newlines fit in 80 bytes. Each payload byte uses two hex digits.
    let mut out = String::new();
    out.try_reserve_exact(2 * PAYLOAD + 80)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(PAYLOAD)?;
    bytes.resize(PAYLOAD, 0);

    for _ in 0..8 {
        let sequence = VIEW.sequence.load(Ordering::SeqCst);
        if sequence & 1 != 0 {
            continue;
        }
        let count = if is_ready() { VIEW.copy_tail(&mut bytes) } else { 0 };
        core::sync::atomic::fence(Ordering::SeqCst);
        if VIEW.sequence.load(Ordering::Acquire) == sequence {
            let end = sequence / 2;
            // Procfs serves text. Hex preserves arbitrary bytes and offsets.
            let _ = writeln!(out, "BREENIX-KMSG 1 start={} end={}", end.wrapping_sub(count), end);
            for byte in &bytes[..count] {
                let _ = write!(out, "{byte:02x}");
            }
            out.push('\n');
            return Ok(out);
        }
    }
    Ok(String::new())
}
