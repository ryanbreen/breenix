//! The kernel VA windows (E1 plan, 6.5): their sizes and places in the
//! kernel half, the VA each hands out, and flush before free for what is
//! unmapped from them. No kernel dependencies, so `tools/kmem-host-tests`
//! compiles this file as is; `memory/kva.rs` is the kernel side.
//!
//! An unmap invalidates the leaves but keeps their addresses in the invalid
//! descriptors, and holds the extent back from the free trees. The frames
//! and the VA come back only through a `Flushed` batch, which only
//! `Batch::flush` makes, after it has handed each leaf to the TLB flush.

use super::kva_extent::{Allocation, Extent, ExtentError, Extents, Retired};
use super::kva_map::{self, Format, TableMemory, UPPER_BASE};

pub const PAGE: u64 = 4096;
pub const GIB: u64 = 1 << 30;
/// The VA one root entry maps: one x86 PML4 slot or one ARM64 L0 entry.
pub const SLOT_BYTES: u64 = 1 << 39;
/// A span of the span window (6.4).
pub const SPAN_BYTES: u64 = 2 << 20;
/// Pages a flush names one at a time; see `tlb_request::MAX_GLOBAL_PAGES`.
pub const FLUSH_LIST: usize = 32;
/// Retired bytes past which a window's pending list is flushed (6.5).
pub const PENDING_FLUSH_BYTES: u64 = 16 << 20;
/// Ticks the oldest unmap on a window's pending list may wait before an
/// idle CPU flushes the list (`Window::flush_due`): 10 ms at x86's 5 ms
/// tick, so an idle CPU flushes a window at most 100 times a second. Below
/// `PENDING_FLUSH_BYTES` only the `kva-pending` shrinker and a waiting frame
/// request flushed it, so up to 16 MiB of exited threads' kernel stacks kept
/// their frames until a later release crossed it (#3696). An unmap moves no
/// free page, so a suite's memory reading, which waits for the free count to
/// hold still for 100 ms, needs the flush well inside that.
pub const PENDING_FLUSH_TICKS: u64 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WindowId {
    Span = 0,
    Vmap = 1,
    Stack = 2,
}

impl WindowId {
    pub const ALL: [WindowId; 3] = [WindowId::Span, WindowId::Vmap, WindowId::Stack];

    pub fn name(self) -> &'static str {
        match self {
            WindowId::Span => "span",
            WindowId::Vmap => "vmap",
            WindowId::Stack => "stack",
        }
    }

    /// How the window hands out VA: its granule, and the unmapped guard
    /// bytes each allocation carries before and after what it maps. Spans
    /// are 2 MiB slices indexed by `(va - base) >> 21`, so they have no
    /// guard; a vmap allocation has a guard page after it, and a kernel
    /// stack one below it (E1-10).
    pub fn shape(self) -> (u64, u64, u64) {
        match self {
            WindowId::Span => (SPAN_BYTES, 0, 0),
            WindowId::Vmap => (PAGE, 0, PAGE),
            WindowId::Stack => (PAGE, PAGE, 0),
        }
    }

    /// The window's size for `ram_bytes` of RAM, rounded up to 1 GiB: the
    /// span window RAM, the vmap window 4 × RAM, the stack window RAM.
    pub fn bytes(self, ram_bytes: u64) -> u64 {
        let factor = if self == WindowId::Vmap { 4 } else { 1 };
        ram_bytes.saturating_mul(factor).max(1).div_ceil(GIB).saturating_mul(GIB)
    }
}

/// The first VA of root entry `slot`.
pub fn slot_va(slot: usize) -> u64 {
    UPPER_BASE | (slot as u64) << 39
}

/// Where a window sits: root entries `first_slot..first_slot + slots`, from
/// `base` for `bytes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub id: WindowId,
    pub first_slot: usize,
    pub slots: usize,
    pub base: u64,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceError {
    /// No run of `slots` free root entries is left for the window.
    NoSlots { id: WindowId, slots: usize },
}

/// Place the three windows for `ram_bytes` of RAM in root entries
/// `first..end`, in span, vmap, stack order, each in the lowest run of entries
/// above the previous window for which `free` holds. Each window takes
/// ceil(size / 512 GiB) entries of its own.
///
/// When the RAM-sized windows do not fit, each window is halved, keeping
/// their 1 : 4 : 1 proportion down to 1 GiB each, until they do: RAM larger
/// than the kernel half holds leaves smaller windows, which run out of VA
/// first, rather than losing the 3 windows. `NoSlots` means not even 1 GiB
/// windows fit.
pub fn place(
    ram_bytes: u64,
    first: usize,
    end: usize,
    free: impl Fn(usize) -> bool,
) -> Result<[Placement; 3], PlaceError> {
    let mut shift = 0;
    loop {
        match place_at(ram_bytes, shift, first, end, &free) {
            Ok(placed) => return Ok(placed),
            Err(error) if scaled_bytes(WindowId::Vmap, ram_bytes, shift) == GIB => return Err(error),
            Err(_) => shift += 1,
        }
    }
}

/// Window `id`'s size for `ram_bytes`, divided by 2^`shift` and rounded up
/// to 1 GiB.
fn scaled_bytes(id: WindowId, ram_bytes: u64, shift: u32) -> u64 {
    id.bytes(ram_bytes)
        .checked_shr(shift)
        .unwrap_or(0)
        .max(1)
        .div_ceil(GIB)
        .saturating_mul(GIB)
}

fn place_at(
    ram_bytes: u64,
    shift: u32,
    first: usize,
    end: usize,
    free: &impl Fn(usize) -> bool,
) -> Result<[Placement; 3], PlaceError> {
    let mut next = first;
    let mut placed = [Placement { id: WindowId::Span, first_slot: 0, slots: 0, base: 0, bytes: 0 }; 3];
    for (place, id) in placed.iter_mut().zip(WindowId::ALL) {
        let bytes = scaled_bytes(id, ram_bytes, shift);
        let slots = bytes.div_ceil(SLOT_BYTES) as usize;
        let mut start = next;
        loop {
            if start + slots > end {
                return Err(PlaceError::NoSlots { id, slots });
            }
            match (start..start + slots).find(|&slot| !free(slot)) {
                Some(taken) => start = taken + 1,
                None => break,
            }
        }
        *place = Placement { id, first_slot: start, slots, base: slot_va(start), bytes };
        next = start + slots;
    }
    Ok(placed)
}

/// One window's VA.
pub struct Window {
    pub placement: Placement,
    pub extents: Extents,
    /// The tick the oldest unmap on the pending list was noted at
    /// (`note_pending`), while the list holds one.
    pending_since: Option<u64>,
}

impl Window {
    pub const fn new(placement: Placement, granule: u64) -> Self {
        Self { placement, extents: Extents::new(granule), pending_since: None }
    }

    /// Start the pending list's age at `now()` if an unmap has just put its
    /// first extent on it. The list's age runs from its oldest unmap, so a
    /// later one leaves it, and reads no clock. Called by `unmap` and
    /// `forward` after they retire the extent, in the same hold of the
    /// window, so the age cannot include time spent waiting for the lock
    /// (the review of #3701).
    fn note_pending(&mut self, now: impl FnOnce() -> u64) {
        if self.pending_since.is_none() && self.extents.retired_bytes() != 0 {
            self.pending_since = Some(now());
        }
    }

    /// Whether at tick `now` the pending list's oldest unmap has waited
    /// `PENDING_FLUSH_TICKS`.
    pub fn flush_due(&self, now: u64) -> bool {
        self.pending_since.is_some_and(|since| now.saturating_sub(since) >= PENDING_FLUSH_TICKS)
    }

    /// The pending batch, taken only when at tick `now` its oldest unmap
    /// has waited `PENDING_FLUSH_TICKS` (`flush_due`): x86's idle drain
    /// (`kva::flush_aged`).
    pub fn take_aged(&mut self, now: u64) -> Option<Batch> {
        self.flush_due(now).then(|| self.take_pending())
    }

    /// Make the whole window free. Needs one spare node.
    pub fn open(&mut self) -> Result<(), ExtentError> {
        self.extents.free(Extent { start: self.placement.base, len: self.placement.bytes })
    }

    /// VA for `len` bytes aligned to `align`, rounded up to the granule, with
    /// the window's guards.
    pub fn reserve(&mut self, len: u64, align: u64) -> Result<Allocation, ExtentError> {
        let (granule, before, after) = self.placement.id.shape();
        let len = len.checked_next_multiple_of(granule).ok_or(ExtentError::BadRequest)?;
        self.extents.allocate(len, align, before, after)
    }

    /// Unmap `allocation`: invalidate each leaf it mapped and hold its extent
    /// back until a flush covers it. An allocation with no leaf goes straight
    /// back to the free trees. An extent that starts the pending list starts
    /// its age at `now()`, the tick read after it is retired (`note_pending`).
    /// Returns the leaves invalidated. Needs no spare node: the allocation
    /// has held one since `reserve`.
    pub fn unmap<F: Format, M: TableMemory>(
        &mut self,
        mem: &M,
        root: u64,
        allocation: &Allocation,
        now: impl FnOnce() -> u64,
    ) -> Result<usize, ExtentError> {
        let leaves = kva_map::invalidate_range::<F, M>(mem, root, allocation.start, allocation.len, |_| {});
        if leaves == 0 {
            self.extents.give_back(allocation.extent)?;
        } else {
            self.extents.retire(allocation.extent)?;
            self.note_pending(now);
        }
        Ok(leaves)
    }

    /// Grow `allocation`'s mapped part by `extra` bytes in place, from the
    /// free VA after it; its guard moves past them (vmap `realloc`, 6.5).
    /// `NoVa`, with the window unchanged, when that VA is not free. The
    /// caller ends the growth with `settle` once it has mapped the new
    /// pages, or with `retract` if it could not.
    pub fn extend(&mut self, allocation: &Allocation, extra: u64) -> Result<Allocation, ExtentError> {
        let extent = self.extents.extend(allocation.extent, extra)?;
        Ok(Allocation { extent, start: allocation.start, len: allocation.len + extra })
    }

    /// Keep the growth `extend` made.
    pub fn settle(&mut self) {
        self.extents.settle();
    }

    /// Undo the growth of `allocation` by `extra` bytes that `extend` made:
    /// the VA goes back to the window with no flush, so no page of it may
    /// have been mapped. Returns the allocation as it was.
    pub fn retract(&mut self, allocation: &Allocation, extra: u64) -> Result<Allocation, ExtentError> {
        if extra > allocation.len {
            return Err(ExtentError::BadRequest);
        }
        let extent = self.extents.retract(allocation.extent, extra)?;
        Ok(Allocation { extent, start: allocation.start, len: allocation.len - extra })
    }

    /// Unmap `allocation` after its pages have moved to another range
    /// (`remap`): each leaf is forwarded rather than invalidated, so it waits
    /// for the flush like an unmap's, ages the pending list as `unmap` does,
    /// and gives no frame back. Returns the leaves forwarded.
    pub fn forward<F: Format, M: TableMemory>(
        &mut self,
        mem: &M,
        root: u64,
        allocation: &Allocation,
        now: impl FnOnce() -> u64,
    ) -> Result<usize, ExtentError> {
        let leaves = kva_map::forward_range::<F, M>(mem, root, allocation.start, allocation.len);
        if leaves == 0 {
            self.extents.give_back(allocation.extent)?;
        } else {
            self.extents.retire(allocation.extent)?;
            self.note_pending(now);
        }
        Ok(leaves)
    }

    /// Take the extents awaiting a flush.
    pub fn take_pending(&mut self) -> Batch {
        self.pending_since = None;
        Batch { retired: self.extents.take_retired() }
    }

    /// Return a flushed batch's VA to the free trees.
    pub fn release(&mut self, flushed: Flushed) -> Result<(), ExtentError> {
        self.extents.release(flushed.retired)
    }
}

/// How a CPU family's TLB flush wants a batch's pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushPolicy {
    /// One flush per batch: the pages when there are at most `FLUSH_LIST`,
    /// otherwise one full flush (x86, where each flush is a shootdown).
    Batched,
    /// Each page, `FLUSH_LIST` at a time (ARM64, where the TLBI broadcast
    /// is per page and needs no interrupt).
    Chunked,
}

/// The flush a kernel unmap needs before its frames are released: each
/// CPU, the initiator included, stops translating the pages, global
/// translations included. `tlb_request::KernelUnmap` is x86's, and
/// `tlb::Arm64KernelUnmap` ARM64's.
pub trait KernelTlb {
    /// How this flush wants a batch's pages.
    const POLICY: FlushPolicy;
    /// Flush `pages`, at most `FLUSH_LIST` of them.
    fn flush_pages(&mut self, pages: &[u64]);
    /// Flush each translation: a batch too large for one page list.
    fn flush_all(&mut self);
}

/// Extents awaiting a flush, detached from their window.
pub struct Batch {
    retired: Retired,
}

/// A batch whose leaves have been flushed: the only way to their frames.
pub struct Flushed {
    retired: Retired,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.retired.is_empty()
    }

    /// Hand each invalidated leaf of the batch to `tlb`, as its policy asks.
    pub fn flush<F: Format, M: TableMemory, T: KernelTlb>(self, mem: &M, root: u64, tlb: &mut T) -> Flushed {
        let policy = T::POLICY;
        let mut list = [0u64; FLUSH_LIST];
        let mut listed = 0;
        let mut leaves = 0;
        for extent in self.retired.extents() {
            kva_map::invalidated_leaves::<F, M>(mem, root, extent.start, extent.len, |va| {
                if listed == FLUSH_LIST && policy == FlushPolicy::Chunked {
                    tlb.flush_pages(&list);
                    listed = 0;
                }
                if listed < FLUSH_LIST {
                    list[listed] = va;
                    listed += 1;
                }
                leaves += 1;
            });
        }
        match policy {
            FlushPolicy::Batched if leaves > FLUSH_LIST => tlb.flush_all(),
            _ if listed != 0 => tlb.flush_pages(&list[..listed]),
            _ => {}
        }
        Flushed { retired: self.retired }
    }
}

impl Flushed {
    /// Clear the batch's invalidated leaves and pass each physical range
    /// they mapped to `frames` as `(pa, bytes)`. Returns the leaves.
    pub fn reclaim<F: Format, M: TableMemory>(
        &self,
        mem: &M,
        root: u64,
        mut frames: impl FnMut(u64, u64),
    ) -> usize {
        self.retired
            .extents()
            .map(|extent| kva_map::reclaim_range::<F, M>(mem, root, extent.start, extent.len, &mut frames))
            .sum()
    }
}

/// Flush `runs`, each `(va, len)` of 4 KiB leaves invalidated in place and
/// not retired (a span arena's purge gives back pages inside a span it keeps,
/// `large.rs`), with `tlb` as `Batch::flush` would: on a batched policy one
/// flush, of the pages when there are at most `FLUSH_LIST` and of each
/// translation otherwise; on a chunked one each page, `FLUSH_LIST` at a time.
pub fn flush_runs<T: KernelTlb>(runs: &[(u64, u64)], tlb: &mut T) {
    let pages: u64 = runs.iter().map(|&(_, len)| len / PAGE).sum();
    if T::POLICY == FlushPolicy::Batched && pages > FLUSH_LIST as u64 {
        tlb.flush_all();
        return;
    }
    let mut list = [0u64; FLUSH_LIST];
    let mut listed = 0;
    for &(va, len) in runs {
        for page in (va..va + len).step_by(PAGE as usize) {
            if listed == FLUSH_LIST {
                tlb.flush_pages(&list);
                listed = 0;
            }
            list[listed] = page;
            listed += 1;
        }
    }
    if listed != 0 {
        tlb.flush_pages(&list[..listed]);
    }
}

/// Map `to` with 4 KiB leaves: the page at offset `o`
/// below `moved` to the frame `from` maps at the same offset, and each page
/// above to `frame_at(o)`. This moves a vmap allocation's pages to a new
/// range without copying their bytes (6.5); the caller then `forward`s
/// `from`. Each table page the range can need is taken first, as
/// `map_range` does, so a shortfall leaves both ranges as they were.
pub fn remap<F: Format, M: TableMemory>(
    mem: &M,
    root: u64,
    from: &Allocation,
    to: &Allocation,
    moved: u64,
    mut frame_at: impl FnMut(u64) -> u64,
    pages: &mut impl kva_map::TablePages,
) -> Result<usize, kva_map::MapError> {
    assert!(moved <= from.len && moved <= to.len, "a remap past its allocations");
    kva_map::map_range::<F, M>(
        mem,
        root,
        to.start,
        to.len,
        3,
        |offset| {
            if offset < moved {
                kva_map::leaf_frame::<F, M>(mem, root, from.start + offset)
                    .expect("a moved page is mapped in its old range")
            } else {
                frame_at(offset)
            }
        },
        pages,
    )
}
