//! Per-process memory management
//!
//! This module provides per-process page tables and address space isolation.

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::{
    Cr3, FrameAllocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysAddr,
    PhysFrame, Size4KiB, Translate, VirtAddr,
};
use crate::memory::frame_allocator::return_lease;
use crate::memory::frame_allocator::{
    acquire_leaf_mapping, allocate_frame_leased, deallocate_leaf_frame, FrameLease, FrameOwner,
    LeafMappingClass, ReturnOutcome,
};
use crate::memory::fork_copy::CopyChecked;
use crate::memory::layout::USER_STACK_REGION_END;
#[cfg(target_arch = "x86_64")]
use x86_64::{
    registers::control::Cr3,
    structures::paging::{
        FrameAllocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysFrame,
        Size4KiB, Translate,
    },
    PhysAddr, VirtAddr,
};

#[path = "leaf_move.rs"]
mod leaf_move;
#[path = "leaf_audit.rs"]
mod leaf_audit;
use leaf_audit::LeafAudit;
#[path = "leaf_occupancy.rs"]
mod leaf_occupancy;
use leaf_occupancy::Occupancy;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::PageTableEntry;
#[cfg(target_arch = "x86_64")]
use x86_64::structures::paging::page_table::PageTableEntry;

/// The descriptors of the page-table page at `phys`, each read and written in
/// one access. A fork lowers its parent's leaf descriptors while other CPUs
/// may be translating through them (`ProcessPageTable::share_user_leaves`),
/// and a walk that can overlap that one reads them through this rather than
/// through a `PageTable` reference.
///
/// # Safety
///
/// `phys` is a page-table page, which the physical-memory window maps.
pub(crate) unsafe fn descriptors<'a>(phys: PhysAddr) -> &'a [AtomicU64; 512] {
    let virt = crate::memory::physical_memory_offset() + phys.as_u64();
    // SAFETY: a page-table page is 512 entries, each `repr(transparent)` over
    // a u64 on both architectures, page-aligned, as the caller guarantees.
    unsafe { &*virt.as_ptr::<[AtomicU64; 512]>() }
}

/// A descriptor value read from `descriptors`, as an entry.
pub(crate) fn descriptor_entry(raw: u64) -> PageTableEntry {
    // SAFETY: `PageTableEntry` is `repr(transparent)` over a u64, and every
    // value is an entry.
    unsafe { core::mem::transmute::<u64, PageTableEntry>(raw) }
}

/// An entry as the descriptor value to store through `descriptors`.
fn descriptor_value(entry: PageTableEntry) -> u64 {
    // SAFETY: `PageTableEntry` is `repr(transparent)` over a u64.
    unsafe { core::mem::transmute::<PageTableEntry, u64>(entry) }
}

// ============================================================================
// Copy-on-Write (CoW) Support
// ============================================================================

/// Copy-on-Write flag - uses bit 9 (available for OS use in x86_64 page tables)
///
/// When set: page is read-only due to CoW sharing (was originally writable)
/// When clear: page is truly read-only or writable as intended
///
/// This flag distinguishes between:
/// - Pages that are read-only because they're CoW-shared (can become writable after copy)
/// - Pages that are genuinely read-only (e.g., code sections)
pub const COW_FLAG: PageTableFlags = PageTableFlags::BIT_9;

/// Check if a page has Copy-on-Write semantics
///
/// A CoW page is one that was originally writable but is currently marked
/// read-only for sharing. On write, it should be copied to a private page.
#[inline]
pub fn is_cow_page(flags: PageTableFlags) -> bool {
    flags.contains(COW_FLAG)
}

/// Convert writable page flags to CoW flags
///
/// Removes WRITABLE and adds COW_FLAG to mark the page as CoW-shared.
/// Used when setting up page sharing during fork().
#[inline]
#[allow(dead_code)]
pub fn make_cow_flags(original_flags: PageTableFlags) -> PageTableFlags {
    let mut flags = original_flags;
    flags.remove(PageTableFlags::WRITABLE);
    flags.insert(COW_FLAG);
    flags
}

/// Convert CoW page flags back to private writable flags
///
/// Adds WRITABLE and removes COW_FLAG after copying the page.
/// Used when handling a CoW fault - the new private copy becomes writable.
#[inline]
pub fn make_private_flags(original_flags: PageTableFlags) -> PageTableFlags {
    let mut flags = original_flags;
    flags.insert(PageTableFlags::WRITABLE);
    flags.remove(COW_FLAG);
    flags
}

/// A per-process page table
///
/// On x86_64: Contains a full PML4 with kernel mappings copied from the master.
/// On ARM64: Contains only a TTBR0 L0 table for userspace; kernel uses TTBR1 automatically.
pub struct ProcessPageTable {
    /// Physical frame containing the L0/PML4 page table
    /// On x86_64: This is the PML4 frame loaded into CR3
    /// On ARM64: This is the L0 frame loaded into TTBR0_EL1
    level_4_frame: PhysFrame,
    /// The mapper for this page table
    mapper: OffsetPageTable<'static>,
    /// Allocator authority for the root. PR-1c consumes this after proving the
    /// address space is no longer live; PR-1b intentionally never returns it.
    root_lease: FrameLease,
    /// Allocation-derived custody for every intermediate table we created.
    tables: OwnedTableFrames,
    /// Root-table slots whose sub-hierarchy this address space allocated.
    owned_root_slots: RootSlotOwnership,
    /// One allocation-derived custody record per user virtual page.
    leaves: OwnedLeafFrames,
    /// Never-reused identity of this address space (see `address_space`).
    space: u64,
    /// Pages copy-on-write faults copied into this space (`cow_copies`).
    cow_copies: u64,
    pub(crate) resident: crate::task::accounting::Resident,
    /// The pages of this space that are in swap.
    pub(crate) swapped: super::swap::shadow::Shadow,
    /// Superseded VMAs keep shared writer custody until this root retires.
    retired_vmas: super::vma_index::VmaIndex,
    /// x86_64: another row ran on the space this table served
    /// (`note_space_shared`); true until the space says otherwise.
    #[cfg(target_arch = "x86_64")]
    space_shared: bool,
}

static NEXT_ADDRESS_SPACE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

fn next_address_space() -> u64 {
    NEXT_ADDRESS_SPACE.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

/// What revoking one user page found.
pub(crate) enum Revoked {
    /// Neither a descriptor nor a custody record.
    Absent,
    /// Descriptor and record removed. Flush, then release.
    Leaf(ReleasedLeaf),
}

/// Revocation found the descriptor and the custody record disagreeing. Any
/// descriptor has been cleared and its TLB entry flushed, so the page is no
/// longer reachable; the frame reference it may hold is kept, because without
/// a record the reference cannot be accounted.
pub(crate) struct RevokeFailed;

const ROOT_SLOT_WORDS: usize = 8;

/// Tracks root slots whose sub-hierarchy belongs exclusively to this address
/// space. x86 `new()` copies the master kernel's root entries verbatim, so a
/// populated slot is shared with the kernel and every other address space unless
/// this table allocated it. Writing through a shared slot would alias kernel
/// pages into a process and record master-kernel table frames as this process's
/// custody, which retirement would later free while the kernel still walks them.
#[derive(Clone, Copy)]
struct RootSlotOwnership {
    words: [u64; ROOT_SLOT_WORDS],
}

impl RootSlotOwnership {
    const fn new() -> Self {
        Self {
            words: [0; ROOT_SLOT_WORDS],
        }
    }

    fn contains(&self, slot: usize) -> bool {
        self.words[slot >> 6] & (1u64 << (slot & 63)) != 0
    }

    fn insert(&mut self, slot: usize) {
        self.words[slot >> 6] |= 1u64 << (slot & 63);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootSlotCustody {
    Owned,
    Vacant,
    Inherited,
}

#[cfg(feature = "boot_tests")]
const GATE_SENTINEL_PAGE_OFFSET: u64 = 0x0040_0000;

/// One sentinel address a boot fixture may map into this table, with the number
/// of intermediate tables that mapping it will make the table record.
#[cfg(feature = "boot_tests")]
#[derive(Clone, Copy)]
pub(crate) struct GateSentinel {
    pub(crate) address: u64,
    pub(crate) table_frames: usize,
}

#[derive(Clone, Copy)]
enum LeafMapping {
    Owned,
    External,
}

#[derive(Clone, Copy)]
struct LeafRecord {
    page: u64,
    mapping: LeafMapping,
}

/// A user leaf removed from its page table whose TLB entry may still be
/// cached. Pass it to `flush()` or `LeafBatch` before releasing its frame.
/// Dropping it alone retains the frame reference.
#[must_use = "flush and release the leaf, or its frame is never freed"]
pub struct ReleasedLeaf {
    record: LeafRecord,
    frame: PhysFrame,
    /// The page-table root the leaf was removed from.
    root: u64,
}

impl ReleasedLeaf {
    /// Invalidate the page's TLB entry on every CPU that may cache a
    /// translation of its address space. The descriptor is already invalid,
    /// so a replacement mapped after this call is break-before-make.
    pub fn flush(self) -> FlushedLeaf {
        crate::memory::tlb::flush_user_page(self.root, VirtAddr::new(self.record.page));
        FlushedLeaf {
            record: self.record,
            frame: self.frame,
        }
    }
}

/// A removed user leaf whose TLB entry has been invalidated.
#[must_use = "release the leaf, or its frame is never freed"]
pub struct FlushedLeaf {
    record: LeafRecord,
    frame: PhysFrame,
}

impl FlushedLeaf {
    /// Drop the leaf's frame reference, freeing the frame at zero.
    pub fn release(self) {
        ProcessPageTable::release_leaf_record(self.record, self.frame);
    }
}

/// Leaves a `LeafBatch` holds before it flushes them.
const LEAF_BATCH_PAGES: usize = 64;

/// User leaves removed from one page table and not yet invalidated, flushed
/// together. Full batches and explicit finishes invalidate their leaves.
/// As with `ReleasedLeaf`,
/// a frame's reference is dropped only after its invalidation; `finish`, and
/// dropping the batch, do both.
pub struct LeafBatch {
    leaves: [Option<ReleasedLeaf>; LEAF_BATCH_PAGES],
    len: usize,
}

impl LeafBatch {
    pub fn new() -> Self {
        Self {
            leaves: [const { None }; LEAF_BATCH_PAGES],
            len: 0,
        }
    }

    /// Add a removed leaf, flushing the batch first when it is full or holds
    /// leaves of another page table.
    pub fn push(&mut self, leaf: ReleasedLeaf) {
        let other_root = self.leaves[0]
            .as_ref()
            .is_some_and(|first| first.root != leaf.root);
        if self.len == LEAF_BATCH_PAGES || other_root {
            self.finish();
        }
        self.leaves[self.len] = Some(leaf);
        self.len += 1;
    }

    /// Invalidate every held leaf's translation, then release its frame.
    pub fn finish(&mut self) {
        self.flush();
        for leaf in self.leaves[..self.len].iter_mut().filter_map(Option::take) {
            ProcessPageTable::release_leaf_record(leaf.record, leaf.frame);
        }
        self.len = 0;
    }

    /// Invalidate the held leaves' translations. Each frame keeps the leaf's
    /// reference, for whoever holds the frame's number to give up with
    /// `ProcessPageTable::release_owned_frame` (`memory::swap`).
    pub(crate) fn flush_keeping_frames(&mut self) {
        self.flush();
        self.leaves[..self.len].fill_with(|| None);
        self.len = 0;
    }

    fn flush(&self) {
        let Some(root) = self.leaves[0].as_ref().map(|leaf| leaf.root) else {
            return;
        };
        let mut pages = [0u64; LEAF_BATCH_PAGES];
        for (page, leaf) in pages.iter_mut().zip(self.leaves[..self.len].iter().flatten()) {
            *page = leaf.record.page;
        }
        crate::memory::tlb::flush_user_pages(root, &pages[..self.len]);
    }
}

impl Default for LeafBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LeafBatch {
    fn drop(&mut self) {
        self.finish();
    }
}

/// User pages per leaf chunk: the span of one last-level table, 2 MiB.
const LEAF_CHUNK_PAGES: u64 = 512;
const LEAF_CHUNK_WORDS: usize = (LEAF_CHUNK_PAGES / 64) as usize;
/// Children per node of the record tree, as per page-table level.
const LEAF_FANOUT: usize = leaf_occupancy::SLOTS;

/// The custody records of the user pages in one 2 MiB-aligned span: which
/// pages are recorded, and which of those own their frame.
struct LeafChunk {
    recorded: [u64; LEAF_CHUNK_WORDS],
    owned: [u64; LEAF_CHUNK_WORDS],
}

impl LeafChunk {
    fn bit(page: u64) -> (usize, u64) {
        let index = (page >> 12) % LEAF_CHUNK_PAGES;
        ((index / 64) as usize, 1 << (index % 64))
    }
}

/// One level of the record tree, indexed by the same address bits as the
/// page-table level it shadows. `occupied` marks the slots holding a child
/// (`child` sets it, the teardown clears it), and `next` is the teardown
/// cursor.
struct LeafNode<T> {
    slots: [Option<Box<T>>; LEAF_FANOUT],
    occupied: Occupancy,
    next: usize,
}

impl<T: LeafZeroed> LeafNode<T> {
    /// The child in slot `index`, made (empty) first if the slot lacks one,
    /// with the slot marked occupied.
    fn child(&mut self, index: usize) -> Result<&mut T, &'static str> {
        let Self { slots, occupied, .. } = self;
        let child = leaf_slot(&mut slots[index])?;
        occupied.set(index);
        Ok(child)
    }
}

/// Record-tree types whose all-zero bit pattern is a valid empty value.
///
/// # Safety
/// Implementors must hold only integers and `Option<Box<_>>`, for which all
/// zero bits is `0` and `None`.
unsafe trait LeafZeroed: Sized {}
unsafe impl LeafZeroed for LeafChunk {}
unsafe impl<T> LeafZeroed for LeafNode<T> {}

/// Record-tree nodes and chunks made (`leaf_slot`) and freed since boot: the
/// heap the leaf records of an address space hold. The tree mirrors the page
/// tables above the last level, one node or chunk per table, so an oracle
/// derives both counts from the tables its fixture maps (F4).
#[cfg(feature = "boot_tests")]
static LEAF_TREE_MADE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static LEAF_TREE_FREED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The record-tree nodes and chunks made and freed since boot.
#[cfg(feature = "boot_tests")]
fn leaf_tree_counts_for_gate() -> (u64, u64) {
    use core::sync::atomic::Ordering;
    (LEAF_TREE_MADE.load(Ordering::Relaxed), LEAF_TREE_FREED.load(Ordering::Relaxed))
}

#[cfg(feature = "boot_tests")]
impl<T> Drop for LeafNode<T> {
    fn drop(&mut self) {
        LEAF_TREE_FREED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(feature = "boot_tests")]
impl Drop for LeafChunk {
    fn drop(&mut self) {
        LEAF_TREE_FREED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}

/// The value in `slot`, made empty first if there is none. The only step of
/// the record tree that allocates, and it can fail.
fn leaf_slot<T: LeafZeroed>(slot: &mut Option<Box<T>>) -> Result<&mut T, &'static str> {
    let node = match slot.take() {
        Some(node) => node,
        None => {
            let node =
                Box::<T>::try_new_zeroed().map_err(|_| "Failed to reserve leaf custody")?;
            #[cfg(feature = "boot_tests")]
            LEAF_TREE_MADE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            // SAFETY: `LeafZeroed` makes all-zero bits a valid empty `T`.
            unsafe { node.assume_init() }
        }
    };
    Ok(&mut **slot.insert(node))
}

/// Resumable custody-tree audit. Each child and terminal chunk is charged
/// once, and each word of a node's empty slots once; dropping a finished node
/// needs no recursive scan or allocation.
trait LeafDrain {
    fn drain_bounded(&mut self, budget: &mut u32) -> bool;
}

impl LeafDrain for LeafChunk {
    fn drain_bounded(&mut self, budget: &mut u32) -> bool {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        true
    }
}

impl<T: LeafDrain> LeafDrain for LeafNode<T> {
    fn drain_bounded(&mut self, budget: &mut u32) -> bool {
        loop {
            let Some(index) = self.occupied.seek(&mut self.next, budget) else {
                return self.next == LEAF_FANOUT;
            };
            if let Some(child) = self.slots[index].as_deref_mut() {
                if !child.drain_bounded(budget) {
                    return false;
                }
                self.slots[index] = None;
            }
            self.occupied.clear(index);
            // The child may consume the last unit. The cleared slot remains
            // at `next` until a later pass's seek passes over it.
            if *budget == 0 {
                return false;
            }
            self.next = index + 1;
            *budget -= 1;
        }
    }
}

/// Spans of 2 MiB, 1 GiB and 512 GiB.
type LeafSpans = LeafNode<LeafChunk>;
type LeafGigs = LeafNode<LeafSpans>;
type LeafRoot = LeafNode<LeafGigs>;

/// The leaf custody records of an address space, one per mapped user page.
/// They are bitmaps per 2 MiB span, in a tree shaped like the page tables
/// above the last level, so finding, recording or dropping a page's record
/// takes the same few steps however many pages are mapped (#1365). A span's
/// chunk, and the nodes above it, are made with its first record and kept
/// until teardown, as its page tables are: dropping a record (a copy-on-write
/// break, an unmap) never frees, and recording one again never allocates.
struct OwnedLeafFrames {
    root: Option<Box<LeafRoot>>,
    released: bool,
    audit: LeafAudit,
}

impl OwnedLeafFrames {
    fn new() -> Self {
        Self {
            root: None,
            released: false,
            #[cfg(target_arch = "x86_64")]
            audit: LeafAudit::new(256),
            #[cfg(target_arch = "aarch64")]
            audit: LeafAudit::new(512),
        }
    }

    /// The tree indices of `page`'s span, or None outside the 48-bit user range.
    fn path(page: u64) -> Option<[usize; 3]> {
        if page >> 48 != 0 {
            return None;
        }
        let index = |shift: u64| ((page >> shift) as usize) % LEAF_FANOUT;
        Some([index(39), index(30), index(21)])
    }

    fn chunk(&self, page: u64) -> Option<&LeafChunk> {
        let [root, gig, span] = Self::path(page)?;
        self.root.as_ref()?.slots[root].as_ref()?.slots[gig].as_ref()?.slots[span].as_deref()
    }

    fn chunk_mut(&mut self, page: u64) -> Option<&mut LeafChunk> {
        let [root, gig, span] = Self::path(page)?;
        self.root.as_mut()?.slots[root].as_mut()?.slots[gig].as_mut()?.slots[span].as_deref_mut()
    }

    /// The custody record of `page`, if it has one.
    fn search(&self, page: u64) -> Option<LeafRecord> {
        let chunk = self.chunk(page)?;
        let (word, bit) = LeafChunk::bit(page);
        if chunk.recorded[word] & bit == 0 {
            return None;
        }
        let mapping = if chunk.owned[word] & bit != 0 {
            LeafMapping::Owned
        } else {
            LeafMapping::External
        };
        Some(LeafRecord { page, mapping })
    }

    /// Make sure `page`'s span has a chunk, so that `insert` cannot fail.
    fn try_reserve_page(&mut self, page: u64) -> Result<(), &'static str> {
        let [root, gig, span] = Self::path(page).ok_or("User page outside leaf custody")?;
        leaf_slot(&mut self.root)?.child(root)?.child(gig)?.child(span)?;
        Ok(())
    }

    /// Record `record`'s page, which has no record, in the chunk
    /// `try_reserve_page` made sure of. Returns false if there is none.
    fn insert(&mut self, record: LeafRecord) -> bool {
        let Some(chunk) = self.chunk_mut(record.page) else {
            return false;
        };
        let (word, bit) = LeafChunk::bit(record.page);
        chunk.recorded[word] |= bit;
        if let LeafMapping::Owned = record.mapping {
            chunk.owned[word] |= bit;
        }
        true
    }

    /// Drop `page`'s record, returning it. Its chunk stays.
    fn remove(&mut self, page: u64) -> Option<LeafRecord> {
        let record = self.search(page)?;
        let chunk = self.chunk_mut(page)?;
        let (word, bit) = LeafChunk::bit(page);
        chunk.recorded[word] &= !bit;
        chunk.owned[word] &= !bit;
        Some(record)
    }

    fn clear(&mut self) {
        self.root = None;
    }

    /// Audit and free the record tree under the descriptor audit budget.
    fn clear_bounded(&mut self, budget: &mut u32) -> bool {
        if let Some(root) = self.root.as_deref_mut() {
            if !root.drain_bounded(budget) {
                return false;
            }
            self.root = None;
        }
        true
    }
}

struct OwnedTableFrames {
    leases: Vec<FrameLease>,
    disposition: Disposition,
}

impl OwnedTableFrames {
    fn new() -> Self {
        Self {
            leases: Vec::new(),
            disposition: Disposition::Undecided,
        }
    }

    /// Room to record one more table frame, made before that frame is taken
    /// so a refusal has no frame to give back.
    fn reserve(&mut self) -> Result<(), &'static str> {
        self.reserve_many(1)
    }

    /// Room to record `count` more table frames.
    fn reserve_many(&mut self, count: usize) -> Result<(), &'static str> {
        self.leases
            .try_reserve(count)
            .map_err(|_| "Out of memory for page-table custody")
    }

    /// Record a table frame in room `reserve` made.
    fn record(&mut self, lease: FrameLease) {
        debug_assert!(self.leases.len() < self.leases.capacity());
        self.leases.push(lease);
        crate::trace_count!(crate::tracing::providers::teardown::PT_TABLE_FRAMES_RECORDED);
    }
}

/// Custody-aware adapter for both the x86 mapper and ARM64 arch_stub mapper.
/// Both expose native descriptors through `descriptor_entry`; only frames in
/// this address space's allocation ledger can become reclaimable children.
struct ReclaimTables<'a>(&'a mut ProcessPageTable);

impl crate::memory::table_reclaim::TableOps for ReclaimTables<'_> {
    type Table = PhysAddr;
    type Frame = FrameLease;

    fn child_table(&self, table: PhysAddr, index: usize) -> Option<PhysAddr> {
        if table == self.0.level_4_frame.start_address() && !self.0.owned_root_slots.contains(index)
        {
            return None;
        }
        // SAFETY: the planner starts at our root and descends through owned
        // table descriptors under PROCESS_MANAGER, with fork copying excluded.
        let raw = (unsafe { descriptors(table) })[index].load(Ordering::Relaxed);
        let entry = descriptor_entry(raw);
        let flags = entry.flags();
        if !flags.contains(PageTableFlags::PRESENT) || flags.contains(PageTableFlags::HUGE_PAGE) {
            return None;
        }
        let child = entry.addr();
        self.0
            .tables
            .leases
            .iter()
            .any(|lease| lease.frame().start_address() == child)
            .then_some(child)
    }

    fn table_empty(&self, table: PhysAddr) -> bool {
        // SAFETY: child_table admitted this owned frame under the same lock.
        let entries = unsafe { descriptors(table) };
        // Eight entries, one cache line, for each branch.
        entries.chunks_exact(8).all(|line| {
            line.iter()
                .fold(0, |set, entry| set | entry.load(Ordering::Relaxed))
                == 0
        })
    }

    fn unlink(&mut self, parent: PhysAddr, index: usize) -> FrameLease {
        let child = self
            .child_table(parent, index)
            .expect("unowned reclaim table");
        let lease_index = self
            .0
            .tables
            .leases
            .iter()
            .position(|lease| lease.frame().start_address() == child)
            .expect("reclaim table lost its lease");
        // SAFETY: PROCESS_MANAGER excludes software walkers/mutators, and
        // assert_not_copying excludes the fork's outside-lock copy. Hardware
        // walkers are drained by flush before release consumes this lease.
        (unsafe { descriptors(parent) })[index].store(0, Ordering::Release);
        self.0.tables.leases.swap_remove(lease_index)
    }

    fn flush(&mut self) {
        crate::memory::tlb::flush_user_tables(self.0.level_4_frame.start_address().as_u64());
    }

    fn release(&mut self, frame: FrameLease) {
        match return_lease(frame) {
            ReturnOutcome::Returned => {
                crate::trace_count!(crate::tracing::providers::teardown::PT_TABLE_FRAMES_RETURNED);
            }
            ReturnOutcome::RefusedDoubleRelease
            | ReturnOutcome::RefusedStale
            | ReturnOutcome::RefusedNeverAllocated
            | ReturnOutcome::RefusedUntracked
            | ReturnOutcome::RefusedLiveLeaf => {}
        }
    }

    fn refuse_nonempty(&self) {
        crate::trace_count!(crate::tracing::providers::teardown::PT_RECLAIM_NONEMPTY);
    }
}

/// Where a fork last mapped a page in its child: the 2 MiB span and its
/// last-level table, and how many pages were stored there directly
/// (`ProcessPageTable::map_forked_page`).
#[derive(Default)]
pub(crate) struct ForkCursor {
    table: Option<(u64, PhysAddr)>,
    mapped: u64,
}

struct TableRecorder<'a>(&'a mut OwnedTableFrames);

unsafe impl FrameAllocator<Size4KiB> for TableRecorder<'_> {
    fn allocate_frame(&mut self) -> Option<PhysFrame> {
        // A refusal here is the mapper's frame-allocation failure, which its
        // caller already reports before the leaf is installed.
        self.0.reserve().ok()?;
        let lease = allocate_frame_leased()?;
        let frame = lease.frame();
        self.0.record(lease);
        Some(frame)
    }
}

#[derive(Clone, Copy)]
enum Disposition {
    Undecided,
    Retiring,
    Retired,
    Abandoned(AbandonReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RetireProgress {
    Complete,
    Budgeted,
}

pub(crate) const RETIRE_FRAME_BUDGET: u32 = 64;

/// Descriptor and custody-slot work has its own bound: absent entries must not
/// consume the budget reserved for releasing leaves and returning table frames.
/// A bounded call audits at most this many entries per remaining frame unit,
/// capped at the boot/exec budget. The production caller supplies sixteen frame
/// units, so its descriptor work is capped independently of receipt size.
const AUDIT_ENTRIES_PER_FRAME: u32 = 1024;

/// `table_prepare` over an address space's tree: tables are linked from
/// frames taken, with room to record them, before the build starts.
struct PrepareTables<'a> {
    table: &'a mut ProcessPageTable,
    frames: Vec<FrameLease>,
}

impl crate::memory::table_prepare::BuildOps for PrepareTables<'_> {
    type Table = PhysAddr;

    fn child(
        &self,
        table: PhysAddr,
        _level: u8,
        index: usize,
    ) -> crate::memory::table_prepare::Child<PhysAddr> {
        use crate::memory::table_prepare::Child;
        // SAFETY: the walk starts at this address space's root and descends
        // through its own table descriptors, under PROCESS_MANAGER, with the
        // fork's copy excluded (assert_not_copying).
        let raw = (unsafe { descriptors(table) })[index].load(Ordering::Relaxed);
        if raw == 0 {
            return Child::Absent;
        }
        // A populated root slot this address space did not make is the shared
        // kernel hierarchy (map_page's inherited-slot refusal).
        if table == self.table.level_4_frame.start_address()
            && !self.table.owned_root_slots.contains(index)
        {
            return Child::Blocked;
        }
        let entry = descriptor_entry(raw);
        let flags = entry.flags();
        if !flags.contains(PageTableFlags::PRESENT) || flags.contains(PageTableFlags::HUGE_PAGE) {
            return Child::Blocked;
        }
        Child::Table(entry.addr())
    }

    fn install(&mut self, parent: PhysAddr, _level: u8, index: usize) -> PhysAddr {
        let lease = self
            .frames
            .pop()
            .expect("table_prepare counted each table it builds");
        let frame = lease.frame();
        let phys_offset = crate::memory::physical_memory_offset();
        // SAFETY: the frame is ours and not yet linked; the direct map covers
        // it. A table of cleared entries is empty on both architectures.
        unsafe {
            core::ptr::write_bytes(
                (phys_offset + frame.start_address().as_u64()).as_mut_ptr::<u8>(),
                0,
                4096,
            );
        }
        #[cfg(target_arch = "aarch64")]
        // SAFETY: a barrier only.
        unsafe {
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        }
        let mut entry = PageTableEntry::new();
        #[cfg(target_arch = "aarch64")]
        entry.set_table(frame.start_address());
        #[cfg(target_arch = "x86_64")]
        entry.set_frame(
            frame,
            PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE,
        );
        // SAFETY: `child` read this entry as absent under the same exclusion.
        (unsafe { descriptors(parent) })[index].store(descriptor_value(entry), Ordering::Release);
        #[cfg(target_arch = "aarch64")]
        // SAFETY: a barrier only.
        unsafe {
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        }
        // prepare_user_range reserved this record.
        self.table.tables.record(lease);
        if parent == self.table.level_4_frame.start_address() {
            self.table.owned_root_slots.insert(index);
        }
        frame.start_address()
    }
}

/// Owns an address space until exec publishes it in a Process row.
/// Failure drops release leaves first, then tables and the root. This needs no
/// hardware-liveness proof because it was never installed in TTBR0_EL1 or CR3.
pub(crate) struct UnpublishedPageTable {
    page_table: Option<alloc::boxed::Box<ProcessPageTable>>,
    pid: u64,
}

impl UnpublishedPageTable {
    /// Take custody of `page_table` in a box of its own. If the heap refuses
    /// the box, the table is released here, as dropping its custody would
    /// release it, and the refusal is returned.
    pub(crate) fn new(mut page_table: ProcessPageTable, pid: u64) -> Result<Self, &'static str> {
        match alloc::boxed::Box::<ProcessPageTable>::try_new_uninit() {
            Ok(slot) => Ok(Self {
                page_table: Some(alloc::boxed::Box::write(slot, page_table)),
                pid,
            }),
            Err(_) => {
                page_table.release_mapped_leaves();
                let mut budget = u32::MAX;
                let _ = page_table.retire_bounded(pid, &mut budget);
                Err("Out of memory for the unpublished page table")
            }
        }
    }

    pub(crate) fn as_mut(&mut self) -> &mut ProcessPageTable {
        self.page_table.as_deref_mut().expect("unpublished table")
    }

    /// Take custody of a table that is already boxed, without unboxing and
    /// reallocating it. The process builders reach this shape: the table is
    /// boxed inside a partially-built Process when construction fails.
    pub(crate) fn from_box(page_table: alloc::boxed::Box<ProcessPageTable>, pid: u64) -> Self {
        Self {
            page_table: Some(page_table),
            pid,
        }
    }

    pub(crate) fn publish(mut self) -> alloc::boxed::Box<ProcessPageTable> {
        self.page_table.take().expect("unpublished table")
    }
}

impl core::ops::Deref for UnpublishedPageTable {
    type Target = ProcessPageTable;

    fn deref(&self) -> &Self::Target {
        self.page_table.as_deref().expect("unpublished table")
    }
}

impl core::ops::DerefMut for UnpublishedPageTable {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut()
    }
}

impl Drop for UnpublishedPageTable {
    fn drop(&mut self) {
        if let Some(page_table) = self.page_table.as_deref_mut() {
            page_table.release_mapped_leaves();
            let mut budget = u32::MAX;
            let _ = page_table.retire_bounded(self.pid, &mut budget);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum AbandonReason {
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    NoProofPipeline,
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    NoArchPipeline,
    /// The disposition gate's fixture. An exit whose leaves `terminate`
    /// released retires its tables through a receipt
    /// (`process_task::defer_remaining_tables`) instead.
    #[cfg(feature = "boot_tests")]
    AlreadyTerminated,
}

/// The mutators start with `assert_not_copying`, and the software readers
/// with `await_copy`: `fork_copy::CopyChecked`'s own bodies, which the host
/// checks drive. The copy holds this table's page-table lock, which the other
/// callers hold too, so a mutator reaching a copy is the copying CPU changing
/// its own parent or a path without the lock, not a race to lose quietly, and
/// a reader waits only on a path without the lock. A claim that is only
/// waiting for the locks neither refuses nor waits
/// (docs/plans/fork-claim-20261208.md). A holder of the mapping lock reads
/// with `leaf_under_mapping_lock` and `next_mapped_page_under_mapping_lock`,
/// which skip the wait: the copy holds that lock exclusive, so such a holder
/// does not find one.
impl CopyChecked for ProcessPageTable {
    fn copy_root(&self) -> u64 {
        self.level_4_frame.start_address().as_u64()
    }
}

impl ProcessPageTable {
    /// Frames owned by this address space's page tables, including its root.
    pub fn table_frames(&self) -> usize {
        1 + self.tables.leases.len()
    }

    /// Give a table `new` just built its initial mappings (the clock page,
    /// #3642). `new` has not yet handed the table out, so if `map` fails it is
    /// retired here, its root and any table `map` took returned, rather
    /// than dropped Undecided with them kept (#3652 review, Major 4).
    fn map_initial(
        mut page_table: Self,
        map: impl FnOnce(&mut Self) -> Result<(), &'static str>,
    ) -> Result<Self, &'static str> {
        if let Err(error) = map(&mut page_table) {
            page_table.release_mapped_leaves();
            let mut budget = u32::MAX;
            // No process owns the table yet; the per-PID boot counts skip pid 0.
            let _ = page_table.retire_bounded(0, &mut budget);
            return Err(error);
        }
        Ok(page_table)
    }

    /// Create a new page table for a process (ARM64 version)
    ///
    /// On ARM64, this is much simpler than x86_64 because:
    /// - TTBR1_EL1 handles all kernel mappings automatically
    /// Create a new page table for ARM64 process
    ///
    /// IMPORTANT: The kernel is mapped in the higher half via TTBR1.
    /// TTBR0 is reserved for userspace mappings only, so new process page tables
    /// must start empty and allow the mapper to create L0 entries on demand.
    #[cfg(target_arch = "aarch64")]
    pub fn new() -> Result<Self, &'static str> {
        log::debug!("ProcessPageTable::new() [ARM64] - Creating userspace page table");

        // Room for the root in the ASID registry, reserved before the root is
        // allocated so a failure has no frame to give back.
        crate::arch_impl::aarch64::ttbr0::reserve_address_space()?;

        // Allocate a frame for the L0 page table (TTBR0)
        let root_lease = match allocate_frame_leased() {
            Some(lease) => {
                log::debug!(
                    "ARM64: Allocated L0 frame for TTBR0: {:#x}",
                    lease.frame().start_address().as_u64()
                );
                lease
            }
            None => {
                log::error!("ARM64: Frame allocator returned None - out of memory?");
                return Err("Failed to allocate frame for page table");
            }
        };
        let l0_frame = root_lease.frame();

        // The root's address space gets its own ASID when it is first
        // installed; the registry entry is what it is bound through.
        crate::arch_impl::aarch64::ttbr0::register_address_space(l0_frame.start_address().as_u64());

        // Get physical memory offset
        let phys_offset = crate::memory::physical_memory_offset();

        // Initialize a fresh TTBR0 L0 table for userspace mappings.
        let l0_table = unsafe {
            let virt = phys_offset + l0_frame.start_address().as_u64();
            &mut *(virt.as_mut_ptr() as *mut PageTable)
        };

        // First, zero out all entries
        for i in 0..512 {
            l0_table[i].set_unused();
        }

        // NOTE: Do not copy boot TTBR0 entries (kernel/device mappings).
        // Userspace mappings may reside in high TTBR0 regions (e.g. L0[511]),
        // and we want the mapper to allocate those tables as needed.

        // Create mapper for the new page table
        let mapper = unsafe {
            let l0_table_ptr = {
                let virt = phys_offset + l0_frame.start_address().as_u64();
                &mut *(virt.as_mut_ptr() as *mut PageTable)
            };
            OffsetPageTable::new(l0_table_ptr, phys_offset)
        };

        crate::trace_count!(crate::tracing::providers::teardown::PT_ROOTS_BUILT);
        let page_table = ProcessPageTable {
            level_4_frame: l0_frame,
            mapper,
            root_lease,
            tables: OwnedTableFrames::new(),
            owned_root_slots: RootSlotOwnership::new(),
            leaves: OwnedLeafFrames::new(),
            space: next_address_space(),
            cow_copies: 0,
            resident: Default::default(),
            swapped: super::swap::shadow::Shadow::new(),
            retired_vmas: super::vma_index::VmaIndex::new(),
        };

        let page_table = Self::map_initial(page_table, crate::time::user_clock::map)?;
        log::debug!("ARM64: ProcessPageTable created successfully");
        Ok(page_table)
    }

    /// Create a new page table for a process (x86_64 version)
    ///
    /// The kernel half is inherited from the master root.
    #[cfg(target_arch = "x86_64")]
    pub fn new() -> Result<Self, &'static str> {
        // NOTE: Removed serial_println here to avoid potential stack issues

        // Check stack pointer before allocating
        let rsp: u64;
        unsafe {
            core::arch::asm!("mov {}, rsp", out(reg) rsp);
        }
        log::debug!("ProcessPageTable::new() - Current RSP: {:#x}", rsp);

        // Check if we're running low on stack
        // Kernel stacks typically start around 0x180000xxxxx and grow down
        // If we're below 0x180000010000, we might be in trouble
        if rsp < 0x180000010000 {
            log::error!("WARNING: Low stack detected! RSP={:#x}", rsp);
            log::error!("This might cause a stack overflow!");
        }

        // Room for the PDPT's custody record and the master root are found
        // before the root frame is taken, so neither refusal has a frame to
        // give back. A `FrameLease` is a plain token: a lease dropped on an
        // error return would leave its frame claimed.
        let mut tables = OwnedTableFrames::new();
        tables.reserve()?;
        let master_frame = crate::memory::kernel_page_table::master_kernel_pml4()
            .ok_or("Master kernel PML4 not initialized")?;

        // Allocate a frame for the new level 4 page table
        log::debug!("ProcessPageTable::new() - About to allocate L4 frame");

        // Try to allocate with error handling
        let root_lease = match allocate_frame_leased() {
            Some(lease) => {
                let frame_addr = lease.frame().start_address().as_u64();
                log::debug!("Successfully allocated frame: {:#x}", frame_addr);

                // Check for problematic frames
                if frame_addr == 0x611000 {
                    log::error!(
                        "WARNING: Allocated frame 0x611000 which is already in use by a process!"
                    );
                }

                lease
            }
            None => {
                log::error!("Frame allocator returned None - out of memory?");
                return Err("Failed to allocate frame for page table");
            }
        };
        let level_4_frame = root_lease.frame();
        let mut owned_root_slots = RootSlotOwnership::new();

        log::debug!(
            "Allocated L4 frame: {:#x}",
            level_4_frame.start_address().as_u64()
        );
        // Get physical memory offset
        let phys_offset = crate::memory::physical_memory_offset();

        // Map the new page table frame
        let level_4_table = unsafe {
            log::debug!("Physical memory offset: {:#x}", phys_offset.as_u64());
            let virt = phys_offset + level_4_frame.start_address().as_u64();
            log::debug!("New L4 table virtual address: {:#x}", virt.as_u64());
            log::debug!(
                "About to create mutable reference to page table at {:#x}",
                virt.as_u64()
            );

            // Test if we can read the memory first
            let test_ptr = virt.as_ptr::<u8>();
            log::debug!("Testing read access at {:p}", test_ptr);
            let _test_byte = core::ptr::read_volatile(test_ptr);
            log::debug!("Read test successful");

            let table_ptr = virt.as_mut_ptr() as *mut PageTable;
            log::debug!("Page table pointer: {:p}", table_ptr);
            &mut *table_ptr
        };

        log::debug!("About to clear the new page table");
        // CRITICAL: Properly clear the new page table
        // Do NOT use zero() as it sets entries to PRESENT | WRITABLE with addr=0x0!
        // We need to set all entries to actually be empty (0x0)
        for i in 0..512 {
            level_4_table[i].set_unused();
        }
        log::debug!("Successfully cleared new page table (all entries set to unused)");

        // SAFETY: boot published the permanent master root, which is reachable
        // through the direct map. The new root has not been published.
        unsafe {
            let master_virt = phys_offset + master_frame.start_address().as_u64();
            let master = &*master_virt.as_ptr::<PageTable>();
            crate::memory::kernel_page_table::inherit_master_slots(master, level_4_table);

            let Some(user_pdpt_lease) = allocate_frame_leased() else {
                let _ = return_lease(root_lease);
                return Err("Failed to allocate PDPT for PML4[0]");
            };
            let user_pdpt_frame = user_pdpt_lease.frame();
            tables.record(user_pdpt_lease);

            let user_pdpt_virt = phys_offset + user_pdpt_frame.start_address().as_u64();
            (*user_pdpt_virt.as_mut_ptr::<PageTable>()).zero();
            level_4_table[0].set_frame(
                user_pdpt_frame,
                PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE,
            );
            owned_root_slots.insert(0);
        }

        // Create mapper for the new page table
        // We need to get a fresh pointer to the level_4_table to avoid borrow conflicts
        let mapper = unsafe {
            let level_4_table_ptr = {
                let virt = phys_offset + level_4_frame.start_address().as_u64();
                &mut *(virt.as_mut_ptr() as *mut PageTable)
            };

            log::debug!(
                "Creating OffsetPageTable with L4 frame {:#x} and phys_offset {:#x}",
                level_4_frame.start_address().as_u64(),
                phys_offset.as_u64()
            );
            OffsetPageTable::new(level_4_table_ptr, phys_offset)
        };

        crate::trace_count!(crate::tracing::providers::teardown::PT_ROOTS_BUILT);
        let new_page_table = ProcessPageTable {
            level_4_frame,
            mapper,
            root_lease,
            tables,
            owned_root_slots,
            leaves: OwnedLeafFrames::new(),
            space: next_address_space(),
            cow_copies: 0,
            resident: Default::default(),
            swapped: super::swap::shadow::Shadow::new(),
            retired_vmas: super::vma_index::VmaIndex::new(),
            #[cfg(target_arch = "x86_64")]
            space_shared: true,
        };

        let new_page_table = Self::map_initial(new_page_table, crate::time::user_clock::map)?;
        log::debug!("ProcessPageTable created with global kernel page tables");

        Ok(new_page_table)
    }

    /// Transfer bindings without allocation when exec or exit supersedes the root.
    pub(crate) fn retain_file_vmas(&mut self, vmas: &mut super::vma_index::VmaIndex) {
        self.assert_not_copying();
        assert!(self.retired_vmas.is_empty());
        // User mappings end at exit/exec, before wait4 can observe completion.
        // Retired PTEs retain their own frame references through the grace
        // period, but must not keep System V attachment tokens alive.
        vmas.detach_all_shm();
        self.retired_vmas = core::mem::take(vmas);
    }

    /// A committed exec cannot return to the superseded image. Installed
    /// leaves retain their own frame references until root reclamation, so
    /// release its file bindings without retaining inode or writer custody.
    pub(crate) fn release_exec_file_vmas(&mut self) {
        self.assert_not_copying();
        self.retired_vmas.clear();
    }

    /// Get the physical frame of the level 4 page table
    pub fn level_4_frame(&self) -> PhysFrame {
        self.level_4_frame
    }

    /// x86_64: record, as the last row leaves the space (`retire_tables`),
    /// whether another row ever ran on it (`AddressSpaceCore::ever_shared`).
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn note_space_shared(&mut self, shared: bool) {
        self.space_shared = shared;
    }

    /// x86_64: whether a row other than the one that retired this table ran
    /// on it. Only then can a CPU other than that row's be dispatching a
    /// thread onto this root (`process_task::own_root_proof`).
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn space_was_shared(&self) -> bool {
        self.space_shared
    }

    /// Identity of this address space. Unlike the root frame or the owning
    /// PID, it is never reused by a later table.
    pub(crate) fn address_space(&self) -> u64 {
        self.space
    }

    /// The pages copy-on-write faults copied into this address space since it
    /// was built (`/proc/<pid>/status` `CowCopies:`). A copy holds its frame
    /// while the space maps it, so a reader measuring frames can count the
    /// copies its own processes took apart from frames anything else kept.
    pub(crate) fn cow_copies(&self) -> u64 {
        self.cow_copies
    }

    /// Count one page a copy-on-write fault copied into this space. The fault
    /// holds the page-table lock, as the snapshot that reads the count does.
    pub(crate) fn note_cow_copy(&mut self) {
        self.cow_copies += 1;
    }

    #[cfg(feature = "boot_tests")]
    pub(crate) fn recorded_table_frames_for_gate(&self) -> usize {
        self.tables.leases.len()
    }

    fn root_slot_populated(&self, page_addr: u64) -> bool {
        let phys_offset = crate::memory::physical_memory_offset();
        let slot = ((page_addr >> 39) & 0x1ff) as usize;
        unsafe {
            let root_virt = phys_offset + self.level_4_frame.start_address().as_u64();
            let root = &*(root_virt.as_ptr() as *const PageTable);
            !root[slot].is_unused()
        }
    }

    fn root_slot_custody(&self, page_addr: u64) -> RootSlotCustody {
        let slot = ((page_addr >> 39) & 0x1ff) as usize;
        if !self.root_slot_populated(page_addr) {
            RootSlotCustody::Vacant
        } else if self.owned_root_slots.contains(slot) {
            RootSlotCustody::Owned
        } else {
            RootSlotCustody::Inherited
        }
    }

    #[cfg(feature = "boot_tests")]
    fn gate_sentinel_cost(&self, address: u64) -> Option<usize> {
        match self.root_slot_custody(address) {
            RootSlotCustody::Inherited => return None,
            RootSlotCustody::Vacant => return Some(3),
            RootSlotCustody::Owned => {}
        }

        let phys_offset = crate::memory::physical_memory_offset();
        unsafe {
            let root_virt = phys_offset + self.level_4_frame.start_address().as_u64();
            let root = &*(root_virt.as_ptr() as *const PageTable);
            let root_entry = &root[((address >> 39) & 0x1ff) as usize];
            if root_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                return None;
            }

            let pdpt_virt = phys_offset + root_entry.addr().as_u64();
            let pdpt = &*(pdpt_virt.as_ptr() as *const PageTable);
            let pdpt_entry = &pdpt[((address >> 30) & 0x1ff) as usize];
            if pdpt_entry.is_unused() {
                return Some(2);
            }
            if pdpt_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                return None;
            }

            let pd_virt = phys_offset + pdpt_entry.addr().as_u64();
            let pd = &*(pd_virt.as_ptr() as *const PageTable);
            let pd_entry = &pd[((address >> 21) & 0x1ff) as usize];
            if pd_entry.is_unused() {
                return Some(1);
            }
            if pd_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                return None;
            }

            let pt_virt = phys_offset + pd_entry.addr().as_u64();
            let pt = &*(pt_virt.as_ptr() as *const PageTable);
            let pt_entry = &pt[((address >> 12) & 0x1ff) as usize];
            pt_entry.is_unused().then_some(0)
        }
    }

    #[cfg(feature = "boot_tests")]
    pub(crate) fn gate_sentinels(&self, count: usize) -> Option<alloc::vec::Vec<GateSentinel>> {
        #[cfg(target_arch = "x86_64")]
        let root_slots = 0..256usize;
        #[cfg(not(target_arch = "x86_64"))]
        let root_slots = 0..512usize;

        self.await_copy();
        let mut sentinels = alloc::vec::Vec::new();
        for slot in root_slots {
            let address = ((slot as u64) << 39) | GATE_SENTINEL_PAGE_OFFSET;
            if let Some(table_frames) = self.gate_sentinel_cost(address) {
                sentinels.push(GateSentinel {
                    address,
                    table_frames,
                });
                if sentinels.len() == count {
                    break;
                }
            }
        }
        (sentinels.len() == count).then_some(sentinels)
    }

    #[cfg(feature = "boot_tests")]
    pub(crate) fn gate_page_is_unmapped(&self, page: Page<Size4KiB>) -> bool {
        self.await_copy();
        self.mapper.translate_page(page).is_err()
    }

    #[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
    pub(crate) fn gate_inherited_slot_address(&self) -> Option<u64> {
        (0..256usize)
            .find(|slot| {
                let address = ((*slot as u64) << 39) | GATE_SENTINEL_PAGE_OFFSET;
                self.root_slot_custody(address) == RootSlotCustody::Inherited
            })
            .map(|slot| ((slot as u64) << 39) | GATE_SENTINEL_PAGE_OFFSET)
    }

    /// Walk all mapped user pages in this page table
    ///
    /// This walks the entire page table hierarchy (L4 -> L3 -> L2 -> L1) and calls
    /// the callback for each mapped page with (VirtAddr, PhysAddr, PageTableFlags).
    ///
    /// Only userspace pages (addresses < 0x8000_0000_0000_0000) are visited.
    /// Returns the count of pages visited.
    pub fn walk_mapped_pages<F>(&self, callback: F) -> Result<usize, &'static str>
    where
        F: FnMut(VirtAddr, PhysAddr, PageTableFlags),
    {
        Ok(self.walk_pages(false, callback))
    }

    /// Visit leaves only under root slots owned by this address space.
    pub(crate) fn walk_owned_mapped_pages(
        &self,
        callback: impl FnMut(VirtAddr, PhysAddr, PageTableFlags),
    ) {
        self.walk_pages(true, callback);
    }

    fn walk_pages(
        &self,
        owned_only: bool,
        mut callback: impl FnMut(VirtAddr, PhysAddr, PageTableFlags),
    ) -> usize {
        self.await_copy();
        let phys_offset = crate::memory::physical_memory_offset();
        let mut page_count = 0;

        unsafe {
            // Get the L4 table
            let l4_virt = phys_offset + self.level_4_frame.start_address().as_u64();
            let l4_table = &*(l4_virt.as_ptr() as *const PageTable);

            // Walk userspace L4 entries (x86_64: 0-255; ARM64 TTBR0 uses 0-511)
            #[cfg(target_arch = "x86_64")]
            let l4_range = 0..256u64;
            #[cfg(target_arch = "aarch64")]
            let l4_range = 0..512u64;
            for l4_idx in l4_range {
                if owned_only && !self.owned_root_slots.contains(l4_idx as usize) {
                    continue;
                }
                let l4_entry = &l4_table[l4_idx as usize];
                if l4_entry.is_unused() || !l4_entry.flags().contains(PageTableFlags::PRESENT) {
                    continue;
                }

                // Get L3 table
                let l3_phys = l4_entry.addr();
                let l3_virt = phys_offset + l3_phys.as_u64();
                let l3_table = &*(l3_virt.as_ptr() as *const PageTable);

                for l3_idx in 0..512u64 {
                    let l3_entry = &l3_table[l3_idx as usize];
                    if l3_entry.is_unused() || !l3_entry.flags().contains(PageTableFlags::PRESENT) {
                        continue;
                    }

                    // Check for 1GB huge page
                    if l3_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                        // 1GB huge page - calculate virtual address
                        let virt_addr = VirtAddr::new((l4_idx << 39) | (l3_idx << 30));
                        let phys_addr = l3_entry.addr();
                        callback(virt_addr, phys_addr, l3_entry.flags());
                        page_count += 1;
                        continue;
                    }

                    // Get L2 table
                    let l2_phys = l3_entry.addr();
                    let l2_virt = phys_offset + l2_phys.as_u64();
                    let l2_table = &*(l2_virt.as_ptr() as *const PageTable);

                    for l2_idx in 0..512u64 {
                        let l2_entry = &l2_table[l2_idx as usize];
                        if l2_entry.is_unused()
                            || !l2_entry.flags().contains(PageTableFlags::PRESENT)
                        {
                            continue;
                        }

                        // Check for 2MB huge page
                        if l2_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                            // 2MB huge page - calculate virtual address
                            let virt_addr =
                                VirtAddr::new((l4_idx << 39) | (l3_idx << 30) | (l2_idx << 21));
                            let phys_addr = l2_entry.addr();
                            callback(virt_addr, phys_addr, l2_entry.flags());
                            page_count += 1;
                            continue;
                        }

                        // Get L1 table
                        let l1_phys = l2_entry.addr();
                        let l1_virt = phys_offset + l1_phys.as_u64();
                        let l1_table = &*(l1_virt.as_ptr() as *const PageTable);

                        for l1_idx in 0..512u64 {
                            let l1_entry = &l1_table[l1_idx as usize];
                            if l1_entry.is_unused()
                                || !l1_entry.flags().contains(PageTableFlags::PRESENT)
                            {
                                continue;
                            }

                            // 4KB page - calculate virtual address
                            let virt_addr = VirtAddr::new(
                                (l4_idx << 39) | (l3_idx << 30) | (l2_idx << 21) | (l1_idx << 12),
                            );
                            let phys_addr = l1_entry.addr();
                            callback(virt_addr, phys_addr, l1_entry.flags());
                            page_count += 1;
                        }
                    }
                }
            }
        }

        page_count
    }

    /// Visit every user page this table maps, in address order, and let `f`
    /// lower its permissions in place. `f` gets the page's address, frame and
    /// flags and returns the flags the page keeps in this table, `None` to
    /// leave it as it is.
    ///
    /// A fork shares its parent's pages with this while it holds the parent's
    /// mapping lock exclusive and its page-table lock, marked copying
    /// (`memory::fork_copy`), instead of PROCESS_MANAGER, so other CPUs may be
    /// translating through the table. Each descriptor is read and changed in
    /// one access (`descriptors`) and keeps its frame: a hardware walker sees
    /// the page before or after, not unmapped, and a software reader waits
    /// for the page-table lock. Neither the tables nor their custody
    /// records change, which is why this takes `&self`. Each lowered
    /// page's translations are flushed from each CPU, once, before this
    /// returns, whether it returns an error or not.
    pub(crate) fn share_user_leaves<F>(&self, mut f: F) -> Result<(), &'static str>
    where
        F: FnMut(VirtAddr, PhysAddr, PageTableFlags) -> Result<Option<PageTableFlags>, &'static str>,
    {
        let present =
            |entry: &PageTableEntry| !entry.is_unused() && entry.flags().contains(PageTableFlags::PRESENT);
        let mut result = Ok(());
        let mut lowered = false;

        #[cfg(target_arch = "x86_64")]
        let l4_range = 0..256u64;
        #[cfg(target_arch = "aarch64")]
        let l4_range = 0..512u64;
        // SAFETY: each table reached is a page-table page of this address
        // space, found from its root through present table entries, and the
        // physical-memory window maps it. Each descriptor is read and stored
        // in one access (`descriptors`): the copy's locks keep other
        // writers out and software readers waiting, and a hardware walker
        // reads each descriptor whole.
        'walk: for l4_idx in l4_range {
            let l4 = unsafe { descriptors(self.level_4_frame.start_address()) };
            let l4_entry = descriptor_entry(l4[l4_idx as usize].load(Ordering::Relaxed));
            if !present(&l4_entry) {
                continue;
            }
            let l3 = unsafe { descriptors(l4_entry.addr()) };
            for l3_idx in 0..512u64 {
                let l3_entry = descriptor_entry(l3[l3_idx as usize].load(Ordering::Relaxed));
                if !present(&l3_entry) {
                    continue;
                }
                if l3_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                    let virt = VirtAddr::new((l4_idx << 39) | (l3_idx << 30));
                    if let Err(error) = Self::keep_huge(&mut f, virt, l3_entry.addr(), l3_entry.flags()) {
                        result = Err(error);
                        break 'walk;
                    }
                    continue;
                }
                let l2 = unsafe { descriptors(l3_entry.addr()) };
                for l2_idx in 0..512u64 {
                    let l2_entry = descriptor_entry(l2[l2_idx as usize].load(Ordering::Relaxed));
                    if !present(&l2_entry) {
                        continue;
                    }
                    if l2_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                        let virt = VirtAddr::new((l4_idx << 39) | (l3_idx << 30) | (l2_idx << 21));
                        if let Err(error) = Self::keep_huge(&mut f, virt, l2_entry.addr(), l2_entry.flags()) {
                            result = Err(error);
                            break 'walk;
                        }
                        continue;
                    }
                    let l1 = unsafe { descriptors(l2_entry.addr()) };
                    for l1_idx in 0..512u64 {
                        let descriptor = &l1[l1_idx as usize];
                        let mut entry = descriptor_entry(descriptor.load(Ordering::Relaxed));
                        if !present(&entry) {
                            continue;
                        }
                        let virt = VirtAddr::new(
                            (l4_idx << 39) | (l3_idx << 30) | (l2_idx << 21) | (l1_idx << 12),
                        );
                        let flags = match f(virt, entry.addr(), entry.flags()) {
                            Ok(Some(flags)) => flags,
                            Ok(None) => continue,
                            Err(error) => {
                                result = Err(error);
                                break 'walk;
                            }
                        };
                        if self.root_slot_custody(virt.as_u64()) == RootSlotCustody::Inherited {
                            crate::trace_count!(
                                crate::tracing::providers::teardown::PT_ROOT_SLOT_REFUSED
                            );
                            result = Err("Cannot update flags in an inherited root page-table slot");
                            break 'walk;
                        }
                        entry.set_addr(entry.addr(), flags);
                        descriptor.store(descriptor_value(entry), Ordering::Relaxed);
                        lowered = true;
                    }
                }
            }
        }

        // A CPU may go on writing through a translation it cached before the
        // descriptor changed, until that translation is invalidated (Intel
        // SDM volume 3, 4.10.4; Arm ARM, TLB maintenance requirements). A
        // sibling thread's store would then reach a frame the child already
        // shares. One flush of the whole space covers every page lowered, so
        // its cost does not grow with the parent, and it comes after an error
        // too, because the pages lowered before the error stay lowered.
        if lowered {
            crate::memory::tlb::flush_user_all(self.level_4_frame.start_address().as_u64());
        }
        result
    }

    /// `share_user_leaves` for a block mapping, which it shares as it is: one
    /// whose permissions would have to change is refused.
    fn keep_huge<F>(
        f: &mut F,
        virt: VirtAddr,
        frame: PhysAddr,
        flags: PageTableFlags,
    ) -> Result<(), &'static str>
    where
        F: FnMut(VirtAddr, PhysAddr, PageTableFlags) -> Result<Option<PageTableFlags>, &'static str>,
    {
        match f(virt, frame, flags)? {
            None => Ok(()),
            Some(_) => Err("Cannot share a block mapping copy-on-write"),
        }
    }

    /// Make the page tables and leaf-custody chunks the user pages of
    /// `[start, end)` need, so mapping them has no step that can fail for want
    /// of memory. The table frames, and room to record them, are taken before
    /// the first table is linked, so after a refusal the tree is as it was.
    /// Chunks made before a refusal stay, empty, as chunks do until teardown.
    pub(crate) fn prepare_user_range(&mut self, start: u64, end: u64) -> Result<(), &'static str> {
        use crate::memory::table_prepare;
        self.assert_not_copying();
        if start >= end || end > USER_STACK_REGION_END {
            return Err("User range outside the user address space");
        }
        let root = self.level_4_frame.start_address();
        let needed = table_prepare::missing(
            &PrepareTables { table: self, frames: Vec::new() },
            root,
            start..end,
        )
        .map_err(|_| "Cannot map under a block mapping or an inherited root slot")?;
        self.tables.reserve_many(needed)?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(needed)
            .map_err(|_| "Out of memory for page-table frames")?;
        let give_back = |frames: Vec<FrameLease>| {
            for lease in frames {
                let _ = return_lease(lease);
            }
        };
        for _ in 0..needed {
            let Some(lease) = allocate_frame_leased() else {
                give_back(frames);
                return Err("Frame allocator out of memory");
            };
            // Room was reserved above.
            frames.push(lease);
        }
        let mut span = start;
        while span < end {
            if let Err(error) = self.leaves.try_reserve_page(span) {
                give_back(frames);
                return Err(error);
            }
            span = (span | (LEAF_CHUNK_PAGES * 4096 - 1)) + 1;
        }
        let mut ops = PrepareTables { table: self, frames };
        table_prepare::build(&mut ops, root, start..end);
        give_back(ops.frames);
        Ok(())
    }

    /// Whether the user page at `page` has all that `prepare_user_range` makes
    /// for it, so that `map_page` allocates nothing.
    pub(crate) fn page_prepared(&mut self, page: u64) -> bool {
        use crate::memory::table_prepare;
        let root = self.level_4_frame.start_address();
        self.leaves.chunk(page).is_some()
            && table_prepare::missing(&PrepareTables { table: self, frames: Vec::new() }, root, page..page + 4096)
                .is_ok_and(|needed| needed == 0)
    }

    /// Map a page in this process's address space
    pub fn map_page(
        &mut self,
        page: Page<Size4KiB>,
        frame: PhysFrame<Size4KiB>,
        flags: PageTableFlags,
    ) -> Result<(), &'static str> {
        self.map_page_as(page, frame, flags, flags.contains(PageTableFlags::USER_ACCESSIBLE))
    }

    /// `map_page`, for a page that is the process's (`user_mapping`) even when
    /// `flags` give the process no access to it, as PROT_NONE does.
    pub(crate) fn map_page_as(
        &mut self,
        page: Page<Size4KiB>,
        frame: PhysFrame<Size4KiB>,
        flags: PageTableFlags,
        user_mapping: bool,
    ) -> Result<(), &'static str> {
        self.assert_not_copying();
        log::trace!(
            "ProcessPageTable::map_page called for page {:#x}",
            page.start_address().as_u64()
        );
        unsafe {
            log::trace!("About to call mapper.map_to...");

            // CRITICAL WORKAROUND: The OffsetPageTable might be failing during child
            // page table operations. Let's add extra validation.

            // First, ensure we're not trying to map kernel/non-canonical addresses as user pages.
            // Use the arch-specific canonical boundary instead of an x86_64 constant.
            let page_addr = page.start_address().as_u64();
            if page_addr >= USER_STACK_REGION_END && user_mapping {
                log::error!(
                    "Attempting to map kernel address {:#x} as user-accessible!",
                    page_addr
                );
                return Err("Cannot map kernel addresses as user-accessible");
            }
            // An inherited root slot points into the shared master-kernel
            // hierarchy. Writing through it could expose a kernel page as
            // user-accessible or record shared table frames as this process's
            // custody for retirement to free.
            let root_custody = self.root_slot_custody(page_addr);
            if root_custody == RootSlotCustody::Inherited {
                crate::trace_count!(
                    crate::tracing::providers::teardown::PT_ROOT_SLOT_REFUSED
                );
                log::error!(
                    "Refusing to map {:#x}: root slot {} was inherited, not allocated by this address space",
                    page_addr,
                    (page_addr >> 39) & 0x1ff
                );
                return Err("Cannot map into an inherited root page-table slot");
            }

            // CRITICAL FIX: Check if page is already mapped before attempting to map
            // This handles the case where L3 tables are shared between processes
            if let Ok(existing_frame) = self.mapper.translate_page(page) {
                if existing_frame == frame {
                    if user_mapping {
                        let Some(_) = self.leaves.search(page_addr) else {
                            crate::trace_count!(
                                crate::tracing::providers::teardown::LEAF_CUSTODY_REFUSED
                            );
                            return Err("Mapped user page has no leaf custody record");
                        };
                    }
                    // Page is already mapped to the correct frame, skip
                    log::trace!(
                        "Page {:#x} already mapped to frame {:#x}, skipping",
                        page.start_address().as_u64(),
                        frame.start_address().as_u64()
                    );
                    return Ok(());
                } else {
                    // Page is mapped to a different frame, this is an error
                    log::error!(
                        "Page {:#x} already mapped to different frame {:#x} (wanted {:#x})",
                        page.start_address().as_u64(),
                        existing_frame.start_address().as_u64(),
                        frame.start_address().as_u64()
                    );
                    return Err("Page already mapped to different frame");
                }
            }

            // The tables the page needs are made first, from frames taken
            // before any is linked, so the mapper below only walks them and a
            // refusal leaves the tree as it was.
            if user_mapping {
                crate::memory::anon_map::stage::mark(crate::memory::anon_map::stage::INSTALL);
                self.prepare_user_range(page_addr, page_addr + 4096)?;
                crate::memory::anon_map::stage::mark(crate::memory::anon_map::stage::TABLE);
            }

            let leaf_insert = if user_mapping {
                if self.leaves.search(page_addr).is_some() {
                    crate::trace_count!(
                        crate::tracing::providers::teardown::LEAF_CUSTODY_REFUSED
                    );
                    return Err("Leaf custody record exists without a mapped descriptor");
                }
                self.leaves.try_reserve_page(page_addr)?;
                let mapping = match acquire_leaf_mapping(frame) {
                    Ok(LeafMappingClass::Owned) => LeafMapping::Owned,
                    Ok(LeafMappingClass::External) => LeafMapping::External,
                    Err(error) => return Err(error),
                };
                let recorded = self.leaves.insert(LeafRecord {
                    page: page_addr,
                    mapping,
                });
                debug_assert!(recorded, "leaf custody chunk reserved above");
                Some(mapping)
            } else {
                None
            };

            // Page is not mapped, proceed with mapping
            // CRITICAL FIX: Use map_to_with_table_flags to ensure USER_ACCESSIBLE
            // is set on intermediate page tables (PML4, PDPT, PD) not just the final PT entry
            let table_flags = if user_mapping {
                // For user pages, intermediate tables need USER_ACCESSIBLE too
                PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE
            } else {
                // For kernel pages, intermediate tables don't need USER_ACCESSIBLE
                PageTableFlags::PRESENT | PageTableFlags::WRITABLE
            };

            let map_result = {
                let Self { mapper, tables, .. } = self;
                mapper.map_to_with_table_flags(
                    page,
                    frame,
                    flags,
                    table_flags,
                    &mut TableRecorder(tables),
                )
            };
            // The only allocator that can populate a vacant root slot in this
            // table is the TableRecorder above, so the new sub-hierarchy is this
            // address space's custody. Claim it before inspecting the result: a
            // partially built hierarchy is ours too.
            if root_custody == RootSlotCustody::Vacant && self.root_slot_populated(page_addr) {
                self.owned_root_slots.insert(((page_addr >> 39) & 0x1ff) as usize);
            }
            match map_result {
                Ok(flush) => {
                    // Store the flush handle but don't execute it
                    // In the future, we could collect these and batch flush if needed
                    let _ = flush; // Explicitly ignore the flush

                    if leaf_insert.is_some() {
                        self.resident.add(crate::time::get_monotonic_time());
                        self.leaves.released = false;
                        crate::trace_count!(
                            crate::tracing::providers::teardown::LEAF_MAPPINGS_RECORDED
                        );
                    }

                    log::trace!("mapper.map_to succeeded, TLB flush deferred");
                    Ok(())
                }
                Err(e) => {
                    if let Some(mapping) = leaf_insert {
                        self.leaves.remove(page_addr);
                        if let LeafMapping::Owned = mapping {
                            let _ = crate::memory::frame_metadata::frame_decref(frame);
                        }
                    }
                    // Enhanced error logging to understand map_to failures
                    #[cfg(not(target_arch = "x86_64"))]
                    use crate::memory::arch_stub::mapper::MapToError;
                    #[cfg(target_arch = "x86_64")]
                    use x86_64::structures::paging::mapper::MapToError;
                    let error_msg = match e {
                        MapToError::FrameAllocationFailed => {
                            log::error!("map_to failed: Frame allocation failed - OUT OF MEMORY!");
                            "Frame allocator out of memory"
                        }
                        MapToError::ParentEntryHugePage => {
                            log::error!("map_to failed: Parent entry is a huge page");
                            "Cannot map: parent is huge page"
                        }
                        MapToError::PageAlreadyMapped(existing_frame) => {
                            log::error!(
                                "map_to failed: Page already mapped to frame {:#x}",
                                existing_frame.start_address().as_u64()
                            );
                            "Page already mapped"
                        }
                    };
                    Err(error_msg)
                }
            }
        }
    }

    /// `map_page_as` of a user page in the table of a fork's child, which no
    /// CPU uses yet. The first page of each 2 MiB goes through `map_page_as`,
    /// which makes what the others need: the tables, the custody chunk, and
    /// the claim to the root slot. They are then stored in that last table
    /// directly. `finish_forked_pages` settles what was put off here.
    pub(crate) fn map_forked_page(
        &mut self,
        cursor: &mut ForkCursor,
        page: Page<Size4KiB>,
        frame: PhysFrame<Size4KiB>,
        flags: PageTableFlags,
    ) -> Result<(), &'static str> {
        let address = page.start_address().as_u64();
        let index = (address >> 12) as usize % 512;
        let table = match cursor.table {
            Some((span, table)) if span == address >> 21 => table,
            _ => {
                self.map_page_as(page, frame, flags, true)?;
                cursor.table = self.last_table(address).map(|table| (address >> 21, table));
                return Ok(());
            }
        };
        // SAFETY: `last_table` found this table in the tree of this address
        // space, which this caller has to itself, and no table is freed while
        // a fork fills it.
        let descriptor = &(unsafe { descriptors(table) })[index];
        if descriptor.load(Ordering::Relaxed) != 0 || self.leaves.search(address).is_some() {
            // What the page has already is `map_page_as`'s to judge.
            return self.map_page_as(page, frame, flags, true);
        }
        let mapping = match acquire_leaf_mapping(frame)? {
            LeafMappingClass::Owned => LeafMapping::Owned,
            LeafMappingClass::External => LeafMapping::External,
        };
        let recorded = self.leaves.insert(LeafRecord { page: address, mapping });
        debug_assert!(recorded, "the first page of the span made its custody chunk");
        let mut entry = PageTableEntry::new();
        entry.set_addr(frame.start_address(), flags);
        descriptor.store(descriptor_value(entry), Ordering::Relaxed);
        // Each page is held from its own millisecond (`Resident`'s area).
        self.resident.add(crate::time::get_monotonic_time());
        cursor.mapped += 1;
        Ok(())
    }

    /// Make the pages `map_forked_page` stored itself visible to the table
    /// walkers, and trace them. Also after an error, before the child is dropped.
    pub(crate) fn finish_forked_pages(&mut self, cursor: ForkCursor) {
        if cursor.mapped == 0 {
            return;
        }
        #[cfg(target_arch = "aarch64")]
        // SAFETY: a barrier.
        unsafe {
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        }
        self.leaves.released = false;
        crate::trace_count_add!(
            crate::tracing::providers::teardown::LEAF_MAPPINGS_RECORDED,
            cursor.mapped
        );
    }

    /// The last-level table that maps `address`, when this address space has
    /// one of its own.
    fn last_table(&self, address: u64) -> Option<PhysAddr> {
        if self.root_slot_custody(address) != RootSlotCustody::Owned {
            return None;
        }
        let mut table = self.level_4_frame.start_address();
        for shift in [39, 30, 21] {
            // SAFETY: each table is found from the root through present table
            // descriptors.
            let raw = (unsafe { descriptors(table) })[(address >> shift) as usize % 512].load(Ordering::Relaxed);
            let entry = descriptor_entry(raw);
            let flags = entry.flags();
            if !flags.contains(PageTableFlags::PRESENT) || flags.contains(PageTableFlags::HUGE_PAGE) {
                return None;
            }
            table = entry.addr();
        }
        Some(table)
    }

    /// Unmap a page in this process's address space and release its frame at
    /// once. Only for a table no CPU can be translating through (unpublished,
    /// or being retired); a live table uses `unmap_page_deferred`.
    pub fn unmap_page(
        &mut self,
        page: Page<Size4KiB>,
    ) -> Result<PhysFrame<Size4KiB>, &'static str> {
        let leaf = self.unmap_page_deferred(page)?;
        Self::release_leaf_record(leaf.record, leaf.frame);
        Ok(leaf.frame)
    }

    /// Remove a page's descriptor and custody record, keeping the frame's
    /// reference in the returned `ReleasedLeaf`. Only `ReleasedLeaf::flush()`
    /// leads to `FlushedLeaf::release()`, so the frame cannot be freed while
    /// a stale translation can still reach it.
    pub fn unmap_page_deferred(
        &mut self,
        page: Page<Size4KiB>,
    ) -> Result<ReleasedLeaf, &'static str> {
        self.assert_not_copying();
        let page_addr = page.start_address().as_u64();
        let record = self.leaves.search(page_addr).ok_or_else(|| {
            crate::trace_count!(crate::tracing::providers::teardown::LEAF_CUSTODY_REFUSED);
            "Mapped user page has no releasable leaf custody"
        })?;
        let (frame, flush) = self
            .mapper
            .unmap(page)
            .map_err(|_| "Failed to unmap page")?;
        // The caller flushes, before releasing the leaf.
        let _ = flush;
        self.leaves.remove(page_addr);
        self.resident.remove(crate::time::get_monotonic_time());
        Ok(ReleasedLeaf {
            record,
            frame,
            root: self.level_4_frame.start_address().as_u64(),
        })
    }

    /// Check leaf custody before a range removal starts, while its table is locked.
    /// Its callers (munmap, and mprotect's file part) hold the mapping lock
    /// exclusive, so it walks without waiting out a fork's copy.
    pub(crate) fn can_unmap_range(&self, start: u64, end: u64) -> bool {
        let mut from = start;
        while let Some(page) = self.next_mapped_page_under_mapping_lock(from, end) {
            from = page.start_address().as_u64() + 4096;
            if self.leaves.search(page.start_address().as_u64()).is_none() {
                return false;
            }
        }
        true
    }

    /// Reclaim empty table windows after leaf invalidation and VMA removal.
    /// PROCESS_MANAGER held; `bounds` names the surviving neighbour VMAs.
    pub(crate) fn reclaim_empty_tables(
        &mut self,
        unmapped: core::ops::Range<u64>,
        bounds: core::ops::Range<u64>,
    ) -> usize {
        self.await_copy();
        self.assert_not_copying();
        let root = self.level_4_frame.start_address();
        crate::memory::table_reclaim::reclaim_range(
            &mut ReclaimTables(self),
            root,
            unmapped,
            bounds,
            USER_STACK_REGION_END,
        )
    }

    /// Remove one user page's mapping, telling an absent page apart from one
    /// whose descriptor and custody record disagree. The caller flushes and
    /// releases a returned leaf, as for `unmap_page_deferred`.
    pub(crate) fn revoke_page(&mut self, page: Page<Size4KiB>) -> Result<Revoked, RevokeFailed> {
        self.assert_not_copying();
        let recorded = self.leaves.search(page.start_address().as_u64()).is_some();
        let mapped = self.mapper.translate_page(page).is_ok();
        match (recorded, mapped) {
            (false, false) => Ok(Revoked::Absent),
            (true, true) => match self.unmap_page_deferred(page) {
                Ok(leaf) => Ok(Revoked::Leaf(leaf)),
                Err(_) => Err(self.break_descriptor(page)),
            },
            _ => Err(self.break_descriptor(page)),
        }
    }

    /// Clear a descriptor that has no usable custody record, without touching
    /// the frame it maps.
    fn break_descriptor(&mut self, page: Page<Size4KiB>) -> RevokeFailed {
        crate::trace_count!(crate::tracing::providers::teardown::LEAF_CUSTODY_REFUSED);
        if self.mapper.unmap(page).is_ok() {
            crate::memory::tlb::flush_user_page(
                self.level_4_frame.start_address().as_u64(),
                page.start_address(),
            );
        }
        RevokeFailed
    }

    /// First page in `[start, end)` with a present 4 KiB leaf descriptor.
    /// Absent intermediate tables are skipped whole, so the cost follows the
    /// mapped part of the range rather than its length.
    pub(crate) fn next_mapped_page(&self, start: u64, end: u64) -> Option<Page<Size4KiB>> {
        self.await_copy();
        self.next_mapped_page_under_mapping_lock(start, end)
    }

    /// `next_mapped_page` without waiting out a fork's copy, for a caller
    /// that holds this address space's mapping lock, as for
    /// `leaf_under_mapping_lock`.
    pub(crate) fn next_mapped_page_under_mapping_lock(&self, start: u64, end: u64) -> Option<Page<Size4KiB>> {
        let mut no_limit = usize::MAX;
        self.next_mapped_page_in_steps(start, end, &mut no_limit).ok()
    }

    /// `next_mapped_page_under_mapping_lock`, looking at no more than `steps`
    /// descriptors, which it counts down. Without a page, the address to go on
    /// from.
    pub(crate) fn next_mapped_page_in_steps(
        &self,
        start: u64,
        end: u64,
        steps: &mut usize,
    ) -> Result<Page<Size4KiB>, u64> {
        fn skip(address: u64, shift: u32) -> u64 {
            ((address >> shift) + 1)
                .checked_shl(shift)
                .unwrap_or(u64::MAX)
        }
        let phys_offset = crate::memory::physical_memory_offset();
        let mut address = start & !0xfff;
        while address < end && *steps != 0 {
            *steps -= 1;
            // SAFETY: every table reached is a present table descriptor of this
            // address space, read through the physical-memory offset mapping.
            unsafe {
                let table = |frame: PhysAddr| {
                    &*((phys_offset + frame.as_u64()).as_ptr() as *const PageTable)
                };
                let absent = |flags: PageTableFlags| !flags.contains(PageTableFlags::PRESENT);
                let l4 =
                    &table(self.level_4_frame.start_address())[((address >> 39) & 0x1ff) as usize];
                if l4.is_unused() || absent(l4.flags()) {
                    address = skip(address, 39);
                    continue;
                }
                let l3 = &table(l4.addr())[((address >> 30) & 0x1ff) as usize];
                if l3.is_unused()
                    || absent(l3.flags())
                    || l3.flags().contains(PageTableFlags::HUGE_PAGE)
                {
                    address = skip(address, 30);
                    continue;
                }
                let l2 = &table(l3.addr())[((address >> 21) & 0x1ff) as usize];
                if l2.is_unused()
                    || absent(l2.flags())
                    || l2.flags().contains(PageTableFlags::HUGE_PAGE)
                {
                    address = skip(address, 21);
                    continue;
                }
                let l1 = &table(l2.addr())[((address >> 12) & 0x1ff) as usize];
                if !l1.is_unused() && !absent(l1.flags()) {
                    return Ok(Page::containing_address(VirtAddr::new(address)));
                }
            }
            address += 4096;
        }
        Err(address)
    }

    fn release_leaf_record(record: LeafRecord, frame: PhysFrame) {
        crate::trace_count!(crate::tracing::providers::teardown::LEAF_MAPPINGS_RELEASED);
        if let LeafMapping::Owned = record.mapping {
            if crate::memory::frame_metadata::frame_decref(frame)
                && deallocate_leaf_frame(frame) == ReturnOutcome::Returned
            {
                crate::trace_count!(crate::tracing::providers::teardown::LEAF_FRAMES_RETURNED);
            }
        }
    }

    /// Give up the reference an owned leaf left on `frame`
    /// (`LeafBatch::flush_keeping_frames`). The last one frees the frame.
    pub(crate) fn release_owned_frame(frame: PhysFrame) {
        Self::release_leaf_record(LeafRecord { page: 0, mapping: LeafMapping::Owned }, frame);
    }

    /// Whether the CPU has used a mapped page since this was last asked, for
    /// swap's choice of pages. The caller holds the page-table lock. No flush:
    /// a use through a translation some CPU still holds is missed, which only
    /// makes the page look older.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn take_accessed(&mut self, page: Page<Size4KiB>) -> bool {
        let Some((_, flags)) = self.leaf_under_mapping_lock(page) else { return false };
        if !flags.contains(PageTableFlags::ACCESSED) {
            return false;
        }
        // SAFETY: the frame and the permissions stay as they are.
        match unsafe { self.mapper.update_flags(page, flags - PageTableFlags::ACCESSED) } {
            Ok(flush) => {
                flush.ignore();
                true
            }
            Err(_) => false,
        }
    }

    /// The ARM64 tables are built with the access flag set, and this kernel does
    /// not clear it, so they do not say.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn take_accessed(&mut self, _page: Page<Size4KiB>) -> bool {
        false
    }

    /// Release mapped user leaves exactly once while the caller owns a dead or
    /// never-published address space. The record proves custody of the virtual
    /// mapping; its current descriptor supplies the frame identity so a CoW
    /// replacement does not change the record's ownership key.
    pub(crate) fn release_mapped_leaves(&mut self) {
        self.assert_not_copying();
        self.swapped.clear(0, u64::MAX, super::swap::release);
        if self.leaves.released {
            return;
        }
        let leaves = &self.leaves;
        let owned_root_slots = &self.owned_root_slots;
        let _ = self.walk_mapped_pages(|virt_addr, phys_addr, flags| {
            let page = virt_addr.as_u64() & !0xfff;
            // As in the bounded walk: a PROT_NONE leaf keeps its record, and
            // a supervisor leaf with no record is not this table's to refuse.
            let user = flags.contains(PageTableFlags::USER_ACCESSIBLE);
            if !user && !owned_root_slots.contains(((page >> 39) & 0x1ff) as usize) {
                return;
            }
            let frame = PhysFrame::containing_address(phys_addr);
            match leaves.search(page) {
                Some(record) => Self::release_leaf_record(record, frame),
                None if !user => {}
                None => {
                    crate::trace_count!(crate::tracing::providers::teardown::LEAF_CUSTODY_REFUSED);
                }
            }
        });
        self.leaves.clear();
        self.leaves.released = true;
    }

    /// Walk mapped leaves resumably, including descriptors with no custody
    /// record. Such descriptors are counted as refusals: freeing their frames
    /// without allocator authority would risk returning somebody else's frame.
    /// Tables remain owned until this scan completes. Descriptor and custody
    /// slots consume an independent audit budget; user-leaf releases consume
    /// the caller's frame budget, which is also used by table retirement.
    pub(crate) fn release_mapped_leaves_bounded(&mut self, budget: &mut u32) -> RetireProgress {
        self.assert_not_copying();
        while !self.swapped.is_empty() {
            if *budget == 0 {
                return RetireProgress::Budgeted;
            }
            self.swapped.clear_some(budget, super::swap::release_frame);
        }
        if self.leaves.released {
            return RetireProgress::Complete;
        }
        #[cfg(target_arch = "aarch64")]
        let mut lap = crate::process::stage::Lap::start();
        #[cfg(target_arch = "aarch64")]
        let mut part = crate::process::stage::Lap::start();
        #[cfg(target_arch = "aarch64")]
        let frames_before = *budget;
        let frame_budget = budget;
        let mut audit_budget = (*frame_budget).min(RETIRE_FRAME_BUDGET)
            * AUDIT_ENTRIES_PER_FRAME;
        #[cfg(target_arch = "aarch64")]
        let audit_before = audit_budget;
        let budget = &mut audit_budget;
        let offset = crate::memory::physical_memory_offset();
        let root = self.level_4_frame.start_address().as_u64();
        while *budget > 0 && *frame_budget > 0 {
            // Most of a dead table's descriptors are empty: pass over a run of
            // them in one tight scan, one unit each, as the step below would
            // one entry at a time (a fork-exec child's two tables have about
            // 9,900 descriptors to its 130 leaves; DEV-315 profile).
            self.leaves.audit.skip_vacant(root, budget, |table_phys, range| {
                // SAFETY: the audit's tables remain owned until it completes,
                // as for the read below, and nothing changes them. A table is
                // 512 entries, each `repr(transparent)` over a u64.
                let table = unsafe { &*((offset + table_phys).as_ptr() as *const [u64; 512]) };
                leaf_audit::vacant_run(&table[range])
            });
            if *budget == 0 {
                break;
            }
            let Some((table_phys, index, address, shift)) = self.leaves.audit.next_entry(root) else {
                break;
            };
            *budget -= 1;
            let table_virt = offset + table_phys;
            // SAFETY: the root and each descended table remain owned until
            // the whole audit completes, including across budgeted passes.
            let table = unsafe { &*(table_virt.as_ptr() as *const PageTable) };
            let entry = &table[index];
            let flags = entry.flags();
            if entry.is_unused() || !flags.contains(PageTableFlags::PRESENT) {
                continue;
            }
            // An inherited supervisor-only root masks user access throughout
            // its shared kernel hierarchy. It has no process leaf custody to
            // release. Keep auditing an inherited root with USER_ACCESSIBLE:
            // any user leaf there still needs a counted custody refusal.
            #[cfg(target_arch = "x86_64")]
            if shift == 39
                && !self.owned_root_slots.contains(index)
                && !flags.contains(PageTableFlags::USER_ACCESSIBLE)
            {
                continue;
            }
            if shift == 12 || flags.contains(PageTableFlags::HUGE_PAGE) {
                // mprotect(PROT_NONE) leaves a leaf present with user access
                // removed and its custody record intact: the record, not the
                // permission, authorizes release. A supervisor leaf is looked
                // up only under a root slot this table owns, and one with no
                // record is neither released nor refused.
                let user = flags.contains(PageTableFlags::USER_ACCESSIBLE);
                if !user && !self.owned_root_slots.contains(((address >> 39) & 0x1ff) as usize) {
                    continue;
                }
                *frame_budget -= 1;
                match self.leaves.search(address) {
                    Some(record) if shift == 12 => Self::release_leaf_record(
                        record, PhysFrame::containing_address(entry.addr()),
                    ),
                    _ if !user => {}
                    // Only a matching 4 KiB custody record authorizes
                    // release; huge descriptors are counted as refusals.
                    _ => {
                        crate::trace_count!(crate::tracing::providers::teardown::LEAF_CUSTODY_REFUSED);
                    },
                }
            } else {
                self.leaves.audit.descend(entry.addr().as_u64(), address);
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            use crate::process::stage;
            stage::work_add(stage::RETIRE_ENTRIES, u64::from(audit_before - *budget));
            stage::work_add(stage::RETIRE_LEAF, u64::from(frames_before - *frame_budget));
            part.lap(stage::RETIRE_SCAN);
        }
        // Finish ascending even when the last entry used the last unit;
        // no descriptor is read here and retirement retains its own budget.
        let progress = if self.leaves.audit.finished() && self.leaves.clear_bounded(budget) {
            self.leaves.released = true;
            RetireProgress::Complete
        } else {
            RetireProgress::Budgeted
        };
        #[cfg(target_arch = "aarch64")]
        {
            part.lap(crate::process::stage::RETIRE_CLEAR);
            lap.lap(crate::process::stage::RETIRE_LEAVES);
        }
        progress
    }

    /// Update the flags of an already-mapped page
    ///
    /// This is used by mprotect to change page protections without remapping.
    /// The page must already be mapped; if not, this returns an error.
    pub fn update_page_flags(
        &mut self,
        page: Page<Size4KiB>,
        new_flags: PageTableFlags,
    ) -> Result<(), &'static str> {
        self.assert_not_copying();
        if self.root_slot_custody(page.start_address().as_u64()) == RootSlotCustody::Inherited {
            crate::trace_count!(crate::tracing::providers::teardown::PT_ROOT_SLOT_REFUSED);
            return Err("Cannot update flags in an inherited root page-table slot");
        }

        // First, check if the page is mapped and get the physical frame
        let frame = self
            .mapper
            .translate_page(page)
            .map_err(|_| "Page not mapped")?;

        // Unmap the page (get the frame back)
        let (unmapped_frame, _flush) = self
            .mapper
            .unmap(page)
            .map_err(|_| "Failed to unmap page for flag update")?;

        // Sanity check: the frame should match
        if unmapped_frame != frame {
            log::error!(
                "update_page_flags: frame mismatch! translate returned {:?}, unmap returned {:?}",
                frame,
                unmapped_frame
            );
            return Err("Frame mismatch during flag update");
        }

        // Remap with new flags
        // We need to determine appropriate table flags based on the new page flags
        let table_flags = if new_flags.contains(PageTableFlags::USER_ACCESSIBLE) {
            PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE
        } else {
            PageTableFlags::PRESENT | PageTableFlags::WRITABLE
        };

        unsafe {
            let Self { mapper, tables, .. } = self;
            mapper
                .map_to_with_table_flags(
                    page,
                    frame,
                    new_flags,
                    table_flags,
                    &mut TableRecorder(tables),
                )
                .map_err(|_| "Failed to remap page with new flags")?
                .ignore(); // Don't flush - caller will handle TLB
        }

        Ok(())
    }

    /// Append up to `len` bytes of this address space from the user address
    /// `addr` to `out`, through the direct map, stopping at the first page
    /// that is not mapped to the user or when `out` reaches its capacity, so
    /// nothing here allocates.
    pub(crate) fn read_user_bytes(&self, addr: u64, len: u64, out: &mut Vec<u8>) {
        let hhdm_base = crate::memory::physical_memory_offset().as_u64();
        let end = addr.saturating_add(len).min(USER_STACK_REGION_END);
        let mut at = addr;
        while at < end && out.len() < out.capacity() {
            let page: Page<Size4KiB> = Page::containing_address(VirtAddr::new(at));
            let Some((frame, flags)) = self.get_page_info(page) else {
                return;
            };
            if !flags.contains(PageTableFlags::USER_ACCESSIBLE) {
                return;
            }
            let offset = at & 0xfff;
            let chunk = (4096 - offset)
                .min(end - at)
                .min((out.capacity() - out.len()) as u64);
            let src = (hhdm_base + frame.start_address().as_u64() + offset) as *const u8;
            // SAFETY: the bytes lie in one user frame this table maps, read
            // through the kernel's direct map.
            out.extend_from_slice(unsafe { core::slice::from_raw_parts(src, chunk as usize) });
            at += chunk;
        }
    }

    /// Store `value` at the user address `addr` of this address space through
    /// the direct map, for a process that is not running (a fork child before
    /// its first dispatch). A copy-on-write page gets its private copy first,
    /// as the process's own write would. False, storing nothing, when `addr`
    /// is unaligned or not mapped writable to the user.
    pub(crate) fn store_user_u32(&mut self, addr: u64, value: u32, pid: u64) -> bool {
        if addr % 4 != 0 || addr >= USER_STACK_REGION_END {
            return false;
        }
        let page: Page<Size4KiB> = Page::containing_address(VirtAddr::new(addr));
        let Some((_, flags)) = self.get_page_info(page) else {
            return false;
        };
        if is_cow_page(flags) && !self.resolve_cow_write(addr, pid) {
            return false;
        }
        let Some((frame, flags)) = self.get_page_info(page) else {
            return false;
        };
        if !flags.contains(PageTableFlags::WRITABLE) || !flags.contains(PageTableFlags::USER_ACCESSIBLE) {
            return false;
        }
        let hhdm_base = crate::memory::physical_memory_offset().as_u64();
        let word = (hhdm_base + frame.start_address().as_u64() + (addr & 0xfff)) as *mut u32;
        // SAFETY: the word lies in a user frame this table maps writable and
        // privately, reached through the kernel's direct map.
        unsafe { core::ptr::write_volatile(word, value) };
        true
    }

    /// `store_user_u32`, telling a refusal from a word the table does not
    /// store to: Err when the word lies in a copy-on-write page whose private
    /// copy could not be made, or in a swapped page, Ok(false) when the word is unaligned, outside
    /// user space, unmapped or read-only.
    pub(crate) fn try_store_user_u32(&mut self, addr: u64, value: u32, pid: u64) -> Result<bool, &'static str> {
        if self.store_user_u32(addr, value, pid) {
            return Ok(true);
        }
        if self.swapped.get(addr).is_some() {
            super::swap::refuse_fork();
            return Err("the page is in swap");
        }
        let still_cow = addr % 4 == 0
            && addr < USER_STACK_REGION_END
            && self
                .get_page_info(Page::<Size4KiB>::containing_address(VirtAddr::new(addr)))
                .is_some_and(|(_, flags)| is_cow_page(flags));
        if still_cow {
            Err("copy-on-write frame refused")
        } else {
            Ok(false)
        }
    }

    /// Resolve a CoW write while the caller owns this process's page table.
    /// Signal delivery already holds PROCESS_MANAGER and must not fault into a
    /// handler that reacquires it. The ordinary data-abort path shares this
    /// implementation, including break-before-make and leaf retirement.
    pub(crate) fn resolve_cow_write(&mut self, far: u64, pid: u64) -> bool {
        self.assert_not_copying();
        use crate::memory::cow_stats;
        use crate::memory::cow_stats::work;
        use crate::memory::frame_metadata::frame_is_shared;
        let faulting_addr = VirtAddr::new(far);
        let page: Page<Size4KiB> = Page::containing_address(faulting_addr);
        let mut lap = cow_stats::Lap::start();

        // No wait for a fork's copy: `assert_not_copying` found no copy above,
        // and a copy cannot start while the caller holds this table's page-table
        // lock or owns the table, since the copy holds that lock throughout
        // (`leaf_under_mapping_lock`).
        let (old_frame, old_flags) = match self.leaf_under_mapping_lock(page) {
            Some(info) => info,
            None => {
                return false;
            }
        };

        // Check if this is a CoW page
        if !is_cow_page(old_flags) {
            return false;
        }

        // Lock-free trace: CoW handling with known PID
        crate::tracing::providers::process::trace_cow_fault(pid as u16, (far >> 12) as u16);

        let shared = frame_is_shared(old_frame);
        lap.lap(work::COW_LOOKUP);
        cow_stats::note_cow_page(self.level_4_frame.start_address().as_u64(), far >> 12);
        lap.skip();

        // If we're the sole owner, just make it writable
        if !shared {
            let new_flags = make_private_flags(old_flags);
            if self.update_page_flags(page, new_flags).is_err() {
                return false;
            }
            // Flush TLB for the modified page
            #[cfg(target_arch = "aarch64")]
            unsafe {
                let va_for_tlbi = faulting_addr.as_u64() >> 12;
                core::arch::asm!(
                    "dsb ishst",
                    "tlbi vaale1is, {0}",
                    "dsb ish",
                    "isb",
                    in(reg) va_for_tlbi,
                    options(nostack)
                );
            }
            #[cfg(target_arch = "x86_64")]
            crate::memory::tlb::flush_user_page(
                self.level_4_frame.start_address().as_u64(),
                faulting_addr,
            );
            cow_stats::SOLE_OWNER_OPT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            crate::tracing::providers::process::trace_cow_copy(pid as u16, (far >> 12) as u16);
            lap.lap(work::COW_SOLE);
            return true;
        }

        // Need to copy the page
        let new_frame = match cow_stats::allocate_copy() {
            Some(f) => f,
            None => {
                return false;
            }
        };
        lap.lap(work::COW_ALLOC);

        // Copy page contents via HHDM
        let hhdm_base = crate::memory::physical_memory_offset().as_u64();
        let src = (hhdm_base + old_frame.start_address().as_u64()) as *const u8;
        let dst = (hhdm_base + new_frame.start_address().as_u64()) as *mut u8;

        let new_flags = make_private_flags(old_flags);
        unsafe {
            core::ptr::copy_nonoverlapping(src, dst, 4096);
            #[cfg(target_arch = "aarch64")]
            if !new_flags.contains(PageTableFlags::NO_EXECUTE) {
                crate::arch_impl::aarch64::cache::sync_user_page(dst as u64);
            }
        }
        lap.lap(work::COW_COPY);

        // Break before make: unmap the old page and invalidate its TLB entry on
        // the CPUs while the descriptor is invalid, then map the copy. The old
        // leaf's frame reference is dropped only after the replacement is in
        // place: a racing release by the other sharer can make it the last one.
        let old_leaf = match self.unmap_page_deferred(page) {
            Ok(leaf) => {
                lap.lap(work::COW_UNMAP);
                let flushed = leaf.flush();
                lap.lap(work::COW_TLB);
                flushed
            }
            Err(_) => {
                let _ = deallocate_leaf_frame(new_frame);
                return false;
            }
        };
        // The process's page, though a PROT_NONE one has no user access.
        let copied = self.map_page_as(page, new_frame, new_flags, true).is_ok();
        if !copied {
            let _ = self.map_page_as(page, old_frame, old_flags, true);
        }
        // Make the new descriptor visible to the table walker before EL0 resumes.
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("dsb ishst", "isb", options(nostack, preserves_flags));
        }
        lap.lap(work::COW_MAP);
        old_leaf.release();
        lap.lap(work::COW_RELEASE);
        if !copied {
            let _ = deallocate_leaf_frame(new_frame);
            return false;
        }

        cow_stats::PAGES_COPIED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        self.note_cow_copy();
        crate::tracing::providers::process::trace_cow_copy(pid as u16, (far >> 12) as u16);

        true
    }

    /// Give the process a frame of its own for a page of a private mapping that
    /// is about to be writable. Without write permission a page can have its
    /// frame in common with another process, after a fork or a swapoff(2), and
    /// not be marked copy-on-write. False when there is no memory for the copy.
    pub(crate) fn unshare_page(&mut self, page: Page<Size4KiB>, pid: u64) -> bool {
        let address = page.start_address().as_u64();
        let Some((frame, flags)) = self.leaf_under_mapping_lock(page) else { return true };
        if is_cow_page(flags) {
            return self.resolve_cow_write(address, pid);
        }
        if !self.owns_image_page(address) || !crate::memory::frame_metadata::frame_is_shared(frame) {
            return true;
        }
        if self.update_page_flags(page, make_cow_flags(flags)).is_err() {
            return false;
        }
        let copied = self.resolve_cow_write(address, pid);
        if !copied {
            // With the mark, a write that is not permitted would get a copy.
            let _ = self.update_page_flags(page, flags);
        }
        copied
    }

    /// Only image-owned leaves are writable through the unpublished ELF loader.
    pub(crate) fn owns_image_page(&self, address: u64) -> bool {
        self.leaves.search(address).is_some_and(|leaf| matches!(leaf.mapping, LeafMapping::Owned))
    }

    /// Whether this table keeps a custody record for the page: it is the
    /// process's, even when its protection gives the process no access.
    pub(crate) fn has_leaf_record(&self, address: u64) -> bool {
        self.leaves.search(address).is_some()
    }

    /// Get frame and flags for a mapped page
    ///
    /// Returns the physical frame and page table flags for a 4KB page.
    /// Returns None if the page is not mapped or is a huge page.
    pub fn get_page_info(
        &self,
        page: Page<Size4KiB>,
    ) -> Option<(PhysFrame<Size4KiB>, PageTableFlags)> {
        self.await_copy();
        self.leaf_under_mapping_lock(page)
    }

    /// `get_page_info` without waiting out a fork's copy, for a caller that
    /// holds this address space's mapping lock, shared or exclusive. A fork
    /// lowers the descriptors only while it holds that lock exclusive
    /// (`ForkCopy::copy`), so a holder reads them unchanged by any copy and
    /// has no copy to wait for. A fork may hold its claim while it waits for the
    /// holder; no reader waits for a claim (`memory::fork_copy`).
    pub(crate) fn leaf_under_mapping_lock(
        &self,
        page: Page<Size4KiB>,
    ) -> Option<(PhysFrame<Size4KiB>, PageTableFlags)> {
        let phys_offset = crate::memory::physical_memory_offset();
        let virt_addr = page.start_address();

        unsafe {
            let l4_virt = phys_offset + self.level_4_frame.start_address().as_u64();
            let l4_table = &*(l4_virt.as_ptr() as *const PageTable);

            let l4_idx = (virt_addr.as_u64() >> 39) & 0x1FF;
            let l4_entry = &l4_table[l4_idx as usize];
            if l4_entry.is_unused() || !l4_entry.flags().contains(PageTableFlags::PRESENT) {
                return None;
            }

            let l3_virt = phys_offset + l4_entry.addr().as_u64();
            let l3_table = &*(l3_virt.as_ptr() as *const PageTable);

            let l3_idx = (virt_addr.as_u64() >> 30) & 0x1FF;
            let l3_entry = &l3_table[l3_idx as usize];
            if l3_entry.is_unused() || !l3_entry.flags().contains(PageTableFlags::PRESENT) {
                return None;
            }

            // 1GB huge page - not supported for CoW
            if l3_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                return None;
            }

            let l2_virt = phys_offset + l3_entry.addr().as_u64();
            let l2_table = &*(l2_virt.as_ptr() as *const PageTable);

            let l2_idx = (virt_addr.as_u64() >> 21) & 0x1FF;
            let l2_entry = &l2_table[l2_idx as usize];
            if l2_entry.is_unused() || !l2_entry.flags().contains(PageTableFlags::PRESENT) {
                return None;
            }

            // 2MB huge page - not supported for CoW
            if l2_entry.flags().contains(PageTableFlags::HUGE_PAGE) {
                return None;
            }

            let l1_virt = phys_offset + l2_entry.addr().as_u64();
            let l1_table = &*(l1_virt.as_ptr() as *const PageTable);

            let l1_idx = (virt_addr.as_u64() >> 12) & 0x1FF;
            let l1_entry = &l1_table[l1_idx as usize];
            if l1_entry.is_unused() || !l1_entry.flags().contains(PageTableFlags::PRESENT) {
                return None;
            }

            Some((
                PhysFrame::containing_address(l1_entry.addr()),
                l1_entry.flags(),
            ))
        }
    }

    /// Translate a virtual address to physical address
    #[allow(dead_code)]
    pub fn translate(&self, addr: VirtAddr) -> Option<PhysAddr> {
        self.await_copy();
        self.mapper.translate_addr(addr)
    }

    /// Translate a page to its corresponding physical frame
    pub fn translate_page(&self, addr: VirtAddr) -> Option<PhysAddr> {
        self.await_copy();
        // DEBUG: Add detailed logging to understand translation failures
        let result = self.mapper.translate_addr(addr);

        // Only log for userspace addresses to reduce noise
        if addr.as_u64() < 0x800000000000 {
            match result {
                Some(phys) => {
                    log::trace!(
                        "translate_page({:#x}) -> {:#x}",
                        addr.as_u64(),
                        phys.as_u64()
                    );
                }
                None => {
                    // This is the problematic case - let's understand why
                    // TEMPORARILY DISABLED: Too verbose, causes kernel hang
                    // log::debug!("translate_page({:#x}) -> None (FAILED)", addr.as_u64());

                    // Let's manually check the page table entries to debug
                    // TEMPORARILY DISABLED: Too verbose
                    if false {
                        unsafe {
                            let phys_offset = crate::memory::physical_memory_offset();
                            let l4_table = {
                                let virt =
                                    phys_offset + self.level_4_frame.start_address().as_u64();
                                &*(virt.as_ptr() as *const PageTable)
                            };

                            // Calculate which L4 entry this address uses
                            let l4_index = (addr.as_u64() >> 39) & 0x1ff;
                            let l4_entry = &l4_table[l4_index as usize];

                            if l4_entry.is_unused() {
                                log::debug!("  -> L4 entry {} is UNUSED", l4_index);
                            } else {
                                log::debug!(
                                    "  -> L4 entry {} exists: addr={:#x}, flags={:?}",
                                    l4_index,
                                    l4_entry.addr().as_u64(),
                                    l4_entry.flags()
                                );

                                // Let's check the L3 table
                                let l3_phys = l4_entry.addr();
                                let l3_virt = phys_offset + l3_phys.as_u64();
                                let l3_table = &*(l3_virt.as_ptr() as *const PageTable);

                                let l3_index = (addr.as_u64() >> 30) & 0x1ff;
                                let l3_entry = &l3_table[l3_index as usize];

                                if l3_entry.is_unused() {
                                    log::debug!("    -> L3 entry {} is UNUSED", l3_index);
                                } else {
                                    log::debug!(
                                        "    -> L3 entry {} exists: addr={:#x}, flags={:?}",
                                        l3_index,
                                        l3_entry.addr().as_u64(),
                                        l3_entry.flags()
                                    );

                                    // Check L2 (Page Directory) table
                                    let l2_phys = l3_entry.addr();
                                    let l2_virt = phys_offset + l2_phys.as_u64();
                                    let l2_table = &*(l2_virt.as_ptr() as *const PageTable);

                                    let l2_index = (addr.as_u64() >> 21) & 0x1ff;
                                    let l2_entry = &l2_table[l2_index as usize];

                                    if l2_entry.is_unused() {
                                        log::debug!(
                                            "      -> L2 entry {} is UNUSED (THIS IS THE PROBLEM!)",
                                            l2_index
                                        );
                                    } else {
                                        log::debug!(
                                            "      -> L2 entry {} exists: addr={:#x}, flags={:?}",
                                            l2_index,
                                            l2_entry.addr().as_u64(),
                                            l2_entry.flags()
                                        );

                                        // Check L1 (Page Table) if L2 exists
                                        let l1_phys = l2_entry.addr();
                                        let l1_virt = phys_offset + l1_phys.as_u64();
                                        let l1_table = &*(l1_virt.as_ptr() as *const PageTable);

                                        let l1_index = (addr.as_u64() >> 12) & 0x1ff;
                                        let l1_entry = &l1_table[l1_index as usize];

                                        if l1_entry.is_unused() {
                                            log::debug!(
                                            "        -> L1 entry {} is UNUSED (PAGE NOT MAPPED!)",
                                            l1_index
                                        );
                                        } else {
                                            log::debug!(
                                            "        -> L1 entry {} exists: addr={:#x}, flags={:?}",
                                            l1_index,
                                            l1_entry.addr().as_u64(),
                                            l1_entry.flags()
                                        );
                                        }
                                    }
                                }
                            }
                        }
                    } // End of disabled debug block
                }
            }
        }

        result
    }

    /// Unmap specific user pages in the address space
    /// This is more precise than clearing entire PML4 entries
    pub fn unmap_user_pages(&mut self, range: core::ops::Range<u64>) -> Result<(), &'static str> {
        self.assert_not_copying();
        log::debug!("Unmapping user pages from {:#x} to {:#x}", range.start, range.end);

        for address in range.step_by(4096) {
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
            if self.mapper.translate_page(page).is_err() {
                continue;
            }
            match self.unmap_page(page) {
                Ok(frame) => {
                    // Don't flush immediately - the page table switch will handle it
                    log::trace!(
                        "Unmapped page {:#x} (was mapped to frame {:#x})",
                        page.start_address().as_u64(),
                        frame.start_address().as_u64()
                    );
                }
                Err(_) => return Err("Mapped user page could not release leaf custody"),
            }
        }

        Ok(())
    }

    /// Classify an address space that this PR cannot reclaim. This method is
    /// intentionally limited to disposition accounting and returns no frames.
    pub(crate) fn abandon(mut self, reason: AbandonReason) {
        self.tables.disposition = Disposition::Abandoned(reason);
        match reason {
            AbandonReason::NoProofPipeline => {
                crate::trace_count!(
                    crate::tracing::providers::teardown::PT_ROOT_ABANDONED_NO_PROOF
                );
            }
            AbandonReason::NoArchPipeline => {
                crate::trace_count!(crate::tracing::providers::teardown::PT_ROOT_ABANDONED_NO_ARCH);
            }
            #[cfg(feature = "boot_tests")]
            AbandonReason::AlreadyTerminated => {
                crate::trace_count!(
                    crate::tracing::providers::teardown::PT_ROOT_ABANDONED_TERMINATED
                );
            }
        }
    }

    /// Return only allocator-issued table leases after the caller has proved
    /// this address space is no longer live. Work is resumable and the root is
    /// always attempted last, after every intermediate-table lease is consumed.
    pub(crate) fn retire_bounded(&mut self, pid: u64, budget: &mut u32) -> RetireProgress {
        self.assert_not_copying();
        match self.tables.disposition {
            Disposition::Retired => return RetireProgress::Complete,
            Disposition::Undecided => {
                crate::tracing::providers::teardown::record_pt_retire_started(
                    pid,
                    self.tables.leases.len() as u64,
                );
                self.tables.disposition = Disposition::Retiring;
            }
            Disposition::Retiring => {}
            Disposition::Abandoned(_) => {
                return RetireProgress::Complete;
            }
        }

        while *budget > 0 {
            *budget -= 1;
            let outcome = match self.tables.leases.pop() {
                Some(lease) => return_lease(lease),
                None => {
                    // Forget the root's ASID binding before the frame can be
                    // reissued as another address space's root.
                    #[cfg(target_arch = "aarch64")]
                    crate::arch_impl::aarch64::ttbr0::retire_address_space(
                        self.level_4_frame.start_address().as_u64(),
                    );
                    let outcome = return_lease(self.root_lease);
                    match outcome {
                        ReturnOutcome::Returned => {
                            crate::tracing::providers::teardown::record_pt_frame_returned(pid)
                        }
                        ReturnOutcome::RefusedDoubleRelease
                        | ReturnOutcome::RefusedStale
                        | ReturnOutcome::RefusedNeverAllocated
                        | ReturnOutcome::RefusedUntracked
                        | ReturnOutcome::RefusedLiveLeaf => {}
                    }
                    self.tables.disposition = Disposition::Retired;
                    crate::tracing::providers::teardown::record_pt_root_retired(pid);
                    return RetireProgress::Complete;
                }
            };
            match outcome {
                ReturnOutcome::Returned => {
                    crate::tracing::providers::teardown::record_pt_frame_returned(pid)
                }
                ReturnOutcome::RefusedDoubleRelease
                | ReturnOutcome::RefusedStale
                | ReturnOutcome::RefusedNeverAllocated
                | ReturnOutcome::RefusedUntracked
                | ReturnOutcome::RefusedLiveLeaf => {}
            }
        }

        RetireProgress::Budgeted
    }

    /// Release a superseded address space from allocation-derived leaf and table
    /// custody. The caller supplies the shared retirement budget, and old exec
    /// roots remain resumable through the ordinary exit pipeline.
    pub(crate) fn cleanup_for_exec(&mut self, pid: u64, budget: &mut u32) -> RetireProgress {
        self.assert_not_copying();
        if self.release_mapped_leaves_bounded(budget) != RetireProgress::Complete {
            return RetireProgress::Budgeted;
        }
        self.retire_bounded(pid, budget)
    }
}

impl Drop for ProcessPageTable {
    fn drop(&mut self) {
        self.assert_not_copying();
        self.swapped.clear(0, u64::MAX, super::swap::release);
        super::oom::note_gone(self.space);
        // A retired root was unregistered before its frame went back, and the
        // address may already be a new space's root. Any other disposition
        // keeps the frame, so the address cannot be reissued and the entry
        // can go.
        #[cfg(target_arch = "aarch64")]
        if !matches!(self.tables.disposition, Disposition::Retired) {
            crate::arch_impl::aarch64::ttbr0::retire_address_space(
                self.level_4_frame.start_address().as_u64(),
            );
        }
        match self.tables.disposition {
            Disposition::Undecided => {
                crate::trace_count!(crate::tracing::providers::teardown::PT_ROOT_DROPPED_UNDECIDED);
            }
            Disposition::Retiring => {
                crate::trace_count!(
                    crate::tracing::providers::teardown::PT_ROOT_DROPPED_MID_RETIRE
                );
            }
            Disposition::Retired => {}
            Disposition::Abandoned(reason) => match reason {
                AbandonReason::NoProofPipeline | AbandonReason::NoArchPipeline => {}
                #[cfg(feature = "boot_tests")]
                AbandonReason::AlreadyTerminated => {}
            },
        }
    }
}

#[cfg(feature = "boot_tests")]
fn disposition_gate_counters() -> [u64; 9] {
    use crate::tracing::providers::teardown;
    [
        teardown::PT_TABLE_FRAMES_RECORDED.aggregate(),
        teardown::PT_ROOT_ABANDONED_NO_PROOF.aggregate(),
        teardown::PT_ROOT_ABANDONED_NO_ARCH.aggregate(),
        teardown::PT_ROOT_ABANDONED_TERMINATED.aggregate(),
        teardown::PT_ROOT_DROPPED_UNDECIDED.aggregate(),
        teardown::PT_ROOTS_RETIRED.aggregate(),
        teardown::PT_TABLE_FRAMES_RETURNED.aggregate(),
        teardown::PT_RETIRE_FRAMES_LOST.aggregate(),
        teardown::PT_RETIRE_BUDGET_REQUEUED.aggregate(),
    ]
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
const X86_CUSTODY_SENTINEL_COUNT: usize = 3;

/// The page `corrupt_executable_fixture`'s first segment maps before its
/// second segment fails the load.
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
const CORRUPT_EXECUTABLE_FIRST_PAGE: u64 = 0x20_0000;

#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub(crate) fn corrupt_executable_fixture() -> [u8; 180] {
    use crate::arch_impl::aarch64::elf::{
        flags, Elf64Header, Elf64ProgramHeader, SegmentType, ELFDATA2LSB, ELFCLASS64, ELF_MAGIC,
        EM_AARCH64,
    };

    let header = Elf64Header {
        magic: ELF_MAGIC,
        class: ELFCLASS64,
        data: ELFDATA2LSB,
        version: 1,
        osabi: 0,
        abiversion: 0,
        _pad: [0; 7],
        elf_type: 2,
        machine: EM_AARCH64,
        version2: 1,
        entry: 0x20_0000,
        phoff: 64,
        shoff: 0,
        flags: 0,
        ehsize: 64,
        phentsize: 56,
        phnum: 2,
        shentsize: 0,
        shnum: 0,
        shstrndx: 0,
    };
    let executable = Elf64ProgramHeader {
        p_type: SegmentType::Load as u32,
        p_flags: flags::PF_R | flags::PF_X,
        p_offset: 176,
        p_vaddr: CORRUPT_EXECUTABLE_FIRST_PAGE,
        p_paddr: 0,
        p_filesz: 4,
        p_memsz: 4096,
        p_align: 4096,
    };
    let corrupt = Elf64ProgramHeader {
        p_type: SegmentType::Load as u32,
        p_flags: flags::PF_R | flags::PF_X,
        p_offset: 180,
        p_vaddr: 0x40_0000,
        p_paddr: 0,
        p_filesz: 4,
        p_memsz: 4096,
        p_align: 4096,
    };

    let mut bytes = [0u8; 180];
    unsafe {
        core::ptr::copy_nonoverlapping(
            &header as *const Elf64Header as *const u8,
            bytes.as_mut_ptr(),
            core::mem::size_of::<Elf64Header>(),
        );
        core::ptr::copy_nonoverlapping(
            &executable as *const Elf64ProgramHeader as *const u8,
            bytes.as_mut_ptr().add(64),
            core::mem::size_of::<Elf64ProgramHeader>(),
        );
        core::ptr::copy_nonoverlapping(
            &corrupt as *const Elf64ProgramHeader as *const u8,
            bytes.as_mut_ptr().add(120),
            core::mem::size_of::<Elf64ProgramHeader>(),
        );
    }
    bytes[176..180].copy_from_slice(&[0x1f, 0x20, 0x03, 0xd5]);
    bytes
}

#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub(crate) fn valid_executable_fixture() -> [u8; 180] {
    use crate::arch_impl::aarch64::elf::{
        flags, Elf64Header, Elf64ProgramHeader, SegmentType, ELFDATA2LSB, ELFCLASS64, ELF_MAGIC,
        EM_AARCH64,
    };

    let header = Elf64Header {
        magic: ELF_MAGIC,
        class: ELFCLASS64,
        data: ELFDATA2LSB,
        version: 1,
        osabi: 0,
        abiversion: 0,
        _pad: [0; 7],
        elf_type: 2,
        machine: EM_AARCH64,
        version2: 1,
        entry: 0x20_0000,
        phoff: 64,
        shoff: 0,
        flags: 0,
        ehsize: 64,
        phentsize: 56,
        phnum: 2,
        shentsize: 0,
        shnum: 0,
        shstrndx: 0,
    };
    let executable = Elf64ProgramHeader {
        p_type: SegmentType::Load as u32,
        p_flags: flags::PF_R | flags::PF_X,
        p_offset: 176,
        p_vaddr: 0x20_0000,
        p_paddr: 0,
        p_filesz: 4,
        p_memsz: 4096,
        p_align: 4096,
    };
    let second = Elf64ProgramHeader {
        p_type: SegmentType::Load as u32,
        p_flags: flags::PF_R | flags::PF_X,
        p_offset: 176,
        p_vaddr: 0x40_0000,
        p_paddr: 0,
        p_filesz: 4,
        p_memsz: 4096,
        p_align: 4096,
    };

    let mut bytes = [0u8; 180];
    unsafe {
        core::ptr::copy_nonoverlapping(
            &header as *const Elf64Header as *const u8,
            bytes.as_mut_ptr(),
            core::mem::size_of::<Elf64Header>(),
        );
        core::ptr::copy_nonoverlapping(
            &executable as *const Elf64ProgramHeader as *const u8,
            bytes.as_mut_ptr().add(64),
            core::mem::size_of::<Elf64ProgramHeader>(),
        );
        core::ptr::copy_nonoverlapping(
            &second as *const Elf64ProgramHeader as *const u8,
            bytes.as_mut_ptr().add(120),
            core::mem::size_of::<Elf64ProgramHeader>(),
        );
    }
    bytes[176..180].copy_from_slice(&[0x1f, 0x20, 0x03, 0xd5]);
    bytes
}

// The second segment is out of bounds so loading fails after one committed mapping.
// Both virtual addresses stay in PML4[0] for deterministic x86 table custody.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub(crate) fn x86_corrupt_executable_fixture() -> [u8; 180] {
    use crate::elf::{
        Elf64Header, Elf64ProgramHeader, SegmentType, ELFCLASS64, ELFDATA2LSB, ELF_MAGIC, EM_X86_64,
    };

    let header = Elf64Header {
        magic: ELF_MAGIC,
        class: ELFCLASS64,
        data: ELFDATA2LSB,
        version: 1,
        osabi: 0,
        abiversion: 0,
        _pad: [0; 7],
        elf_type: 2,
        machine: EM_X86_64,
        version2: 1,
        entry: crate::memory::layout::USERSPACE_BASE,
        phoff: 64,
        shoff: 0,
        flags: 0,
        ehsize: 64,
        phentsize: 56,
        phnum: 2,
        shentsize: 0,
        shnum: 0,
        shstrndx: 0,
    };
    let executable = Elf64ProgramHeader {
        p_type: SegmentType::Load as u32,
        p_flags: 5,
        p_offset: 176,
        p_vaddr: crate::memory::layout::USERSPACE_BASE,
        p_paddr: 0,
        p_filesz: 4,
        p_memsz: 4096,
        p_align: 4096,
    };
    let corrupt = Elf64ProgramHeader {
        p_type: SegmentType::Load as u32,
        p_flags: 5,
        p_offset: 180,
        p_vaddr: crate::memory::layout::USERSPACE_BASE + 0x20_0000,
        p_paddr: 0,
        p_filesz: 4,
        p_memsz: 4096,
        p_align: 4096,
    };
    let trailing = [0x90, 0x90, 0x90, 0x90];

    let mut bytes = [0u8; 180];
    unsafe {
        core::ptr::copy_nonoverlapping(
            &header as *const Elf64Header as *const u8,
            bytes.as_mut_ptr(),
            core::mem::size_of::<Elf64Header>(),
        );
        core::ptr::copy_nonoverlapping(
            &executable as *const Elf64ProgramHeader as *const u8,
            bytes.as_mut_ptr().add(64),
            core::mem::size_of::<Elf64ProgramHeader>(),
        );
        core::ptr::copy_nonoverlapping(
            &corrupt as *const Elf64ProgramHeader as *const u8,
            bytes.as_mut_ptr().add(120),
            core::mem::size_of::<Elf64ProgramHeader>(),
        );
        core::ptr::copy_nonoverlapping(
            trailing.as_ptr(),
            bytes.as_mut_ptr().add(176),
            trailing.len(),
        );
    }
    bytes
}

// Both virtual addresses stay in PML4[0] for deterministic x86 table custody.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub(crate) fn x86_valid_executable_fixture() -> [u8; 180] {
    use crate::elf::{
        Elf64Header, Elf64ProgramHeader, SegmentType, ELFCLASS64, ELFDATA2LSB, ELF_MAGIC, EM_X86_64,
    };

    let header = Elf64Header {
        magic: ELF_MAGIC,
        class: ELFCLASS64,
        data: ELFDATA2LSB,
        version: 1,
        osabi: 0,
        abiversion: 0,
        _pad: [0; 7],
        elf_type: 2,
        machine: EM_X86_64,
        version2: 1,
        entry: crate::memory::layout::USERSPACE_BASE,
        phoff: 64,
        shoff: 0,
        flags: 0,
        ehsize: 64,
        phentsize: 56,
        phnum: 2,
        shentsize: 0,
        shnum: 0,
        shstrndx: 0,
    };
    let executable = Elf64ProgramHeader {
        p_type: SegmentType::Load as u32,
        p_flags: 5,
        p_offset: 176,
        p_vaddr: crate::memory::layout::USERSPACE_BASE,
        p_paddr: 0,
        p_filesz: 4,
        p_memsz: 4096,
        p_align: 4096,
    };
    let second = Elf64ProgramHeader {
        p_type: SegmentType::Load as u32,
        p_flags: 5,
        p_offset: 176,
        p_vaddr: crate::memory::layout::USERSPACE_BASE + 0x20_0000,
        p_paddr: 0,
        p_filesz: 4,
        p_memsz: 4096,
        p_align: 4096,
    };
    let trailing = [0x90, 0x90, 0x90, 0x90];

    let mut bytes = [0u8; 180];
    unsafe {
        core::ptr::copy_nonoverlapping(
            &header as *const Elf64Header as *const u8,
            bytes.as_mut_ptr(),
            core::mem::size_of::<Elf64Header>(),
        );
        core::ptr::copy_nonoverlapping(
            &executable as *const Elf64ProgramHeader as *const u8,
            bytes.as_mut_ptr().add(64),
            core::mem::size_of::<Elf64ProgramHeader>(),
        );
        core::ptr::copy_nonoverlapping(
            &second as *const Elf64ProgramHeader as *const u8,
            bytes.as_mut_ptr().add(120),
            core::mem::size_of::<Elf64ProgramHeader>(),
        );
        core::ptr::copy_nonoverlapping(
            trailing.as_ptr(),
            bytes.as_mut_ptr().add(176),
            trailing.len(),
        );
    }
    bytes
}

/// O2/G-H: drive the real classified-abandon and non-freeing Drop paths.
#[cfg(feature = "boot_tests")]
pub fn page_table_custody_disposition_gate_test() -> crate::test_framework::registry::TestResult {
    use crate::test_framework::registry::TestResult;

    let start = disposition_gate_counters();

    #[cfg(target_arch = "aarch64")]
    {
        use crate::tracing::providers::teardown;

        // The fixture maps one owned page: a root and its 3 tables below it.
        // `ProcessPageTable::new` also maps the clock page (#3642): one
        // external leaf, recorded and released with the table, whose shared
        // frame the release does not return, and the tables on its path that
        // the fixture's page does not share. The leaf-record tree has one
        // node or chunk per table.
        let clock_leaves = crate::time::user_clock::leaves_per_table();
        let tables = 4 + crate::time::user_clock::tables_beside(CORRUPT_EXECUTABLE_FIRST_PAGE);
        // Two failed execs in a row. Whatever the path makes for each page
        // table and keeps (a frame, a record node) shows in each pass; heap
        // capacity the first pass grows and the second reuses is not custody
        // (the global used count below, printed only, moves with it).
        for label in ["F4", "F4/2"] {
            let used_before = {
                let stats = crate::memory::frame_allocator::memory_stats();
                stats.managed_frames.saturating_sub(
                    crate::memory::frame_allocator::free_list_len_for_gate(),
                )
            };
            let leaf_recorded_before = teardown::LEAF_MAPPINGS_RECORDED.aggregate();
            let leaf_released_before = teardown::LEAF_MAPPINGS_RELEASED.aggregate();
            let leaf_returned_before = teardown::LEAF_FRAMES_RETURNED.aggregate();
            let tables_returned_before = teardown::PT_TABLE_FRAMES_RETURNED.aggregate();
            let roots_retired_before = teardown::PT_ROOTS_RETIRED.aggregate();
            let live_refusals_before = teardown::FRAME_RETURN_REFUSED_LIVE_LEAF.aggregate();
            let custody_refusals_before = teardown::LEAF_CUSTODY_REFUSED.aggregate();
            let unregistered_before = teardown::LEAF_DECREF_UNREGISTERED.aggregate();
            let clock_mapped_before = crate::time::user_clock::mapped_for_gate();
            let (nodes_made_before, nodes_freed_before) = leaf_tree_counts_for_gate();
            // DEV-242(3a): the verdict counts the frames this thread claims in the
            // window (`frame_tally`), not the global used count, which heap
            // growth (#3302) and the VA windows' tables also move.
            let window = match crate::memory::frame_tally::OracleWindow::open() {
                Ok(window) => window,
                Err(reason) => return TestResult::Fail(reason),
            };

            let page_table = match ProcessPageTable::new() {
                Ok(page_table) => page_table,
                Err(_) => return TestResult::Fail("F4: unpublished page-table construction failed"),
            };
            let unpublished_pid = u64::MAX - 2;
            let mut unpublished = match UnpublishedPageTable::new(page_table, unpublished_pid) {
                Ok(unpublished) => unpublished,
                Err(_) => return TestResult::Fail("F4: unpublished page-table custody refused"),
            };
            let corrupt_elf = corrupt_executable_fixture();
            let failed_load = crate::arch_impl::aarch64::elf::load_elf_into_page_table(
                &corrupt_elf,
                unpublished.as_mut(),
            );
            match failed_load {
                Err("Segment data out of bounds") => {}
                _ => {
                    return TestResult::Fail(
                        "F4: corrupt executable did not fail after its first mapping",
                    )
                }
            }
            drop(unpublished);
            let window = window.close();
            window.print(label);

            let used_after = {
                let stats = crate::memory::frame_allocator::memory_stats();
                stats.managed_frames.saturating_sub(
                    crate::memory::frame_allocator::free_list_len_for_gate(),
                )
            };
            let (nodes_made, nodes_freed) = leaf_tree_counts_for_gate();
            let custody_frames = (teardown::PT_TABLE_FRAMES_RETURNED.aggregate() - tables_returned_before)
                + (teardown::LEAF_FRAMES_RETURNED.aggregate() - leaf_returned_before);
            crate::serial_println!(
                "[EXEC_FAILED_RELEASE_ORACLE:aarch64:pass={}:used_before={}:used_after={}:clock_leaves={}:leaf_recorded={}:leaf_released={}:leaf_returned={}:tables_returned={}:roots_retired={}:record_nodes_made={}:record_nodes_freed={}:live_refused={}]",
                label,
                used_before,
                used_after,
                crate::time::user_clock::mapped_for_gate() - clock_mapped_before,
                teardown::LEAF_MAPPINGS_RECORDED.aggregate() - leaf_recorded_before,
                teardown::LEAF_MAPPINGS_RELEASED.aggregate() - leaf_released_before,
                teardown::LEAF_FRAMES_RETURNED.aggregate() - leaf_returned_before,
                teardown::PT_TABLE_FRAMES_RETURNED.aggregate() - tables_returned_before,
                teardown::PT_ROOTS_RETIRED.aggregate() - roots_retired_before,
                nodes_made - nodes_made_before,
                nodes_freed - nodes_freed_before,
                teardown::FRAME_RETURN_REFUSED_LIVE_LEAF.aggregate() - live_refusals_before,
            );
            // The tally saw at least the frames the custody counters returned
            // (anti-vacuity), the window kept 0 of the frames it claimed, and it
            // returned 0 frames it did not claim.
            if !window.kept_nothing()
                || window.reading.foreign.iter().sum::<u64>() != 0
                || window.reading.taken.iter().sum::<u64>() < custody_frames
            {
                return TestResult::Fail("F4: failed exec kept a frame it claimed");
            }
            if crate::time::user_clock::mapped_for_gate() != clock_mapped_before + clock_leaves
                || teardown::LEAF_MAPPINGS_RECORDED.aggregate()
                    != leaf_recorded_before + 1 + clock_leaves
                || teardown::LEAF_MAPPINGS_RELEASED.aggregate()
                    != leaf_released_before + 1 + clock_leaves
                || teardown::LEAF_FRAMES_RETURNED.aggregate() != leaf_returned_before + 1
                || teardown::PT_TABLE_FRAMES_RETURNED.aggregate() != tables_returned_before + tables
                || teardown::PT_ROOTS_RETIRED.aggregate() != roots_retired_before + 1
                || teardown::FRAME_RETURN_REFUSED_LIVE_LEAF.aggregate() != live_refusals_before
                || teardown::LEAF_CUSTODY_REFUSED.aggregate() != custody_refusals_before
                || teardown::LEAF_DECREF_UNREGISTERED.aggregate() != unregistered_before
            {
                return TestResult::Fail("F4: failed exec did not release unpublished custody exactly");
            }
            if nodes_made != nodes_made_before + tables || nodes_freed != nodes_freed_before + tables {
                return TestResult::Fail("F4: failed exec did not free the leaf records it made");
            }
        }

        // F5: a table whose initial mapping fails in `new` is retired by
        // `map_initial`: its root and the tables the mapping took go back,
        // and it is not dropped Undecided with them kept. The injected
        // mapping maps one owned sentinel page beside the clock page, then
        // fails.
        let undecided_before = teardown::PT_ROOT_DROPPED_UNDECIDED.aggregate();
        let roots_retired_before = teardown::PT_ROOTS_RETIRED.aggregate();
        let tables_returned_before = teardown::PT_TABLE_FRAMES_RETURNED.aggregate();
        let leaf_released_before = teardown::LEAF_MAPPINGS_RELEASED.aggregate();
        let leaf_returned_before = teardown::LEAF_FRAMES_RETURNED.aggregate();
        let window = match crate::memory::frame_tally::OracleWindow::open() {
            Ok(window) => window,
            Err(reason) => return TestResult::Fail(reason),
        };
        let page_table = match ProcessPageTable::new() {
            Ok(page_table) => page_table,
            Err(_) => return TestResult::Fail("F5: page-table construction failed"),
        };
        let mut recorded = 0u64;
        let injected = ProcessPageTable::map_initial(page_table, |table| {
            let sentinel = table
                .gate_sentinels(1)
                .and_then(|sentinels| sentinels.into_iter().next())
                .ok_or("F5: no unshared root slot")?;
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(sentinel.address));
            let frame = crate::memory::frame_allocator::allocate_frame()
                .ok_or("F5: sentinel frame allocation failed")?;
            let flags = PageTableFlags::PRESENT
                | PageTableFlags::WRITABLE
                | PageTableFlags::USER_ACCESSIBLE;
            let clock_tables = table.recorded_table_frames_for_gate();
            if let Err(error) = table.map_page(page, frame, flags) {
                crate::memory::frame_allocator::deallocate_frame(frame);
                return Err(error);
            }
            recorded = table.recorded_table_frames_for_gate() as u64;
            // The clock page's tables (in a fresh ARM64 root, the clock's
            // whole 3-table path), then the sentinel's own.
            if clock_tables as u64 != 3 * crate::time::user_clock::leaves_per_table()
                || recorded != (clock_tables + sentinel.table_frames) as u64
            {
                return Err("F5: the fixture's hierarchy was not the derived one");
            }
            Err("F5: injected initial-mapping failure")
        });
        if !matches!(injected, Err("F5: injected initial-mapping failure")) {
            return TestResult::Fail("F5: the injected initial mapping did not fail as injected");
        }
        let window = window.close();
        window.print("F5");
        crate::serial_println!(
            "[INITIAL_MAP_FAILURE_ORACLE:aarch64:recorded={}:tables_returned={}:roots_retired={}:undecided={}:leaf_released={}:leaf_returned={}]",
            recorded,
            teardown::PT_TABLE_FRAMES_RETURNED.aggregate() - tables_returned_before,
            teardown::PT_ROOTS_RETIRED.aggregate() - roots_retired_before,
            teardown::PT_ROOT_DROPPED_UNDECIDED.aggregate() - undecided_before,
            teardown::LEAF_MAPPINGS_RELEASED.aggregate() - leaf_released_before,
            teardown::LEAF_FRAMES_RETURNED.aggregate() - leaf_returned_before,
        );
        if !window.kept_nothing()
            || window.reading.foreign.iter().sum::<u64>() != 0
            || teardown::PT_ROOT_DROPPED_UNDECIDED.aggregate() != undecided_before
            || teardown::PT_ROOTS_RETIRED.aggregate() != roots_retired_before + 1
            || teardown::PT_TABLE_FRAMES_RETURNED.aggregate()
                != tables_returned_before + recorded + 1
            || teardown::LEAF_MAPPINGS_RELEASED.aggregate()
                != leaf_released_before + 1 + clock_leaves
            || teardown::LEAF_FRAMES_RETURNED.aggregate() != leaf_returned_before + 1
        {
            return TestResult::Fail("F5: a failed initial mapping did not retire its table");
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        use crate::tracing::providers::teardown;

        // Compare like-for-like: the shared allocator keeps an empty slab
        // per class even after the last custody object has been freed.
        let used_before = {
            if !crate::memory::kmem::release_slab_caches() {
                return TestResult::Fail("F4/x86: incomplete slab release before mapping");
            }
            crate::memory::frame_allocator::memory_stats().managed_frames
                .saturating_sub(crate::memory::frame_allocator::free_list_len_for_gate())
        };
        let leaf_recorded_before = teardown::LEAF_MAPPINGS_RECORDED.aggregate();
        let leaf_released_before = teardown::LEAF_MAPPINGS_RELEASED.aggregate();
        let leaf_returned_before = teardown::LEAF_FRAMES_RETURNED.aggregate();
        let tables_returned_before = teardown::PT_TABLE_FRAMES_RETURNED.aggregate();
        let roots_retired_before = teardown::PT_ROOTS_RETIRED.aggregate();
        let undecided_before = teardown::PT_ROOT_DROPPED_UNDECIDED.aggregate();
        let mid_retire_before = teardown::PT_ROOT_DROPPED_MID_RETIRE.aggregate();
        let frames_lost_before = teardown::PT_RETIRE_FRAMES_LOST.aggregate();
        let live_refused_before = teardown::FRAME_RETURN_REFUSED_LIVE_LEAF.aggregate();
        let custody_refused_before = teardown::LEAF_CUSTODY_REFUSED.aggregate();
        let decref_unregistered_before = teardown::LEAF_DECREF_UNREGISTERED.aggregate();
        let root_slot_refused_before = teardown::PT_ROOT_SLOT_REFUSED.aggregate();
        let double_before = teardown::FRAME_RETURN_REFUSED_DOUBLE.aggregate();
        let stale_before = teardown::FRAME_RETURN_REFUSED_STALE.aggregate();
        let untracked_before = teardown::FRAME_RETURN_REFUSED_UNTRACKED.aggregate();
        // The clock leaf is external. Its tables count, its shared frame stays.
        let clock_leaves = crate::time::user_clock::leaves_per_table();
        let clock_mapped_before = crate::time::user_clock::mapped_for_gate();
        let (nodes_made_before, nodes_freed_before) = leaf_tree_counts_for_gate();

        let page_table = match ProcessPageTable::new() {
            Ok(page_table) => page_table,
            Err(_) => {
                return TestResult::Fail("F4/x86: unpublished page-table construction failed")
            }
        };
        let unpublished_pid = u64::MAX - 4;
        let mut unpublished = match UnpublishedPageTable::new(page_table, unpublished_pid) {
            Ok(unpublished) => unpublished,
            Err(_) => return TestResult::Fail("F4/x86: unpublished page-table custody refused"),
        };
        let corrupt_elf = x86_corrupt_executable_fixture();
        let failed_load = crate::elf::load_elf_into_page_table(&corrupt_elf, unpublished.as_mut());
        match failed_load {
            Err("Segment data out of bounds") => {}
            _ => {
                return TestResult::Fail(
                    "F4/x86: corrupt executable did not fail after its first mapping",
                )
            }
        }
        if teardown::LEAF_MAPPINGS_RECORDED.aggregate() != leaf_recorded_before + 1 + clock_leaves {
            return TestResult::Fail("F4/x86: corrupt executable failed before it mapped a leaf");
        }
        let recorded_pre = unpublished.recorded_table_frames_for_gate() as u64;
        drop(unpublished);

        let used_after = {
            if !crate::memory::kmem::release_slab_caches() {
                return TestResult::Fail("F4/x86: incomplete slab release after retirement");
            }
            crate::memory::frame_allocator::memory_stats().managed_frames
                .saturating_sub(crate::memory::frame_allocator::free_list_len_for_gate())
        };
        let (nodes_made, nodes_freed) = leaf_tree_counts_for_gate();
        crate::serial_println!(
            "[EXEC_FAILED_RELEASE_ORACLE:x86:used_before={}:used_after={}:recorded_pre={}:leaf_recorded={}:leaf_released={}:leaf_returned={}:tables_returned={}:roots_retired={}:undecided={}:live_refused={}]",
            used_before,
            used_after,
            recorded_pre,
            teardown::LEAF_MAPPINGS_RECORDED.aggregate() - leaf_recorded_before,
            teardown::LEAF_MAPPINGS_RELEASED.aggregate() - leaf_released_before,
            teardown::LEAF_FRAMES_RETURNED.aggregate() - leaf_returned_before,
            teardown::PT_TABLE_FRAMES_RETURNED.aggregate() - tables_returned_before,
            teardown::PT_ROOTS_RETIRED.aggregate() - roots_retired_before,
            teardown::PT_ROOT_DROPPED_UNDECIDED.aggregate() - undecided_before,
            teardown::FRAME_RETURN_REFUSED_LIVE_LEAF.aggregate() - live_refused_before,
        );
        // One leaf-record node or chunk per table, including the root.
        if nodes_made != nodes_made_before + recorded_pre + 1
            || nodes_freed != nodes_freed_before + recorded_pre + 1
        {
            return TestResult::Fail("F4/x86: failed exec did not free the leaf records it made");
        }
        if used_after != used_before
            || crate::time::user_clock::mapped_for_gate() != clock_mapped_before + clock_leaves
            || teardown::LEAF_MAPPINGS_RECORDED.aggregate()
                != leaf_recorded_before + 1 + clock_leaves
            || teardown::LEAF_MAPPINGS_RELEASED.aggregate()
                != leaf_released_before + 1 + clock_leaves
            || teardown::LEAF_FRAMES_RETURNED.aggregate() != leaf_returned_before + 1
            || teardown::PT_TABLE_FRAMES_RETURNED.aggregate()
                != tables_returned_before + recorded_pre + 1
            || teardown::PT_ROOTS_RETIRED.aggregate() != roots_retired_before + 1
            || teardown::PT_ROOT_DROPPED_UNDECIDED.aggregate() != undecided_before
            || teardown::PT_ROOT_DROPPED_MID_RETIRE.aggregate() != mid_retire_before
            || teardown::PT_RETIRE_FRAMES_LOST.aggregate() != frames_lost_before
            || teardown::FRAME_RETURN_REFUSED_LIVE_LEAF.aggregate() != live_refused_before
            || teardown::LEAF_CUSTODY_REFUSED.aggregate() != custody_refused_before
            || teardown::LEAF_DECREF_UNREGISTERED.aggregate() != decref_unregistered_before
            || teardown::PT_ROOT_SLOT_REFUSED.aggregate() != root_slot_refused_before
            || teardown::FRAME_RETURN_REFUSED_DOUBLE.aggregate() != double_before
            || teardown::FRAME_RETURN_REFUSED_STALE.aggregate() != stale_before
            || teardown::FRAME_RETURN_REFUSED_UNTRACKED.aggregate() != untracked_before
        {
            return TestResult::Fail(
                "F4/x86: failed exec did not release unpublished custody exactly",
            );
        }
    }

    let terminated = match ProcessPageTable::new() {
        Ok(page_table) => page_table,
        Err(_) => return TestResult::Fail("G: page-table construction failed"),
    };
    let free_before_abandon = crate::memory::frame_allocator::free_list_len_for_gate();
    let before_abandon = disposition_gate_counters();
    terminated.abandon(AbandonReason::AlreadyTerminated);
    let after_abandon = disposition_gate_counters();
    // Terminated abandonment must leave the root-retirement counter flat across
    // the abandonment itself; earlier oracles in this test may retire roots.
    if after_abandon[3] != start[3] + 1
        || after_abandon[1] != start[1]
        || after_abandon[2] != start[2]
        || after_abandon[4] != start[4]
        || after_abandon[5] != before_abandon[5]
        || crate::memory::frame_allocator::free_list_len_for_gate() != free_before_abandon
    {
        return TestResult::Fail("G: terminated abandonment was not isolated and non-freeing");
    }

    let undecided = match ProcessPageTable::new() {
        Ok(page_table) => page_table,
        Err(_) => return TestResult::Fail("H: page-table construction failed"),
    };
    let free_before_drop = crate::memory::frame_allocator::free_list_len_for_gate();
    drop(undecided);
    let after_drop = disposition_gate_counters();
    // An undecided Drop must also leave the root-retirement counter flat.
    if after_drop[3] != after_abandon[3]
        || after_drop[1] != after_abandon[1]
        || after_drop[2] != after_abandon[2]
        || after_drop[4] != after_abandon[4] + 1
        || after_drop[5] != after_abandon[5]
        || crate::memory::frame_allocator::free_list_len_for_gate() != free_before_drop
    {
        return TestResult::Fail("H: undecided Drop was not isolated and non-freeing");
    }

    // O3 x86 closure direction: recorded custody is consumed by the real
    // bounded retirement primitive, with the root returned last.
    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::frame_allocator::{allocate_frame, deallocate_frame};
        use crate::tracing::providers::teardown;

        let mut retiring = match ProcessPageTable::new() {
            Ok(page_table) => page_table,
            Err(_) => return TestResult::Fail("O3: page-table construction failed"),
        };
        let flags = PageTableFlags::PRESENT
            | PageTableFlags::WRITABLE
            | PageTableFlags::USER_ACCESSIBLE;
        let base_recorded = retiring.recorded_table_frames_for_gate();
        // Its PML4[0] PDPT, and the clock page's tables (#3642) that do not
        // also cover address 0.
        if base_recorded as u64 != 1 + crate::time::user_clock::tables_beside(0) {
            return TestResult::Fail(
                "O3: fresh x86 table did not record exactly its PML4[0] PDPT and clock tables",
            );
        }
        let Some(sentinels) = retiring.gate_sentinels(X86_CUSTODY_SENTINEL_COUNT) else {
            return TestResult::Fail("O3: table offered too few unshared root slots");
        };
        let mut expected_recorded = base_recorded;
        for sentinel in sentinels {
            expected_recorded += sentinel.table_frames;
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(sentinel.address));
            if !retiring.gate_page_is_unmapped(page) {
                return TestResult::Fail("O3: sentinel address was already mapped");
            }
            let frame = match allocate_frame() {
                Some(frame) => frame,
                None => return TestResult::Fail("O3: sentinel leaf allocation failed"),
            };
            if retiring.map_page(page, frame, flags).is_err() {
                deallocate_frame(frame);
                return TestResult::Fail("O3: sentinel mapping failed");
            }
        }
        let recorded = retiring.recorded_table_frames_for_gate();
        if recorded != expected_recorded {
            return TestResult::Fail("O3: x86 recorded hierarchy was not exact");
        }

        // O4: the shared master-kernel subtrees this table inherited are refused
        // fail-closed, and the refusal records no custody for a frame the
        // address space does not own.
        let Some(inherited_address) = retiring.gate_inherited_slot_address() else {
            return TestResult::Fail("O4: table exposed no inherited root slot to refuse");
        };
        let refused_before = teardown::PT_ROOT_SLOT_REFUSED.aggregate();
        let inherited_page =
            Page::<Size4KiB>::containing_address(VirtAddr::new(inherited_address));
        let inherited_frame = match allocate_frame() {
            Some(frame) => frame,
            None => return TestResult::Fail("O4: refusal probe allocation failed"),
        };
        let inherited_refused = retiring
            .map_page(inherited_page, inherited_frame, flags)
            .is_err();
        deallocate_frame(inherited_frame);
        if !inherited_refused
            || teardown::PT_ROOT_SLOT_REFUSED.aggregate() != refused_before + 1
            || retiring.recorded_table_frames_for_gate() != recorded
        {
            return TestResult::Fail("O4: inherited root slot was not refused fail-closed");
        }
        retiring.release_mapped_leaves();
        let returned_before = teardown::PT_TABLE_FRAMES_RETURNED.aggregate();
        let retired_before = teardown::PT_ROOTS_RETIRED.aggregate();
        let lost_before = teardown::PT_RETIRE_FRAMES_LOST.aggregate();
        let requeued_before = teardown::PT_RETIRE_BUDGET_REQUEUED.aggregate();
        let mut budget = RETIRE_FRAME_BUDGET;
        if retiring.retire_bounded(u64::MAX - 3, &mut budget) != RetireProgress::Complete {
            return TestResult::Fail("O3: x86 bounded retirement did not complete");
        }
        let after_retire = disposition_gate_counters();
        if after_retire[2] != after_drop[2]
            || teardown::PT_ROOTS_RETIRED.aggregate() != retired_before + 1
            || teardown::PT_TABLE_FRAMES_RETURNED.aggregate()
                != returned_before + recorded as u64 + 1
            || teardown::PT_RETIRE_FRAMES_LOST.aggregate() != lost_before
            || teardown::PT_RETIRE_BUDGET_REQUEUED.aggregate() != requeued_before
        {
            return TestResult::Fail("O3: x86 custody retirement accounting was not exact");
        }
    }

    TestResult::Pass
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn run_x86_page_table_custody_gate() {
    crate::serial_println!("[TEST:process:page_table_custody_disposition_gate:START]");
    let result = page_table_custody_disposition_gate_test();
    if result.is_pass() {
        crate::serial_println!("[TEST:process:page_table_custody_disposition_gate:PASS]");
    } else {
        crate::serial_println!(
            "[TEST:process:page_table_custody_disposition_gate:FAIL:{:?}]",
            result
        );
    }
    let values = disposition_gate_counters();
    crate::serial_println!(
        "[PT_CUSTODY_COUNTERS:x86:recorded={}:no_proof={}:no_arch={}:terminated={}:undecided={}:retired={}:returned={}:lost={}:requeued={}]",
        values[0], values[1], values[2], values[3], values[4], values[5], values[6], values[7],
        values[8]
    );
    // Deliberate fail-loud boot policy: never let the direct x86 hook continue
    // after a custody oracle failure and emit misleading later boot markers.
    assert!(result.is_pass(), "x86 page-table custody gate failed");
}

/// Switch to a process's page table (ARM64 version)
///
/// On ARM64, this only switches TTBR0_EL1 (userspace page table).
/// Kernel mappings in TTBR1_EL1 remain unchanged.
///
/// # Safety
/// This changes the active page table. The caller must ensure that:
/// - The new page table is valid
/// - This is called from a safe context (e.g., during interrupt return)
#[cfg(target_arch = "aarch64")]
#[allow(dead_code)]
pub unsafe fn switch_to_process_page_table(page_table: &ProcessPageTable) {
    let (current_frame, _) = Cr3::read(); // Reads TTBR0_EL1
    let new_frame = page_table.level_4_frame();

    if current_frame != new_frame {
        log::trace!(
            "ARM64: Switching TTBR0: {:?} -> {:?}",
            current_frame,
            new_frame
        );
        // #786: installing a process root is not just a register write. The
        // syscall return corridor reads the per-CPU TTBR0 shadows and installs
        // `next_cr3` when it is set, so a raw install here would leave the next
        // return to EL0 running on whatever root the shadows still name. The
        // discipline installs and settles both in one place, with the same
        // barriers and TLB invalidation this path used to issue itself.
        //
        // R157/ASID-05: this site used to carry the ASID field forward out of
        // the register it had just read --
        // `| (flags.bits() & 0xFFFF_0000_0000_0000)`. That is the or-only
        // shape `process_root_ttbr0`'s doc comment refuses, spelled with the
        // mask instead of the shift, and `adopt_process_ttbr0` replaced the
        // field anyway. What is handed over now is the root alone.
        // claim-lint:ok: this spelling is the one the tag census in
        // `tests/ttbr0_shadow_reconciliation_structure.rs` cannot see, because
        // the mask literal is also the HHDM base; it was removed rather than
        // left for a predicate that does not reach it.
        let ttbr0_value = new_frame.start_address().as_u64();
        crate::arch_impl::aarch64::ttbr0::adopt_process_ttbr0(ttbr0_value);
        log::debug!("ARM64: TTBR0 switch completed");
    }
}

/// Switch to a process's page table (x86_64 version)
///
/// # Safety
/// This changes the active page table. The caller must ensure that:
/// - The new page table is valid
/// - The kernel mappings are present in the new page table
/// - This is called from a safe context (e.g., during interrupt return)
#[cfg(target_arch = "x86_64")]
#[allow(dead_code)]
pub unsafe fn switch_to_process_page_table(page_table: &ProcessPageTable) {
    let (current_frame, flags) = Cr3::read();
    let new_frame = page_table.level_4_frame();

    if current_frame != new_frame {
        log::debug!(
            "About to switch page table: {:?} -> {:?}",
            current_frame,
            new_frame
        );
        let stack_ptr: u64 = {
            let rsp: u64;
            core::arch::asm!("mov {}, rsp", out(reg) rsp);
            rsp
        };
        log::debug!("Current stack pointer: {:#x}", stack_ptr);

        // Verify that kernel mappings are present in the new page table
        let phys_offset = crate::memory::physical_memory_offset();
        let new_l4_table =
            &*(((phys_offset + new_frame.start_address().as_u64()).as_u64()) as *const PageTable);

        let mut kernel_entries = 0;
        for i in 256..512 {
            if !new_l4_table[i].is_unused() {
                kernel_entries += 1;
            }
        }
        log::debug!(
            "Process page table has {} kernel PML4 entries",
            kernel_entries
        );

        if kernel_entries == 0 {
            log::error!("CRITICAL: Process page table has no kernel mappings! This will cause immediate crash!");
            return;
        }

        log::trace!(
            "Switching page table: {:?} -> {:?}",
            current_frame,
            new_frame
        );
        crate::memory::tlb::note_root_load(new_frame.start_address().as_u64());
        Cr3::write(new_frame, flags);
        // Ensure TLB consistency after page table switch
        super::tlb::flush_after_page_table_switch();
        log::debug!("Page table switch completed successfully with TLB flush");
    }
}

/// Get the kernel's page table frame (the one created by bootloader)
static mut KERNEL_PAGE_TABLE_FRAME: Option<PhysFrame> = None;

/// Get the kernel page table frame
#[allow(dead_code)]
pub fn kernel_page_table_frame() -> PhysFrame {
    unsafe { KERNEL_PAGE_TABLE_FRAME.expect("Kernel page table frame not initialized") }
}

/// Initialize the kernel page table frame
/// This should be called early in boot to save the kernel's page table
pub fn init_kernel_page_table() {
    unsafe {
        let (frame, _) = Cr3::read();
        KERNEL_PAGE_TABLE_FRAME = Some(frame);
        log::info!("Saved kernel page table frame: {:?}", frame);
    }
}

/// Switch back to the kernel page table (ARM64 version)
///
/// On ARM64, kernel mappings are always in TTBR1_EL1, so we don't need to
/// switch anything. This function is essentially a no-op, but we zero out
/// TTBR0 to ensure no stale userspace mappings remain active.
///
/// # Safety
/// Caller must ensure this is called from a safe context
#[cfg(target_arch = "aarch64")]
pub unsafe fn switch_to_kernel_page_table() {
    // On ARM64, TTBR1 always has kernel mappings, so no switch needed.
    // However, we could optionally zero TTBR0 to prevent any accidental
    // userspace access. For now, we just log and do nothing.
    log::trace!("ARM64: switch_to_kernel_page_table - TTBR1 always active");
}

/// Switch back to the kernel page table (x86_64 version)
///
/// # Safety
/// Caller must ensure this is called from a safe context
#[cfg(target_arch = "x86_64")]
pub unsafe fn switch_to_kernel_page_table() {
    // The master kernel PML4 has every kernel mapping, stacks included; the
    // bootloader's KERNEL_PAGE_TABLE_FRAME (0x101000) does not map the kernel
    // stack region at 0xffffc90000000000. Announced once loaded, so a root
    // release need not wait for this CPU (`tlb::load_kernel_root`).
    crate::memory::tlb::load_kernel_root(crate::per_cpu::cpu_id());
}

/// Map a zeroed user stack over `range` of `page_table`. Each page is a
/// fresh frame the table owns: `map_page` takes its leaf reference, and the
/// table's leaf release returns it as it does the table's other user pages. A
/// frame the table refuses goes straight back.
pub(crate) fn map_new_user_stack(
    page_table: &mut ProcessPageTable,
    range: core::ops::Range<u64>,
) -> Result<(), &'static str> {
    if range.is_empty() {
        return Err("Invalid stack address range: stack_bottom >= stack_top");
    }
    let offset = crate::memory::physical_memory_offset();
    let flags =
        PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE;
    for address in range.step_by(4096) {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
        let frame = crate::memory::frame_allocator::allocate_frame_for(FrameOwner::UserStacks)
            .ok_or("Failed to allocate a user stack frame")?;
        // SAFETY: the frame was just allocated and is mapped by no page table
        // yet, and the physical memory map covers allocator RAM.
        unsafe {
            core::ptr::write_bytes(
                (offset + frame.start_address().as_u64()).as_mut_ptr::<u8>(),
                0,
                4096,
            );
        }
        if let Err(error) = page_table.map_page(page, frame, flags) {
            let _ = deallocate_leaf_frame(frame);
            return Err(error);
        }
    }
    Ok(())
}
