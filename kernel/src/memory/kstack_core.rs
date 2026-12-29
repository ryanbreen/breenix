//! Kernel stacks (E1 plan 6.5, PR E1-10), with no kernel dependencies, so
//! `tools/kmem-host-tests` compiles this file as is; `kernel_stack.rs`
//! supplies the stack window, the buddy's frames and the flush through
//! `Space`.
//!
//! A stack is order-0 frames mapped contiguously into the stack window, with
//! the unmapped guard page the window puts below each of its allocations. The
//! window is sized from RAM at boot (E1-5), so how many stacks there can be is
//! a matter of memory: there is no pool or slot table to run out of.
//!
//! A stack needs contiguous VA, which the window gives, and not contiguous
//! frames: it is reached only through its window mapping, with 4 KiB leaves.
//! So its frames are asked for one at a time (`BACKING_ORDER`). A stack that
//! needed one 128 KiB buddy block failed once no such block was free, which a
//! buddy without compaction reaches under process churn while most of RAM is
//! free (DEV-274(2); `tools/kmem-host-tests/tests/kernel_stack_churn.rs`).
//!
//! Each stack has a slot number, its offset in the window divided by the
//! stride (the stack and its guard), which the boot-test cohort tables and
//! the ARM64 dispatch diagnostics key on. Two live stacks' extents are each
//! one stride long and do not overlap, so their slots differ. The window
//! carves each reservation from the start of a free extent, and each
//! reservation in it is one stride long, so each stack also sits on that
//! grid and `Geometry::slot_top` names its top; `allocate` checks this and
//! refuses a stack off the grid rather than mislabel it.
//!
//! A stack that is given back is cleared and kept, still mapped, for a next
//! one (`Kept`), a few for each CPU: mapping a new stack and unmapping an old
//! one cost a fork and exit about 13 us, most of it the frames and the flush.

use core::sync::atomic::{AtomicU64, Ordering};

use super::kva_extent::{Allocation, Extent};

pub const PAGE: u64 = 4096;

/// The unmapped bytes below each stack: the stack window's guard (E1-5).
pub const GUARD_BYTES: u64 = PAGE;

/// The buddy order of the blocks a stack's frames come in: single frames,
/// which the per-CPU page caches serve, so a stack needs no physically
/// contiguous run.
pub const BACKING_ORDER: u8 = 0;

/// The shape of one build's kernel stacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// The mapped bytes: a power of two of pages.
    pub stack_bytes: u64,
}

impl Geometry {
    pub const fn new(stack_bytes: u64) -> Self {
        assert!(stack_bytes % PAGE == 0 && (stack_bytes / PAGE).is_power_of_two());
        Geometry { stack_bytes }
    }

    /// Pages each stack maps.
    pub const fn pages(self) -> usize {
        (self.stack_bytes / PAGE) as usize
    }

    /// The window bytes each stack takes: the stack and its guard.
    pub const fn stride(self) -> u64 {
        self.stack_bytes + GUARD_BYTES
    }

    /// The slot of the stride containing `va`, in a window from `base`.
    pub fn slot_of(self, base: u64, va: u64) -> usize {
        ((va - base) / self.stride()) as usize
    }

    /// The top of the stack in `slot`, in a window from `base`.
    pub fn slot_top(self, base: u64, slot: usize) -> u64 {
        base + (slot as u64 + 1) * self.stride()
    }

    /// The stack whose lowest mapped address is `bottom`, in a window from
    /// `base`: what `allocate` returned for it.
    pub fn stack_at(self, base: u64, bottom: u64) -> Stack {
        let start = bottom - GUARD_BYTES;
        Stack {
            allocation: Allocation {
                extent: Extent { start, len: self.stride() },
                start: bottom,
                len: self.stack_bytes,
            },
            slot: self.slot_of(base, start),
            bottom,
            top: bottom + self.stack_bytes,
        }
    }

    /// Whether the 8 bytes of the word at `addr` lie in the stack whose top
    /// is `top`. The window around a stack is guard pages and unmapped VA.
    /// ARM64's ERET resume trace is the kernel's one reader of a saved SP's
    /// frame; the host tests build this module as a test crate.
    #[cfg(any(test, target_arch = "aarch64"))]
    pub fn holds_word(self, top: u64, addr: u64) -> bool {
        addr >= top.saturating_sub(self.stack_bytes) && addr.checked_add(8).is_some_and(|end| end <= top)
    }
}

/// One kernel stack: its window allocation, slot and mapped range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stack {
    pub allocation: Allocation,
    pub slot: usize,
    /// Lowest mapped address, just above the guard page.
    pub bottom: u64,
    /// One past the highest mapped address: the initial stack pointer.
    pub top: u64,
}

/// The stack window as the stacks reach it.
pub trait Space {
    type Error: Copy;
    /// The window's first address.
    fn base(&self) -> u64;
    /// VA for `len` mapped bytes, with the window's guard page below them.
    fn reserve_va(&mut self, len: u64) -> Result<Allocation, Self::Error>;
    /// Map `allocation`'s `pages` pages from `pages >> order` new buddy
    /// blocks of order `order` laid end to end: the page at offset `o` to
    /// frame `o / PAGE` of that sequence. The window then owns the frames.
    /// Or leave the range unmapped, holding no frame.
    fn back(&mut self, allocation: &Allocation, pages: usize, order: u8) -> Result<(), Self::Error>;
    /// Unmap `allocation`. Its frames and VA come back only after the flush
    /// that covers them.
    fn release(&mut self, allocation: Allocation);
    /// Zero every byte of `allocation`, which is mapped.
    fn clear(&mut self, allocation: &Allocation);
}

/// Why a stack could not be had.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackError<E> {
    /// The window, the frames or the page tables refused.
    Space(E),
    /// The window gave an extent off the slot grid.
    OffGrid,
}

/// A new stack of `geometry`'s shape from `space`. On an error no VA stays
/// reserved and no page mapped.
pub fn allocate<S: Space>(space: &mut S, geometry: Geometry) -> Result<Stack, StackError<S::Error>> {
    let allocation = space.reserve_va(geometry.stack_bytes).map_err(StackError::Space)?;
    let base = space.base();
    let slot = geometry.slot_of(base, allocation.extent.start);
    let on_grid = allocation.extent.len == geometry.stride()
        && allocation.extent.start == geometry.slot_top(base, slot) - geometry.stride()
        && allocation.start == allocation.extent.start + GUARD_BYTES
        && allocation.len == geometry.stack_bytes;
    if !on_grid {
        space.release(allocation);
        return Err(StackError::OffGrid);
    }
    if let Err(error) = space.back(&allocation, geometry.pages(), BACKING_ORDER) {
        space.release(allocation);
        return Err(StackError::Space(error));
    }
    Ok(Stack { allocation, slot, bottom: allocation.start, top: allocation.start + allocation.len })
}

/// Give `stack` back: unmapped now, its frames and VA after the flush.
pub fn release<S: Space>(space: &mut S, stack: Stack) {
    space.release(stack.allocation);
}

/// Kept stacks for each CPU, 512 KiB of memory. The stacks of ended threads
/// come back about ten at a time when one CPU forks without a pause, and any
/// CPU may take any kept one, so four CPUs keep that many.
pub const KEPT_PER_CPU: usize = 4;

/// Set in a slot of `Kept` while `shed` gives its stack back.
const LEAVING: u64 = 1;

/// Stacks given back and kept for the next ones, each a slot's word: the
/// lowest mapped address, page-aligned, or 0. A kept stack is mapped and zero
/// throughout, and has no owner: `put` clears it before it stores the word,
/// and only the CPU whose exchange takes the word out may touch it again. No
/// lock is taken, so a release with interrupts masked may keep a stack.
pub struct Kept<const SLOTS: usize> {
    slots: [AtomicU64; SLOTS],
}

impl<const SLOTS: usize> Kept<SLOTS> {
    pub const fn new() -> Self {
        Kept { slots: [const { AtomicU64::new(0) }; SLOTS] }
    }

    /// The slots of `cpus` CPUs, `cpu`'s own first.
    fn from(&self, cpu: usize, cpus: usize) -> impl Iterator<Item = &AtomicU64> {
        let used = (cpus * KEPT_PER_CPU).clamp(1, SLOTS);
        let first = cpu * KEPT_PER_CPU % used;
        self.slots[..used].iter().cycle().skip(first).take(used)
    }

    /// A kept stack for `cpu`, its own or another CPU's: mapped, and zero.
    pub fn take(&self, geometry: Geometry, base: u64, cpu: usize, cpus: usize) -> Option<Stack> {
        self.from(cpu, cpus).find_map(|slot| {
            let bottom = slot.load(Ordering::Relaxed);
            let taken = bottom != 0
                && bottom & LEAVING == 0
                && slot.compare_exchange(bottom, 0, Ordering::Acquire, Ordering::Relaxed).is_ok();
            taken.then(|| geometry.stack_at(base, bottom))
        })
    }

    /// Clear `stack`, which no CPU is on and nothing names, and keep it.
    /// Returns false, with the stack still the caller's, when the slots of
    /// `cpus` CPUs are full.
    pub fn put<S: Space>(&self, space: &mut S, stack: &Stack, cpu: usize, cpus: usize) -> bool {
        if self.from(cpu, cpus).all(|slot| slot.load(Ordering::Relaxed) != 0) {
            return false;
        }
        space.clear(&stack.allocation);
        self.from(cpu, cpus)
            .any(|slot| slot.compare_exchange(0, stack.bottom, Ordering::Release, Ordering::Relaxed).is_ok())
    }

    /// How many stacks are kept now.
    pub fn count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.load(Ordering::Relaxed) != 0).count()
    }

    /// Give up to `most` kept stacks to `release`, which returns false to
    /// leave a stack kept. Returns how many it took.
    pub fn shed(&self, geometry: Geometry, base: u64, most: usize, mut release: impl FnMut(Stack) -> bool) -> usize {
        let mut shed = 0;
        for slot in &self.slots {
            if shed == most {
                break;
            }
            let bottom = slot.load(Ordering::Relaxed);
            if bottom == 0
                || bottom & LEAVING != 0
                || slot.compare_exchange(bottom, bottom | LEAVING, Ordering::Acquire, Ordering::Relaxed).is_err()
            {
                continue;
            }
            let gone = release(geometry.stack_at(base, bottom));
            slot.store(if gone { 0 } else { bottom }, Ordering::Release);
            shed += gone as usize;
        }
        shed
    }
}
