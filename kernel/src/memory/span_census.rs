//! Diagnostic census of live span-arena blocks (#3703, scratch branch only).
//!
//! Each span block's address, size and caller chain (an x86-64 frame-pointer
//! walk, return addresses relative to `span_census_anchor`) is kept in an
//! open-addressed table of atomics, so the allocator path takes no lock and
//! allocates nothing. `/proc/breenix/kmem` prints the live blocks grouped by
//! chain, largest total first, as `span_census` rows, which the suite runner
//! echoes beside each memory reading.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SLOTS: usize = 8192;
const DEPTH: usize = 12;
const EMPTY: usize = 0;
const TOMB: usize = usize::MAX;

static PTRS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(EMPTY) }; SLOTS];
static SIZES: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static CHAINS: [[AtomicU64; DEPTH]; SLOTS] = [const { [const { AtomicU64::new(0) }; DEPTH] }; SLOTS];
static LOST: AtomicU64 = AtomicU64::new(0);
static MISSING: AtomicU64 = AtomicU64::new(0);

/// The symbol the printed return addresses are relative to.
#[no_mangle]
#[inline(never)]
pub extern "C" fn span_census_anchor() {}

fn start(ptr: usize) -> usize {
    (ptr >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) % SLOTS
}

#[cfg(target_arch = "x86_64")]
fn walk(chain: &mut [u64; DEPTH]) {
    if !crate::per_cpu::is_initialized() {
        return;
    }
    let (mut frame, rsp): (u64, u64);
    // SAFETY: reads two registers.
    unsafe {
        core::arch::asm!(
            "mov {frame}, rbp", "mov {stack}, rsp",
            frame = out(reg) frame, stack = out(reg) rsp,
            options(nomem, nostack, preserves_flags),
        );
    }
    let top = crate::per_cpu::kernel_stack_top();
    if !super::kernel_stack::kernel_stack_contains(top, rsp) {
        return;
    }
    let anchor = span_census_anchor as usize as u64;
    for slot in chain.iter_mut() {
        if frame < rsp || frame & 7 != 0 || frame > top.saturating_sub(16) {
            break;
        }
        // SAFETY: an aligned frame record inside the current mapped stack.
        let (parent, pc) = unsafe {
            let words = frame as *const u64;
            (words.read(), words.add(1).read())
        };
        *slot = pc.wrapping_sub(anchor);
        if parent <= frame {
            break;
        }
        frame = parent;
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn walk(_chain: &mut [u64; DEPTH]) {}

#[inline(never)]
pub fn add(ptr: usize, size: usize) {
    let mut chain = [0u64; DEPTH];
    walk(&mut chain);
    let mut at = start(ptr);
    for _ in 0..SLOTS {
        let seen = PTRS[at].load(Ordering::Acquire);
        if (seen == EMPTY || seen == TOMB)
            && PTRS[at].compare_exchange(seen, ptr, Ordering::AcqRel, Ordering::Acquire).is_ok()
        {
            for (cell, pc) in CHAINS[at].iter().zip(chain) {
                cell.store(pc, Ordering::Relaxed);
            }
            SIZES[at].store(size, Ordering::Release);
            return;
        }
        at = (at + 1) % SLOTS;
    }
    LOST.fetch_add(1, Ordering::Relaxed);
}

fn find(ptr: usize) -> Option<usize> {
    let mut at = start(ptr);
    for _ in 0..SLOTS {
        let seen = PTRS[at].load(Ordering::Acquire);
        if seen == ptr {
            return Some(at);
        }
        if seen == EMPTY {
            return None;
        }
        at = (at + 1) % SLOTS;
    }
    None
}

pub fn remove(ptr: usize) {
    match find(ptr) {
        Some(at) => {
            SIZES[at].store(0, Ordering::Release);
            PTRS[at].store(TOMB, Ordering::Release);
        }
        None => {
            MISSING.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn resize(ptr: usize, size: usize) {
    if let Some(at) = find(ptr) {
        SIZES[at].store(size, Ordering::Release);
    }
}

const GROUPS: usize = 96;
const PRINTED: usize = 28;

#[derive(Clone, Copy)]
struct Group {
    chain: [u64; DEPTH],
    count: usize,
    bytes: usize,
    min: usize,
    max: usize,
}

/// `span_census` rows: the live blocks grouped by caller chain, the largest
/// totals first.
pub fn write(out: &mut impl core::fmt::Write) -> core::fmt::Result {
    let mut groups = [Group { chain: [0; DEPTH], count: 0, bytes: 0, min: 0, max: 0 }; GROUPS];
    let mut used = 0usize;
    let mut other = (0usize, 0usize);
    let mut total = (0usize, 0usize);
    for at in 0..SLOTS {
        let ptr = PTRS[at].load(Ordering::Acquire);
        if ptr == EMPTY || ptr == TOMB {
            continue;
        }
        let size = SIZES[at].load(Ordering::Acquire);
        let chain: [u64; DEPTH] = core::array::from_fn(|depth| CHAINS[at][depth].load(Ordering::Relaxed));
        total.0 += 1;
        total.1 += size;
        match groups[..used].iter_mut().find(|group| group.chain == chain) {
            Some(group) => {
                group.count += 1;
                group.bytes += size;
                group.min = group.min.min(size);
                group.max = group.max.max(size);
            }
            None if used < GROUPS => {
                groups[used] = Group { chain, count: 1, bytes: size, min: size, max: size };
                used += 1;
            }
            None => {
                other.0 += 1;
                other.1 += size;
            }
        }
    }
    groups[..used].sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes));
    writeln!(
        out,
        "span_census_total blocks={} bytes={} groups={} ungrouped_blocks={} ungrouped_bytes={} lost={} missing={}",
        total.0,
        total.1,
        used,
        other.0,
        other.1,
        LOST.load(Ordering::Relaxed),
        MISSING.load(Ordering::Relaxed)
    )?;
    for group in groups[..used].iter().take(PRINTED) {
        write!(
            out,
            "span_census count={} bytes={} min={} max={} pcs=",
            group.count, group.bytes, group.min, group.max
        )?;
        for pc in group.chain.iter().take_while(|pc| **pc != 0) {
            write!(out, "{:x},", *pc)?;
        }
        writeln!(out)?;
    }
    Ok(())
}
