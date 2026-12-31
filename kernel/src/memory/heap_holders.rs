//! Who asked for the kernel heap's blocks above a page, for a suite's memory reading
//! (docs/suites/README.md, "Memory record"). Small objects have a row per size class in
//! `/proc/breenix/kmem`; a larger block has its bytes in an arena's sum alone, which does not say
//! whose they are.
//!
//! A suite boot alone keeps the table (`start`): in every other boot a block costs one load. A row
//! has the block, its bytes, the reading release that came before it, and the return addresses on
//! the stack that asked for it. No lock: a row is claimed with one compare-exchange, written before
//! its block is handed out, and emptied before its block is freed.

use alloc::boxed::Box;
use core::fmt::Write;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};

/// Blocks above this many bytes have a row.
const LEAST: usize = 4096;
const BUCKETS: usize = 1024;
const WAYS: usize = 8;
/// The return addresses kept for a block, and the stack words looked at for them. The allocator's
/// own frames and those of a growing `Vec` come first.
const CALLERS: usize = 8;
#[cfg(target_arch = "aarch64")]
const WORDS: usize = 256;
/// The rows `write` can print. What is past them, and what was held before the first reading, is
/// summed in one more.
const PRINTED: usize = 64;

const EMPTY: u64 = 0;
const CLAIMED: u64 = 1;

struct Row {
    block: AtomicU64,
    bytes: AtomicU32,
    epoch: AtomicU32,
    callers: [AtomicU32; CALLERS],
}

type Table = [[Row; WAYS]; BUCKETS];

static TABLE: AtomicPtr<Table> = AtomicPtr::new(core::ptr::null_mut());
/// Blocks that found no row free.
static LOST: AtomicU64 = AtomicU64::new(0);

/// Keep the table from now on. Called once, for a suite boot, before its first program runs.
pub fn start() {
    let Ok(table) = Box::<Table>::try_new_zeroed() else { return };
    // SAFETY: a row of zeros is an empty one.
    let table = Box::into_raw(unsafe { table.assume_init() });
    TABLE.store(table, Ordering::Release);
}

fn bucket(block: u64) -> Option<&'static [Row; WAYS]> {
    // SAFETY: a published table is never freed.
    let table = unsafe { TABLE.load(Ordering::Acquire).as_ref() }?;
    Some(&table[(block.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize % BUCKETS])
}

/// `block`, which nobody else has yet, holds `bytes`.
#[inline]
pub fn took(block: *mut u8, bytes: usize) {
    if bytes > LEAST && !block.is_null() {
        if let Some(rows) = bucket(block as u64) {
            record(rows, block as u64, bytes);
        }
    }
}

/// `block` of `bytes` is about to be freed, or to get another size.
#[inline]
pub fn gives(block: *mut u8, bytes: usize) {
    if bytes > LEAST {
        if let Some(row) = bucket(block as u64)
            .and_then(|rows| rows.iter().find(|row| row.block.load(Ordering::Relaxed) == block as u64))
        {
            row.block.store(EMPTY, Ordering::Release);
        }
    }
}

#[inline(never)]
fn record(rows: &[Row; WAYS], block: u64, bytes: usize) {
    let claimed = rows.iter()
        .find(|row| row.block.compare_exchange(EMPTY, CLAIMED, Ordering::Acquire, Ordering::Relaxed).is_ok());
    let Some(row) = claimed else {
        LOST.fetch_add(1, Ordering::Relaxed);
        return;
    };
    row.bytes.store(bytes.try_into().unwrap_or(u32::MAX), Ordering::Relaxed);
    row.epoch.store(super::large::last_release() as u32, Ordering::Relaxed);
    let mut found = [0; CALLERS];
    callers(&mut found);
    for (kept, caller) in row.callers.iter().zip(found) {
        kept.store(caller, Ordering::Relaxed);
    }
    row.block.store(block, Ordering::Release);
}

/// Fill `found` with the return addresses nearest on this stack, as offsets in the kernel's code.
/// The kernel keeps no frame pointers, so this takes each word that follows a call instruction, and
/// a word an earlier call left behind can be among them.
#[cfg(target_arch = "aarch64")]
fn callers(found: &mut [u32; CALLERS]) {
    use super::kernel_stack::{kernel_stack_slot_of, kernel_stack_slot_top};
    extern "C" {
        static __kernel_text_start: u8;
        static __kernel_text_end: u8;
    }
    let text = core::ptr::addr_of!(__kernel_text_start) as u64..core::ptr::addr_of!(__kernel_text_end) as u64;
    let here = 0u64;
    let start = core::ptr::addr_of!(here) as u64;
    let Some(slot) = kernel_stack_slot_of(start) else { return };
    let calls = (start..kernel_stack_slot_top(slot)).step_by(8).take(WORDS)
        // SAFETY: a word of this thread's own stack, which is mapped up to its top.
        .map(|at| unsafe { (at as *const u64).read_volatile() })
        .filter(|word| word & 3 == 0 && *word >= text.start + 4 && *word < text.end)
        .filter(|word| {
            // SAFETY: the instruction before an address in the kernel's code.
            let before = unsafe { ((word - 4) as *const u32).read() };
            // BL, or BLR.
            before >> 26 == 0b10_0101 || before & 0xffff_fc1f == 0xd63f_0000
        });
    for (kept, call) in found.iter_mut().zip(calls) {
        *kept = (call - text.start) as u32;
    }
}

/// The x86-64 kernel is linked without names for the ends of its code.
#[cfg(target_arch = "x86_64")]
fn callers(_: &mut [u32; CALLERS]) {}

/// `holder epoch= bytes= blocks= callers=` for each stack that holds blocks, the callers nearest
/// first, as offsets from `__kernel_text_start` (scripts/heap-holders.py names them).
pub fn write(out: &mut impl Write) -> core::fmt::Result {
    // SAFETY: as in `bucket`.
    let Some(table) = (unsafe { TABLE.load(Ordering::Acquire).as_ref() }) else { return Ok(()) };
    let mut sums = [(0u32, [0u32; CALLERS], 0u64, 0u32); PRINTED];
    let (mut used, mut rest) = (0, (0u64, 0u32));
    for row in table.iter().flatten() {
        if row.block.load(Ordering::Acquire) <= CLAIMED {
            continue;
        }
        let (epoch, bytes) = (row.epoch.load(Ordering::Relaxed), u64::from(row.bytes.load(Ordering::Relaxed)));
        let callers = core::array::from_fn(|at| row.callers[at].load(Ordering::Relaxed));
        match sums[..used].iter_mut().find(|sum| (sum.0, sum.1) == (epoch, callers)) {
            _ if epoch == 0 => rest = (rest.0 + bytes, rest.1 + 1),
            Some(sum) => (sum.2, sum.3) = (sum.2 + bytes, sum.3 + 1),
            None if used < PRINTED => {
                sums[used] = (epoch, callers, bytes, 1);
                used += 1;
            }
            None => rest = (rest.0 + bytes, rest.1 + 1),
        }
    }
    for (epoch, callers, bytes, blocks) in &sums[..used] {
        write!(out, "holder epoch={epoch} bytes={bytes} blocks={blocks} callers=")?;
        for (at, caller) in callers.iter().filter(|caller| **caller != 0).enumerate() {
            write!(out, "{}{caller:x}", if at == 0 { "" } else { "," })?;
        }
        writeln!(out)?;
    }
    writeln!(out, "holders_unnamed bytes={} blocks={} without_a_row={}", rest.0, rest.1, LOST.load(Ordering::Relaxed))
}
