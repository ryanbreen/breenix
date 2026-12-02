//! Architecture-independent memory syscall helpers
//!
//! This module provides common utilities used by both x86_64 and ARM64
//! memory syscall implementations (brk, mmap, mprotect, munmap).
//!
//! The architecture-specific syscall implementations import these helpers
//! and provide arch-specific TLB flush operations.

// Conditional imports based on architecture
#[cfg(target_arch = "x86_64")]
use x86_64::structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB};
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::{Page, PageTableFlags, PhysFrame, Size4KiB, VirtAddr};

use crate::memory::vma::Protection;

/// Page size constant (4 KiB)
pub const PAGE_SIZE: u64 = 4096;

/// Maximum heap size (64MB) - prevents runaway allocation
pub const MAX_HEAP_SIZE: u64 = 64 * 1024 * 1024;

/// Round up to page size
#[inline]
pub fn round_up_to_page(size: u64) -> u64 {
    (size + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}

/// Round down to page size
#[inline]
pub fn round_down_to_page(addr: u64) -> u64 {
    addr & !(PAGE_SIZE - 1)
}

/// Check if address is page-aligned
#[inline]
pub fn is_page_aligned(addr: u64) -> bool {
    (addr & (PAGE_SIZE - 1)) == 0
}

/// Convert protection flags to page table flags
pub fn prot_to_page_flags(prot: Protection) -> PageTableFlags {
    let mut flags = PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE;
    if prot.contains(Protection::WRITE) {
        flags |= PageTableFlags::WRITABLE;
    }
    // Note: x86_64 doesn't have a built-in execute-disable bit in basic paging
    // NX (No-Execute) requires enabling NXE bit in EFER MSR, which we can add later
    flags
}

/// Get the current thread ID from per-CPU data (architecture-independent)
///
/// Returns None if no current thread is set.
#[cfg(target_arch = "x86_64")]
pub fn get_current_thread_id() -> Option<u64> {
    crate::per_cpu::current_thread().map(|thread| thread.id)
}

#[cfg(target_arch = "aarch64")]
pub fn get_current_thread_id() -> Option<u64> {
    crate::per_cpu_aarch64::current_thread().map(|thread| thread.id)
}

/// Flush TLB for a single page on every CPU that may cache it
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn flush_tlb(addr: VirtAddr) {
    crate::memory::tlb::flush_page(addr);
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub fn flush_tlb(addr: VirtAddr) {
    crate::memory::arch_stub::tlb::flush(addr);
}

/// Flush after mapping a page whose entry was not present. x86 caches no
/// translation for a non-present page, so no other CPU has one to drop and
/// only this CPU's entry is invalidated.
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn flush_new_mapping(addr: VirtAddr) {
    x86_64::instructions::tlb::flush(addr);
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub fn flush_new_mapping(addr: VirtAddr) {
    flush_tlb(addr);
}

/// Helper function to clean up mapped pages on mmap failure
///
/// This is used when a multi-page mapping fails partway through.
/// It unmaps and frees any pages that were successfully mapped before the failure.
pub fn cleanup_mapped_pages(
    page_table: &mut crate::memory::process_memory::ProcessPageTable,
    mapped_pages: &[(Page<Size4KiB>, PhysFrame<Size4KiB>)],
) {
    log::warn!(
        "cleanup_mapped_pages: cleaning up {} already-mapped pages due to failure",
        mapped_pages.len()
    );

    let mut leaves = crate::memory::process_memory::LeafBatch::new();
    for (page, _) in mapped_pages.iter() {
        match page_table.unmap_page_deferred(*page) {
            Ok(leaf) => {
                leaves.push(leaf);
            }
            Err(e) => {
                log::error!(
                    "cleanup_mapped_pages: failed to unmap page {:#x}: {}",
                    page.start_address().as_u64(),
                    e
                );
            }
        }
    }
}

/// The highest page-aligned range of `length` bytes in the mmap region that no
/// VMA overlaps, as Linux's top-down allocator places mappings. A range munmap
/// freed is used again, so a process that maps and unmaps over and over neither
/// runs down through its address space nor grows its page tables, which
/// unmapping does not free. The hint records the placement. No range when no gap
/// above `MMAP_REGION_START` is large enough, the floor `is_valid_user_range`'s
/// mmap arm polices (#742). The mapping lock held exclusive.
///
/// A caller may release the mapping lock between placing a range and publishing
/// its VMA (to allocate frames). The range stays in `mmap_pending` until
/// `clear_for_mapping` publishes it or `release_placement` gives it back, and
/// no other placement takes it meanwhile, so two threads mapping at once never
/// pick the same gap. Every caller does one or the other on every path, so the
/// list holds only placements in flight, and none is ever dropped to make room:
/// a dropped placement still being mapped could be handed out again.
/// claim-lint:ok: the placement protocol of `place_below_hint`, `clear_for_mapping` and `release_placement` in kernel/src/syscall/mmap.rs and this file, pinned by tests/mmap_floor_structure.rs.
pub fn place_below_hint(space: &mut crate::memory::address_space::SpaceMut<'_>, length: u64) -> Option<u64> {
    use crate::memory::vma::{MMAP_REGION_END, MMAP_REGION_START};
    if space.mapping.mmap_pending.try_reserve(1).is_err() {
        return place_below(space, space.mapping.mmap_hint, length);
    }
    if let Some(gaps) = &space.mapping.mmap_gaps {
        let candidate = gaps.highest_fit(length)?;
        reserve_placement(space, candidate, length);
        return Some(candidate);
    }

    // Reconstruct after fork, exec or a failed index allocation. Even if the
    // index cannot be allocated, this sorted snapshot can still place a range.
    let mut taken: alloc::vec::Vec<(u64, u64)> = alloc::vec::Vec::new();
    if taken
        .try_reserve_exact(space.mapping.vmas.len() + space.mapping.mmap_pending.len())
        .is_err()
    {
        // No room to sort the VMAs: place below the lowest placement instead,
        // which no pending placement lies under.
        return place_below(space, space.mapping.mmap_hint, length);
    }
    taken.extend(
        space.mapping.vmas
            .iter()
            .map(|vma| (vma.start.as_u64(), vma.end.as_u64()))
            .chain(space.mapping.mmap_pending.iter().copied())
            .filter(|&(start, end)| end > MMAP_REGION_START && start < MMAP_REGION_END),
    );
    // Highest first: the gaps are [end, top) between neighbours, from the top down.
    taken.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    space.mapping.mmap_gaps = MmapGaps::from_occupied(&taken);
    let mut top = MMAP_REGION_END;
    for &(start, end) in taken
        .iter()
        .chain(core::iter::once(&(0, MMAP_REGION_START)))
    {
        if let Some(candidate) = top.checked_sub(length).map(round_down_to_page) {
            if candidate >= end.max(MMAP_REGION_START) {
                reserve_placement(space, candidate, length);
                return Some(candidate);
            }
        }
        top = top.min(start);
        if top <= MMAP_REGION_START {
            break;
        }
    }
    None
}

fn reserve_placement(space: &mut crate::memory::address_space::SpaceMut<'_>, start: u64, length: u64) {
    space.mapping.mmap_hint = space.mapping.mmap_hint.min(start);
    let end = start + length;
    // Room was reserved above.
    space.mapping.mmap_pending.push((start, end));
    MmapGaps::cover(&mut space.mapping.mmap_gaps, start, end);
}

/// Forget the pending placements overlapping `[start, end)`: the range is being
/// published, or the mapping it was placed for failed. The mapping lock held exclusive.
pub fn release_placement(space: &mut crate::memory::address_space::SpaceMut<'_>, start: u64, end: u64) {
    let mapping = &mut *space.mapping;
    let gaps = &mut mapping.mmap_gaps;
    mapping.mmap_pending.retain(|&(s, e)| {
        if s < end && start < e {
            MmapGaps::uncover(gaps, s, e);
            false
        } else {
            true
        }
    });
}

/// Whether a pending placement overlaps `[start, end)`. The mapping lock held.
pub fn placement_pending(space: &crate::memory::address_space::SpaceMut<'_>, start: u64, end: u64) -> bool {
    space.mapping.mmap_pending.iter().any(|&(s, e)| s < end && start < e)
}

/// The highest page-aligned range of `length` bytes below `top` that no VMA
/// overlaps, which the hint then moves down to; the descent steps under each
/// VMA it meets. No range below `MMAP_REGION_START`. The mapping lock held exclusive.
fn place_below(space: &mut crate::memory::address_space::SpaceMut<'_>, mut top: u64, length: u64) -> Option<u64> {
    loop {
        let start = round_down_to_page(top.checked_sub(length)?);
        if start < crate::memory::vma::MMAP_REGION_START {
            return None;
        }
        let end = start + length;
        match space.mapping.vmas
            .iter()
            .filter(|vma| vma.start.as_u64() < end && start < vma.end.as_u64())
            .map(|vma| vma.start.as_u64())
            .min()
        {
            // Strictly below `top`, since the overlap starts before `end`.
            Some(lowest) => top = lowest,
            None => {
                space.mapping.mmap_hint = start;
                return Some(start);
            }
        }
    }
}

/// Free ranges in the mmap window, excluding both live VMAs and pending
/// placements. This is a cache of their union's complement. Callers update it
/// under the mapping lock, or discard it if its bookkeeping runs out of memory.
/// Splitting a VMA without changing what it covers needs no update.
pub(crate) struct MmapGaps {
    root: Option<usize>,
    nodes: alloc::vec::Vec<GapNode>,
    free: Option<usize>,
}

#[derive(Clone, Copy)]
struct Gap {
    start: u64,
    end: u64,
}

impl Gap {
    fn usable(self) -> u64 {
        let first_page = round_down_to_page(self.start + PAGE_SIZE - 1);
        self.end.saturating_sub(first_page)
    }
}

#[derive(Clone, Copy)]
enum GapNode {
    Leaf(Gap),
    // `split` divides the addresses at their highest differing bit. The bit
    // is the least significant set bit of `split`.
    Branch {
        split: u64,
        low: usize,
        high: usize,
        largest: u64,
    },
    Free(Option<usize>),
}

impl MmapGaps {
    fn from_occupied(taken: &[(u64, u64)]) -> Option<Self> {
        use crate::memory::vma::{MMAP_REGION_END, MMAP_REGION_START};
        let mut gaps = Self {
            root: None,
            nodes: alloc::vec::Vec::new(),
            free: None,
        };
        let mut bottom = MMAP_REGION_START;
        for &(start, end) in taken
            .iter()
            .rev()
            .chain(core::iter::once(&(MMAP_REGION_END, MMAP_REGION_END)))
        {
            if bottom < start {
                gaps.insert(Gap {
                    start: bottom,
                    end: start,
                })?;
            }
            bottom = bottom.max(end);
        }
        Some(gaps)
    }

    fn highest_fit(&self, length: u64) -> Option<u64> {
        let mut slot = self.root?;
        if self.largest(slot) < length {
            return None;
        }
        loop {
            match self.nodes[slot] {
                GapNode::Leaf(gap) => return Some(round_down_to_page(gap.end - length)),
                GapNode::Branch { low, high, .. } => {
                    slot = if self.largest(high) >= length {
                        high
                    } else {
                        low
                    };
                }
                GapNode::Free(_) => unreachable!(),
            }
        }
    }

    /// Occupy a range that was free. If it disagrees with the cache or the
    /// cache cannot grow, the live VMA and pending lists remain authoritative.
    pub(crate) fn cover(index: &mut Option<Self>, start: u64, end: u64) {
        use crate::memory::vma::{MMAP_REGION_END, MMAP_REGION_START};
        let (start, end) = (start.max(MMAP_REGION_START), end.min(MMAP_REGION_END));
        if start >= end {
            return;
        }
        if let Some(tree) = index {
            if tree.cut(start, end).is_none() {
                *index = None;
            }
        }
    }

    fn cut(&mut self, start: u64, end: u64) -> Option<()> {
        let gap = self.neighbour(self.root?, start, false)?;
        if gap.end < end {
            return None;
        }
        self.remove(gap.start);
        if gap.start < start {
            self.insert(Gap {
                start: gap.start,
                end: start,
            })?;
        }
        if end < gap.end {
            self.insert(Gap {
                start: end,
                end: gap.end,
            })?;
        }
        Some(())
    }

    /// Give back an occupied range, joining its free neighbours.
    pub(crate) fn uncover(index: &mut Option<Self>, start: u64, end: u64) {
        use crate::memory::vma::{MMAP_REGION_END, MMAP_REGION_START};
        let (start, end) = (start.max(MMAP_REGION_START), end.min(MMAP_REGION_END));
        if start >= end {
            return;
        }
        if let Some(tree) = index {
            if tree.join(start, end).is_none() {
                *index = None;
            }
        }
    }

    fn join(&mut self, mut start: u64, mut end: u64) -> Option<()> {
        if let Some(below) = self
            .root
            .and_then(|slot| self.neighbour(slot, start, false))
        {
            if below.end > start {
                return None;
            }
            if below.end == start {
                self.remove(below.start);
                start = below.start;
            }
        }
        if let Some(above) = self.root.and_then(|slot| self.neighbour(slot, start, true)) {
            if above.start < end {
                return None;
            }
            if above.start == end {
                self.remove(above.start);
                end = above.end;
            }
        }
        self.insert(Gap { start, end })
    }

    /// Inclusive predecessor or successor by gap start.
    fn neighbour(&self, slot: usize, key: u64, successor: bool) -> Option<Gap> {
        match self.nodes[slot] {
            GapNode::Leaf(gap) => {
                ((gap.start >= key && successor) || (gap.start <= key && !successor)).then_some(gap)
            }
            GapNode::Branch {
                split, low, high, ..
            } if key < split => self
                .neighbour(low, key, successor)
                .or_else(|| successor.then(|| self.edge(high, false))),
            GapNode::Branch { low, high, .. } => self
                .neighbour(high, key, successor)
                .or_else(|| (!successor).then(|| self.edge(low, true))),
            GapNode::Free(_) => unreachable!(),
        }
    }

    fn edge(&self, mut slot: usize, highest: bool) -> Gap {
        loop {
            match self.nodes[slot] {
                GapNode::Leaf(gap) => return gap,
                GapNode::Branch { low, high, .. } => slot = if highest { high } else { low },
                GapNode::Free(_) => unreachable!(),
            }
        }
    }

    fn largest(&self, slot: usize) -> u64 {
        match self.nodes[slot] {
            GapNode::Leaf(gap) => gap.usable(),
            GapNode::Branch { largest, .. } => largest,
            GapNode::Free(_) => unreachable!(),
        }
    }

    fn branch(&self, split: u64, low: usize, high: usize) -> GapNode {
        GapNode::Branch {
            split,
            low,
            high,
            largest: self.largest(low).max(self.largest(high)),
        }
    }

    fn alloc_slot(&mut self, node: GapNode) -> Option<usize> {
        if let Some(slot) = self.free {
            let GapNode::Free(next) = self.nodes[slot] else {
                unreachable!()
            };
            self.free = next;
            self.nodes[slot] = node;
            Some(slot)
        } else {
            self.nodes.try_reserve(1).ok()?;
            let slot = self.nodes.len();
            self.nodes.push(node);
            Some(slot)
        }
    }

    fn free_slot(&mut self, slot: usize) {
        self.nodes[slot] = GapNode::Free(self.free);
        self.free = Some(slot);
    }

    fn insert(&mut self, gap: Gap) -> Option<()> {
        let leaf = self.alloc_slot(GapNode::Leaf(gap))?;
        let Some(root) = self.root else {
            self.root = Some(leaf);
            return Some(());
        };
        let mut slot = root;
        while let GapNode::Branch {
            split, low, high, ..
        } = self.nodes[slot]
        {
            slot = if gap.start < split { low } else { high };
        }
        let GapNode::Leaf(other) = self.nodes[slot] else {
            unreachable!()
        };
        let bit = 1 << (gap.start ^ other.start).checked_ilog2()?;
        let split = gap.start.max(other.start) & !(bit - 1);
        self.root = Some(self.graft(root, leaf, gap.start, split)?);
        Some(())
    }

    fn graft(&mut self, slot: usize, leaf: usize, key: u64, new_split: u64) -> Option<usize> {
        if let GapNode::Branch {
            split,
            mut low,
            mut high,
            ..
        } = self.nodes[slot]
        {
            if split.trailing_zeros() > new_split.trailing_zeros() {
                if key < split {
                    low = self.graft(low, leaf, key, new_split)?;
                } else {
                    high = self.graft(high, leaf, key, new_split)?;
                }
                self.nodes[slot] = self.branch(split, low, high);
                return Some(slot);
            }
        }
        let (low, high) = if key < new_split {
            (leaf, slot)
        } else {
            (slot, leaf)
        };
        self.alloc_slot(self.branch(new_split, low, high))
    }

    fn remove(&mut self, key: u64) {
        if let Some(root) = self.root {
            self.root = self.remove_from(root, key);
        }
    }

    fn remove_from(&mut self, slot: usize, key: u64) -> Option<usize> {
        match self.nodes[slot] {
            GapNode::Leaf(gap) => {
                debug_assert_eq!(gap.start, key);
                self.free_slot(slot);
                return None;
            }
            GapNode::Branch {
                split,
                mut low,
                mut high,
                ..
            } => {
                if key < split {
                    if let Some(child) = self.remove_from(low, key) {
                        low = child;
                    } else {
                        self.free_slot(slot);
                        return Some(high);
                    }
                } else if let Some(child) = self.remove_from(high, key) {
                    high = child;
                } else {
                    self.free_slot(slot);
                    return Some(low);
                }
                self.nodes[slot] = self.branch(split, low, high);
            }
            GapNode::Free(_) => unreachable!(),
        }
        Some(slot)
    }
}

/// Pages mapped per mapping-lock section by `map_prepared_frames`.
const MAP_CHUNK_PAGES: usize = 64;

/// Allocate and zero `count` frames with no lock held, for
/// `map_prepared_frames`. On failure every frame already allocated is freed.
pub fn allocate_zeroed_frames(count: usize) -> Option<alloc::vec::Vec<PhysFrame<Size4KiB>>> {
    let mut frames = alloc::vec::Vec::new();
    if frames.try_reserve_exact(count).is_err() {
        return None;
    }
    let physical_memory_offset = crate::memory::physical_memory_offset().as_u64();
    for _ in 0..count {
        let Some(frame) = crate::memory::frame_allocator::allocate_frame() else {
            for frame in frames {
                crate::memory::frame_allocator::deallocate_frame(frame);
            }
            return None;
        };
        unsafe {
            core::ptr::write_bytes(
                (physical_memory_offset + frame.start_address().as_u64()) as *mut u8,
                0,
                PAGE_SIZE as usize,
            );
        }
        frames.push(frame);
    }
    // Publish initialized contents before any caller installs a user PTE.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
    }
    Some(frames)
}

/// What `map_prepared_frames` installed.
pub struct PreparedMapping {
    /// Every frame went in: no other thread unmapped or filled part of the
    /// range first.
    pub complete: bool,
    /// The process is under mlockall(MCL_FUTURE) without MCL_ONFAULT, so the
    /// caller populates the range.
    pub populate: bool,
}

/// Source of `Vma::reservation` tokens; 0 means no reservation.
static NEXT_RESERVATION: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// Map `frames` at consecutive pages from `start` into the page table of the
/// address space `address_space`, holding its mapping lock exclusive for each
/// `MAP_CHUNK_PAGES` pages. The leaf frames are allocated and zeroed before
/// this call, with no lock held; under the lock `map_page()` still reserves
/// leaf-record storage and allocates any missing intermediate table frames.
///
/// The first section makes the range ready (`clear_for_mapping`: the limit
/// checks against the live mappings, MAP_FIXED's replacement of what is there,
/// MAP_FIXED_NOREPLACE's EEXIST, room for an mlockall(MCL_FUTURE) lock) and
/// publishes `vma` whole, carrying a reservation token, and its lock, so no
/// other thread sees the range empty and no other mapping can claim any of
/// it. Until the last section clears the token, faults and kernel copies into
/// a page not yet installed retry. Each section re-checks that the process still owns the table whose root is `root`, and
/// installs a frame only where a VMA carrying the token still covers its page,
/// with that VMA's protection, and only where no page is mapped yet: another
/// thread may unmap, mprotect or populate part of the range meanwhile, and the
/// result is as if it had done so after this call. The frames not installed
/// are freed. The caller syncs `frames` for instruction fetch when
/// `page_flags` allows execute (`anon_map::sync_for_execution`); a page
/// whose VMA gained execute meanwhile is synced here, before it is mapped.
///
/// New descriptors replace invalid ones, so no TLB entry needs flushing. If
/// `map_page` fails, every frame not installed is freed and
/// `unmap_reservation` removes the VMAs that still carry the token, with
/// their pages and locks, and nothing else. A table that stopped being the
/// process's keeps the pages it got in its own leaf custody, which its
/// retirement releases.
pub fn map_prepared_frames(
    address_space: &crate::memory::address_space::AddressSpace,
    root: u64,
    start: u64,
    frames: alloc::vec::Vec<PhysFrame<Size4KiB>>,
    page_flags: PageTableFlags,
    mut vma: crate::memory::vma::Vma,
) -> Result<PreparedMapping, u64> {
    use crate::syscall::ErrorCode;

    let end = start + (frames.len() as u64) * PAGE_SIZE;
    let free_from = |index: usize| {
        for frame in &frames[index..] {
            crate::memory::frame_allocator::deallocate_frame(*frame);
        }
    };
    let token = NEXT_RESERVATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let prot = vma.prot;
    vma.reservation = token;
    let mut unpublished = Some(vma);
    let mut populate = false;
    let mut complete = true;
    let mut next = 0usize;
    loop {
        let mut manager_guard = address_space.change_current();
        let process = &mut manager_guard;
        if process
            .tables
            .table
            .as_ref()
            .map(|page_table| page_table.level_4_frame().start_address().as_u64())
            != Some(root)
        {
            free_from(next);
            return Err(ErrorCode::OutOfMemory as u64);
        }
        if let Some(vma) = unpublished.take() {
            // The page tables and leaf records the range needs are made
            // before it is cleared, and the clear keeps the tables it empties,
            // so no step after the clear can be refused for want of memory
            // and a refused MAP_FIXED leaves the mapping it would replace.
            let prepared = process
                .tables
                .table
                .as_deref_mut()
                .map(|page_table| page_table.prepare_user_range(start, end));
            if !matches!(prepared, Some(Ok(()))) {
                free_from(0);
                return Err(ErrorCode::OutOfMemory as u64);
            }
            if let Err(errno) = crate::syscall::mmap::clear_for_mapping(
                process,
                start,
                end,
                vma.prot,
                vma.flags,
                crate::syscall::mmap::EmptyTables::Keep,
            ) {
                free_from(0);
                return Err(errno);
            }
            // clear_for_mapping reserved room for the push and the lock.
            process.push_vma(vma);
            crate::syscall::memory_advice::record_future(&mut process.tables, start, end);
            populate = process.tables.memory_locks.future && !process.tables.memory_locks.onfault;
        }
        let crate::memory::address_space::SpaceMut { mapping, tables, .. } = process;
        let vmas = &mut mapping.vmas;
        let Some(page_table) = tables.table.as_mut() else {
            free_from(next);
            return Err(ErrorCode::OutOfMemory as u64);
        };

        let chunk_end = (next + MAP_CHUNK_PAGES).min(frames.len());
        let mut failed = false;
        while next < chunk_end {
            let address = start + (next as u64) * PAGE_SIZE;
            let Some(owner) = vmas.iter().find(|v| {
                v.reservation == token && v.start.as_u64() <= address && address < v.end.as_u64()
            }) else {
                crate::memory::frame_allocator::deallocate_frame(frames[next]);
                complete = false;
                next += 1;
                continue;
            };
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
            if page_table.translate(page.start_address()).is_some() {
                crate::memory::frame_allocator::deallocate_frame(frames[next]);
                complete = false;
                next += 1;
                continue;
            }
            let flags = if owner.prot == prot {
                page_flags
            } else {
                crate::memory::anon_map::page_flags(owner.prot)
            };
            // mprotect added execute to this page's VMA after the caller
            // prepared its frames without the sync (`sys_mmap`), and synced
            // only the pages already mapped.
            if page_flags.contains(PageTableFlags::NO_EXECUTE) && !flags.contains(PageTableFlags::NO_EXECUTE) {
                crate::memory::anon_map::sync_for_execution([frames[next]]);
            }
            if page_table.map_page(page, frames[next], flags).is_err() {
                failed = true;
                break;
            }
            next += 1;
        }
        if failed {
            drop(manager_guard);
            free_from(next);
            unmap_reservation(address_space, root, token, start, next);
            return Err(ErrorCode::OutOfMemory as u64);
        }
        if next == frames.len() {
            for vma in vmas.iter_mut().filter(|v| v.reservation == token) {
                vma.reservation = 0;
            }
            return Ok(PreparedMapping { complete, populate });
        }
    }
}

/// Undo a failed `map_prepared_frames`: unmap the pages among the first
/// `count` from `start` that a VMA carrying `token` still covers, holding
/// the mapping lock for each `MAP_CHUNK_PAGES` pages, then remove those VMAs
/// and their locks. No page outside those VMAs is touched. Each page is flushed before its frame is released.
/// Stops once the process no longer owns the table whose root is `root`; that
/// table's retirement releases the rest.
fn unmap_reservation(
    address_space: &crate::memory::address_space::AddressSpace,
    root: u64,
    token: u64,
    start: u64,
    count: usize,
) {
    let mut unmapped = 0usize;
    loop {
        let mut guard = address_space.change_current();
        let crate::memory::address_space::SpaceMut { mapping, tables, .. } = &mut guard;
        let crate::memory::address_space::Mapping { vmas, mmap_gaps, .. } = &mut **mapping;
        let crate::memory::address_space::Tables { table: page_table, memory_locks, .. } = &mut **tables;
        let Some(page_table) = page_table
            .as_mut()
            .filter(|page_table| page_table.level_4_frame().start_address().as_u64() == root)
        else {
            return;
        };
        if unmapped == count {
            // Each removal can split one interval. The publication's
            // `prepare_future_mapping` left room for one after recording the
            // lock, so unless another thread used that room meanwhile, the
            // VMA as published loses its lock with no allocation. A piece
            // another thread split off needs one more interval, and the
            // heap's refusal of it leaves that piece's lock.
            for vma in vmas.iter().filter(|v| v.reservation == token) {
                let _ = memory_locks.try_remove(vma.start.as_u64(), vma.end.as_u64());
            }
            let removed = vmas
                .iter()
                .filter(|v| v.reservation == token)
                .fold(None, |span: Option<(u64, u64)>, v| {
                    let (start, end) = (v.start.as_u64(), v.end.as_u64());
                    Some(span.map_or((start, end), |(a, b)| (a.min(start), b.max(end))))
                });
            vmas.retain(|v| {
                if v.reservation == token {
                    MmapGaps::uncover(mmap_gaps, v.start.as_u64(), v.end.as_u64());
                    false
                } else {
                    true
                }
            });
            // The tables the removed VMAs used and no surviving VMA needs go
            // back, as munmap gives them back.
            if let Some((low, high)) = removed {
                let floor = vmas
                    .iter()
                    .map(|v| v.end.as_u64())
                    .filter(|end| *end <= low)
                    .max()
                    .unwrap_or(0);
                let ceiling = vmas
                    .iter()
                    .map(|v| v.start.as_u64())
                    .filter(|start| *start >= high)
                    .min()
                    .unwrap_or(crate::memory::layout::USER_STACK_REGION_END);
                page_table.reclaim_empty_tables(low..high, floor..ceiling);
            }
            return;
        }
        let chunk_end = (unmapped + MAP_CHUNK_PAGES).min(count);
        let mut leaves = crate::memory::process_memory::LeafBatch::new();
        for index in unmapped..chunk_end {
            let address = start + (index as u64) * PAGE_SIZE;
            if !vmas.iter().any(|v| {
                v.reservation == token && v.start.as_u64() <= address && address < v.end.as_u64()
            }) {
                continue;
            }
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
            if let Ok(leaf) = page_table.unmap_page_deferred(page) {
                leaves.push(leaf);
            }
        }
        unmapped = chunk_end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_page_alignment() {
        assert!(is_page_aligned(0));
        assert!(is_page_aligned(4096));
        assert!(is_page_aligned(8192));
        assert!(!is_page_aligned(1));
        assert!(!is_page_aligned(4097));
    }

    #[test]
    fn test_round_up_to_page() {
        assert_eq!(round_up_to_page(0), 0);
        assert_eq!(round_up_to_page(1), 4096);
        assert_eq!(round_up_to_page(4096), 4096);
        assert_eq!(round_up_to_page(4097), 8192);
    }

    #[test]
    fn test_round_down_to_page() {
        assert_eq!(round_down_to_page(0), 0);
        assert_eq!(round_down_to_page(4095), 0);
        assert_eq!(round_down_to_page(4096), 4096);
        assert_eq!(round_down_to_page(8191), 4096);
    }
}
