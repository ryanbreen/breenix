//! Breenix K6 record storage. Public format and write prefix come from
//! https://www.kernel.org/doc/Documentation/ABI/testing/dev-kmsg
//! Actions, access, level fields and clear semantics follow syslog(2).
use super::{audit, console_audit, copy_out, errno, micros, privileged, wait_read, wake_readers};
use alloc::vec::Vec;
use core::fmt::{self, Write};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering::*};

// Breenix policy: match devfs audit_write and serial_line's 1 KiB unit.
// Keep 256 records plus four staging slots per supported CPU (scheduler::MAX_CPUS).
pub const MAX_USER_WRITE: usize = 1024;
const COUNT: usize = 256;
const POOL: usize = COUNT + 32;
const INDEX_BITS: u32 = 9;
const MASK: u64 = (1 << INDEX_BITS) - 1;
// A directory entry with no payload consumes a sequence just like a record.
const GAP: usize = MASK as usize;
const _: () = assert!(POOL <= GAP);

struct Slot {
    used: AtomicBool,
    priority: AtomicU64,
    time: AtomicU64,
    len: AtomicUsize,
    text: [AtomicU8; MAX_USER_WRITE],
}

static SLOTS: [Slot; POOL] = [const {
    Slot {
        used: AtomicBool::new(false),
        priority: AtomicU64::new(0),
        time: AtomicU64::new(0),
        len: AtomicUsize::new(0),
        text: [const { AtomicU8::new(0) }; MAX_USER_WRITE],
    }
}; POOL];
static HINT: AtomicUsize = AtomicUsize::new(0);
// Entry = (sequence + 1, pool index). An empty slot has tag 0.
static DIRECTORY: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
static END: AtomicU64 = AtomicU64::new(0);
static CLEAR: AtomicU64 = AtomicU64::new(0);

/// Prepare privately, then publish one index. Any racing writer can finish
/// advancing END, even when it interrupted the publisher on the same CPU.
/// Neither a slow reader nor a preempted writer pins the next ring position.
pub fn publish(priority: u16, bytes: &[u8]) {
    let first = HINT.fetch_add(1, Relaxed);
    let Some(index) = (0..POOL).map(|n| first.wrapping_add(n) % POOL).find(|&i| {
        !SLOTS[i].used.load(Relaxed)
            && SLOTS[i]
                .used
                .compare_exchange(false, true, Acquire, Relaxed)
                .is_ok()
    }) else {
        // Use the normal publication CAS so a racing writer cannot fill the hole.
        commit(GAP);
        wake_readers();
        return;
    };
    let slot = &SLOTS[index];
    // Pair with the reader's acquire fence if it sees any reused payload.
    fence(Release);
    slot.priority.store(priority.into(), Relaxed);
    slot.time.store(micros(), Relaxed);
    slot.len.store(bytes.len().min(MAX_USER_WRITE), Relaxed);
    for (dst, &byte) in slot.text.iter().zip(bytes) {
        dst.store(byte, Relaxed);
    }
    commit(index);
    wake_readers();
}

/// Publish a record the kernel wrote. A debug record (`debug_record`: a Debug
/// or Trace record, a per-process exit line, the ASID census, `capture_fmt`;
/// tests read them from `/proc/kmsg` and serial) is kept only while the kernel
/// log level asks for debug records (`debug_level`), so plain dmesg(1), which
/// applies no level filter of its own, shows info and above, and a burst of
/// exits does not push older records out of the 256 (DEV-587).
///
/// A record without the flag is kept whatever its priority: an unleveled
/// record takes the printk default level, which root may set to 7 (DEV-607).
pub fn publish_kernel(priority: u16, bytes: &[u8], debug_record: bool, debug_level: bool) {
    if debug_record && !debug_level {
        return;
    }
    publish(priority, bytes);
}

fn commit(index: usize) {
    loop {
        let seq = END.load(Acquire);
        let entry = &DIRECTORY[seq as usize % COUNT];
        let old = entry.load(Acquire);
        if old >> INDEX_BITS > seq {
            let _ = END.compare_exchange(seq, seq + 1, AcqRel, Acquire);
            continue;
        }
        let new = ((seq + 1) << INDEX_BITS) | index as u64;
        if entry.compare_exchange(old, new, AcqRel, Acquire).is_ok() {
            let _ = END.compare_exchange(seq, seq + 1, AcqRel, Acquire);
            if old != 0 && old & MASK != GAP as u64 {
                let retired = (old & MASK) as usize;
                SLOTS[retired].used.store(false, Release);
                HINT.store(retired, Relaxed);
            }
            return;
        }
    }
}

pub fn end_cursor() -> u64 {
    END.load(Acquire)
}
pub fn oldest_cursor() -> u64 {
    end_cursor().saturating_sub(COUNT as u64)
}
pub fn clear_cursor() -> u64 {
    CLEAR.load(Acquire).max(oldest_cursor())
}
pub fn record_ready(cursor: u64) -> bool {
    cursor < end_cursor()
}

struct Record {
    priority: u64,
    time: u64,
    len: usize,
    text: [u8; MAX_USER_WRITE],
}

fn load(seq: u64) -> Option<Record> {
    let entry = &DIRECTORY[seq as usize % COUNT];
    let tag = entry.load(Acquire);
    if tag >> INDEX_BITS != seq + 1 || tag & MASK == GAP as u64 {
        return None;
    }
    let slot = &SLOTS[(tag & MASK) as usize];
    let mut record = Record {
        priority: slot.priority.load(Relaxed),
        time: slot.time.load(Relaxed),
        len: slot.len.load(Relaxed),
        text: [0; MAX_USER_WRITE],
    };
    for (out, byte) in record.text[..record.len].iter_mut().zip(&slot.text) {
        *out = byte.load(Relaxed);
    }
    fence(Acquire);
    (entry.load(Relaxed) == tag).then_some(record)
}

struct Output<'a>(&'a mut [u8], usize);
impl Output<'_> {
    fn put(&mut self, bytes: &[u8]) -> fmt::Result {
        let end = self.1 + bytes.len();
        self.0
            .get_mut(self.1..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(bytes);
        self.1 = end;
        Ok(())
    }
}
impl Write for Output<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.put(s.as_bytes())
    }
}

impl Record {
    fn device(&self, seq: u64, out: &mut Output<'_>) -> fmt::Result {
        write!(out, "{},{seq},{},-;", self.priority, self.time)?;
        for &b in &self.text[..self.len] {
            if (b' '..=b'~').contains(&b) && b != b'\\' {
                out.put(&[b])?
            } else {
                write!(out, "\\x{b:02x}")?
            }
        }
        out.put(b"\n")
    }
}

pub fn read_record(cursor: &mut u64, dst: &mut [u8]) -> Result<usize, i32> {
    if !record_ready(*cursor) {
        return Err(errno::EAGAIN);
    }
    let Some(record) = load(*cursor) else {
        // Publication can displace the oldest entry just before END advances.
        *cursor = oldest_cursor().max(*cursor + 1);
        return Err(errno::EPIPE);
    };
    let mut out = Output(dst, 0);
    record
        .device(*cursor, &mut out)
        .map_err(|_| errno::EINVAL)?;
    *cursor += 1;
    Ok(out.1)
}

pub fn write_user(bytes: &[u8]) -> Result<usize, i32> {
    if bytes.len() > MAX_USER_WRITE {
        return Err(errno::EINVAL);
    }
    let line = core::str::from_utf8(bytes.strip_suffix(b"\n").unwrap_or(bytes))
        .map_err(|_| errno::EINVAL)?;
    if line.bytes().any(|b| b.is_ascii_control()) {
        return Err(errno::EINVAL);
    }
    // ABI/testing/dev-kmsg: three severity bits, eight facility bits.
    // LOG_USER is facility 1. Reserve LOG_KERN (facility 0) for the kernel.
    let mut pri = 8 | u16::from(printk()[1] & 7);
    let mut text = line;
    if let Some((digits, rest)) = line.strip_prefix('<').and_then(|s| s.split_once('>')) {
        if digits.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(value @ 0..=2047) = digits.parse::<u16>() {
                pri = if value < 8 { 8 | value } else { value };
                text = rest;
            }
        }
    }
    publish(pri, text.as_bytes());
    audit(line);
    if visible((pri & 7) as u8) {
        console_audit(line);
    }
    Ok(bytes.len())
}

// syslog(2), /proc/sys/kernel/printk: console, unlabelled message,
// minimum (Breenix chooses 1), default console. The next byte holds
// saved console + 1, or 0 when no CONSOLE_OFF is outstanding.
static LEVELS: AtomicU64 = AtomicU64::new(u32::from_le_bytes([7, 4, 1, 7]) as u64);
pub fn printk() -> [u8; 4] {
    (LEVELS.load(Acquire) as u32).to_le_bytes()
}
pub fn set_printk(levels: [u8; 4]) {
    LEVELS.store(u32::from_le_bytes(levels) as u64, Release)
}
pub fn visible(level: u8) -> bool {
    level < printk()[0]
}
fn console(action: u64, len: u64) -> Result<u64, u64> {
    if action == 8 && !(1..=8).contains(&len) {
        return Err(errno::EINVAL as u64);
    }
    let _ = LEVELS.fetch_update(AcqRel, Acquire, |old| {
        let mut bytes = old.to_le_bytes();
        match action {
            6 if bytes[4] == 0 => {
                bytes[4] = bytes[0] + 1;
                bytes[0] = bytes[2];
            }
            7 if bytes[4] != 0 => {
                bytes[0] = bytes[4] - 1;
                bytes[4] = 0;
            }
            8 => {
                bytes[0] = (len as u8).max(bytes[2]);
                bytes[4] = 0;
            }
            _ => {}
        }
        Some(u64::from_le_bytes(bytes))
    });
    Ok(0)
}

// Breenix classic stream: <priority>[seconds.microseconds] text LF.
// 40 bytes cover a four-digit PRI, 14 whole seconds digits, six fractional
// digits and punctuation. One cursor unit has room for any partial line.
const LINE: usize = MAX_USER_WRITE + 40;
static READ: AtomicU64 = AtomicU64::new(0);

fn stream(action: u64, addr: u64, len: usize) -> Result<u64, u64> {
    let destructive = matches!(action, 2 | 9);
    loop {
        let before = READ.load(Acquire);
        let end = end_cursor();
        let start = if destructive {
            before.max(oldest_cursor() * LINE as u64)
        } else {
            clear_cursor() * LINE as u64
        };
        let mut next = start;
        let mut count = 0;
        let mut bytes = Vec::new();
        for seq in start / LINE as u64..end {
            let Some(record) = load(seq) else { continue };
            let mut storage = [0; LINE];
            let mut out = Output(&mut storage, 0);
            write!(
                out,
                "<{}>[{:5}.{:06}] ",
                record.priority,
                record.time / 1_000_000,
                record.time % 1_000_000
            )
            .map_err(|_| errno::EINVAL as u64)?;
            out.put(&record.text[..record.len])
                .map_err(|_| errno::EINVAL as u64)?;
            out.put(b"\n").map_err(|_| errno::EINVAL as u64)?;
            let skip = start.saturating_sub(seq * LINE as u64) as usize;
            let line = &out.0[skip..out.1];
            if action == 9 {
                count += line.len();
                continue;
            }
            let take = if action == 2 {
                line.len().min(len - count)
            } else {
                line.len()
            };
            bytes.try_reserve(take).map_err(|_| errno::ENOMEM as u64)?;
            bytes.extend_from_slice(&line[..take]);
            count += take;
            next = if take == line.len() {
                (seq + 1) * LINE as u64
            } else {
                seq * LINE as u64 + (skip + take) as u64
            };
            if action == 2 && count == len {
                break;
            }
        }
        if action == 9 {
            return Ok(count as u64);
        }
        if action == 2 && count == 0 {
            wait_read(|| record_ready(end))?;
            continue;
        }
        let result = &bytes[count.saturating_sub(len)..];
        if !result.is_empty() {
            copy_out(addr, result)?
        }
        if action == 2
            && READ
                .compare_exchange(before, next, AcqRel, Acquire)
                .is_err()
        {
            continue;
        }
        if action == 4 {
            CLEAR.fetch_max(end, AcqRel);
        }
        return Ok(result.len() as u64);
    }
}

/// syslog(2) Commands and Errors. Breenix restricts even READ_ALL and
/// SIZE_BUFFER, matching its root-only /proc/kmsg policy.
pub fn syslog(action: u64, addr: u64, len: u64) -> Result<u64, u64> {
    if !privileged() {
        return Err(errno::EPERM as u64);
    }
    match action {
        0 | 1 => Ok(0),
        2..=4 if addr == 0 || len > i32::MAX as u64 => Err(errno::EINVAL as u64),
        2..=4 if len == 0 => Ok(0),
        2..=4 | 9 => stream(action, addr, len as usize),
        5 => {
            CLEAR.fetch_max(end_cursor(), AcqRel);
            Ok(0)
        }
        6..=8 => console(action, len),
        10 => Ok((COUNT * LINE) as u64),
        _ => Err(errno::EINVAL as u64),
    }
}
