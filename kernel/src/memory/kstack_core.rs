//! Kernel stacks (E1 plan 6.5, PR E1-10), with no kernel dependencies, so
//! `tools/kmem-host-tests` compiles this file as is; `kernel_stack.rs`
//! supplies the stack window, the buddy's frames and the flush through
//! `Space`.
//!
//! A stack is a buddy block of frames mapped into the stack window, with the
//! unmapped guard page the window puts below each of its allocations; when no
//! block of its order is free, single frames mapped the same way. The
//! window is sized from RAM at boot (E1-5), so how many stacks there can be is
//! a matter of memory: there is no pool or slot table to run out of.
//!
//! Each stack has a slot number, its offset in the window divided by the
//! stride (the stack and its guard), which the boot-test cohort tables and
//! the ARM64 dispatch diagnostics key on. Two live stacks' extents are each
//! one stride long and do not overlap, so their slots differ. The window
//! carves each reservation from the start of a free extent, and each
//! reservation in it is one stride long, so each stack also sits on that
//! grid and `Geometry::slot_top` names its top; `allocate` checks this and
//! refuses a stack off the grid rather than mislabel it.

use super::kva_extent::Allocation;

pub const PAGE: u64 = 4096;

/// The unmapped bytes below each stack: the stack window's guard (E1-5).
pub const GUARD_BYTES: u64 = PAGE;

/// The shape of one build's kernel stacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// The mapped bytes: a power of two of pages, one buddy block.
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

    /// The buddy order of a stack's block.
    pub const fn order(self) -> u8 {
        self.pages().trailing_zeros() as u8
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
    /// Map `allocation`'s `pages` pages, the page at offset `o` to frame
    /// `o / PAGE` of one new buddy block of order `order`, which the window
    /// then owns; or leave the range unmapped, holding no frame.
    fn back(&mut self, allocation: &Allocation, pages: usize, order: u8) -> Result<(), Self::Error>;
    /// Map `allocation`'s `pages` pages each to a new frame of its own, which
    /// the window then owns; or leave the range unmapped, holding no frame.
    /// For when no buddy block of the stack's order is free.
    fn back_frames(&mut self, allocation: &Allocation, pages: usize) -> Result<(), Self::Error>;
    /// Unmap `allocation`. Its frames and VA come back only after the flush
    /// that covers them.
    fn release(&mut self, allocation: Allocation);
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
    // A stack is one buddy block when one is free. Otherwise it is mapped
    // from single frames: the window maps it page by page and gives its
    // frames back one by one either way, and with page-cache frames spread
    // through memory and no compaction (E1 plan 2.2) a free block of a
    // stack's order need not exist while frames are free (DEV-275(3)).
    let backed = space
        .back(&allocation, geometry.pages(), geometry.order())
        .or_else(|_| space.back_frames(&allocation, geometry.pages()));
    if let Err(error) = backed {
        space.release(allocation);
        return Err(StackError::Space(error));
    }
    Ok(Stack { allocation, slot, bottom: allocation.start, top: allocation.start + allocation.len })
}

/// Give `stack` back: unmapped now, its frames and VA after the flush.
pub fn release<S: Space>(space: &mut S, stack: Stack) {
    space.release(stack.allocation);
}
