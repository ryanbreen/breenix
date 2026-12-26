//! Frame metadata sections (E1 plan, sections 4.2 and 4.3).
//!
//! A 64-byte `FrameMeta` describes a 4 KiB frame. The entries live in
//! 4 KiB metadata pages carved from the boot range set before any heap exists,
//! one page for each 256 KiB of physical address space that holds usable RAM,
//! under a sparse directory: a fixed top of 128 entries inside the map (one
//! per 32 TiB, up to the 52-bit physical address limit), root pages of 512
//! leaf pointers, leaf pages of 512 section descriptors, and descriptors of
//! one pointer per metadata page. Every carved piece is one 4 KiB page, so the
//! build needs no contiguous run. A lookup is the top entry and then four
//! dependent loads, and holes cost nothing below the top.
//! claim-lint:ok: tools/kmem-host-tests/tests/frame_meta.rs sparse_ranges_across_a_terabyte_need_no_large_run.
//!
//! The lease rules are the generation ledger's, unchanged: a claim advances a
//! 30-bit generation, a return must present it, and a refused return leaks the
//! frame rather than risking two owners. A caller that keeps only the frame's
//! number has the present generation read for it (`frame_allocator.rs`), so
//! its late second return, after the frame has a new owner, is not refused
//! (I5 in docs/UNSAFE.md).
//! claim-lint:ok: tools/kmem-host-tests/tests/frame_meta.rs lease_refusals_match_the_old_ledger_seed_5eede103. The buddy's free lists are threaded through the
//! entries (`buddy.rs`), so a return needs no capacity and is always recorded.
//! Blocks of 2^n frames have their own lease, `BlockLease`, with a two-pass
//! return and a split into per-frame leases (4.3).
//!
//! The module has no kernel dependency; the kernel side supplies the locks,
//! the counters and the direct map (`frame_allocator.rs`).

use super::boot_ranges::{RangeError, RangeSet, RangeStorage};
use arm64_boot_contract::phys_memory::PAGE_SIZE;
use core::mem::MaybeUninit;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};

pub const ST_NEVER: u32 = 0;
pub const ST_ALLOCATED: u32 = 1;
pub const ST_FREE: u32 = 2;
/// A frame that shares a metadata page with usable RAM but is not usable RAM
/// itself. `entry` returns `None` for it, so claims and returns refuse it as
/// untracked.
/// claim-lint:ok: tools/kmem-host-tests/tests/frame_meta.rs each_usable_frame_has_one_entry_and_holes_have_none.
const ST_UNTRACKED: u32 = 3;
pub const STATE_MASK: u32 = 0b11;
const GENERATION_MASK: u32 = 0x3fff_ffff;
/// `leaf_refs` of a frame that its owner keeps for good and whose mappings are
/// not counted (`mark_external`).
pub const LEAF_EXTERNAL: u32 = u32::MAX;
const NO_FRAME: u64 = u64::MAX;

/// The state of one 4 KiB frame (4.3). `next` and `slab` are the two words
/// of the plan's `use` union: a free buddy head uses both as its list links;
/// a slab page, and the first frame of a vmap allocation, the second; a page
/// on a page-cache LRU list, both (E3 plan 4.4). The last 32 bytes are the
/// page-cache descriptor fields of E3 plan 4.4, which E1 5.7 reserved.
///
/// Each field is atomic, so a race on one is not undefined behavior. Who may
/// write what, and when, is I3, I4, and I8 in docs/UNSAFE.md.
#[repr(C, align(64))]
pub struct FrameMeta {
    /// Two state bits and a 30-bit generation that each claim raises by one.
    /// After 2^30 claims of the frame it starts again at 0.
    state_gen: AtomicU32,
    /// Mapping references from process page tables, or `LEAF_EXTERNAL`.
    leaf_refs: AtomicU32,
    /// The allocation site of the current generation, or 0 when unknown.
    site: AtomicU16,
    /// The census owner the allocation named, or 0 to classify by site.
    owner: AtomicU8,
    /// `BUDDY_HEAD`, `PCP_CACHED` and `TAIL`, and in `CLASS_MASK` the
    /// mobility class (5.5): the class of the list a free head or cached
    /// frame is on, or the class an allocation asked for.
    flags: AtomicU8,
    /// The buddy order of a free head or of an allocated block.
    order: AtomicU8,
    /// The zone the buddy seeded this frame into (5.2).
    zone: AtomicU8,
    /// The mobility class of the 2 MiB pageblock this frame lies in (5.5),
    /// kept in each of its frames so no separate array is carved.
    block_class: AtomicU8,
    /// The next frame on a free list, or `NO_FRAME`.
    next: AtomicU64,
    /// The descriptor of the slab this frame holds (6.2), or the record of
    /// the vmap allocation whose first page it backs (6.5), or 0. While the
    /// frame is a free buddy head it is the previous head on its list (the
    /// plan's `use` union), and the buddy clears it when it hands the frame
    /// out.
    slab: AtomicU64,
    /// The address of the file cache whose tree holds this frame, while it
    /// holds it or a reclaim scan has it isolated; 0 otherwise (E3 4.4).
    cache: AtomicU64,
    /// The frame's page index in that file.
    index: AtomicU64,
    /// The page-cache flags (`file_map::PG_*`), the LRU bits in the low byte.
    pflags: AtomicU32,
    /// Bumped by each store fault through a shared writable mapping, so a
    /// writeback snapshot can tell whether the page changed after it.
    version: AtomicU32,
    /// The BreenFS generation that holds the page's staged dirty bytes.
    dirty_gen: AtomicU64,
}

/// `flags`: the first frame of a free block on a buddy list.
pub const BUDDY_HEAD: u8 = 1 << 0;
/// `flags`: a free order-0 frame held in a per-CPU page cache (5.4).
pub const PCP_CACHED: u8 = 1 << 1;
/// `flags`: a frame of an allocated block other than its first.
pub const TAIL: u8 = 1 << 2;
const CLASS_SHIFT: u32 = 3;
/// `flags`: the mobility class.
pub const CLASS_MASK: u8 = 0b11 << CLASS_SHIFT;

const _: () = assert!(size_of::<FrameMeta>() == 64);

impl FrameMeta {
    /// The entry of a frame that is not usable RAM.
    pub(super) const fn untracked() -> Self {
        Self {
            state_gen: AtomicU32::new(ST_UNTRACKED),
            leaf_refs: AtomicU32::new(0),
            site: AtomicU16::new(0),
            owner: AtomicU8::new(0),
            flags: AtomicU8::new(0),
            order: AtomicU8::new(0),
            zone: AtomicU8::new(0),
            block_class: AtomicU8::new(0),
            next: AtomicU64::new(NO_FRAME),
            slab: AtomicU64::new(0),
            cache: AtomicU64::new(0),
            index: AtomicU64::new(0),
            pflags: AtomicU32::new(0),
            version: AtomicU32::new(0),
            dirty_gen: AtomicU64::new(0),
        }
    }

    pub fn state(&self) -> u32 {
        self.state_gen.load(Ordering::Acquire) & STATE_MASK
    }

    pub fn generation(&self) -> u32 {
        self.state_gen.load(Ordering::Acquire) >> 2
    }

    pub fn leaf_refs(&self) -> u32 {
        self.leaf_refs.load(Ordering::Acquire)
    }

    pub fn site(&self) -> u16 {
        self.site.load(Ordering::Relaxed)
    }

    pub fn owner(&self) -> u8 {
        self.owner.load(Ordering::Relaxed)
    }

    /// The `BUDDY_HEAD`, `PCP_CACHED` and `TAIL` bits and the class.
    #[inline]
    pub fn flags(&self) -> u8 {
        self.flags.load(Ordering::Acquire)
    }

    /// The mobility class in `flags`, as its number (`buddy::Mobility`).
    #[inline]
    pub fn class(&self) -> u8 {
        (self.flags() & CLASS_MASK) >> CLASS_SHIFT
    }

    /// Set `flags` to `bits` with class `class`. The buddy and the per-CPU
    /// caches write it under their lock; a block's owner writes its tails.
    #[inline]
    pub fn set_flags(&self, bits: u8, class: u8) {
        self.flags.store(bits & !CLASS_MASK | (class << CLASS_SHIFT) & CLASS_MASK, Ordering::Release);
    }

    #[inline]
    pub fn order(&self) -> u8 {
        self.order.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_order(&self, order: u8) {
        self.order.store(order, Ordering::Release);
    }

    #[inline]
    pub fn zone(&self) -> u8 {
        self.zone.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_zone(&self, zone: u8) {
        self.zone.store(zone, Ordering::Relaxed);
    }

    /// The class of this frame's pageblock.
    #[inline]
    pub fn block_class(&self) -> u8 {
        self.block_class.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_block_class(&self, class: u8) {
        self.block_class.store(class, Ordering::Relaxed);
    }

    /// The next frame on a free list, or `u64::MAX`.
    #[inline]
    pub fn link_next(&self) -> u64 {
        self.next.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_link_next(&self, pfn: u64) {
        self.next.store(pfn, Ordering::Relaxed);
    }

    /// The previous head on a buddy list, or `u64::MAX`; the `slab` word.
    #[inline]
    pub fn link_prev(&self) -> u64 {
        self.slab.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_link_prev(&self, pfn: u64) {
        self.slab.store(pfn, Ordering::Relaxed);
    }

    /// Clear both list words, as the frame leaves a free list: an allocated
    /// frame's `slab` word must read 0 until its owner sets it.
    #[inline]
    pub fn clear_links(&self) {
        self.next.store(NO_FRAME, Ordering::Relaxed);
        self.slab.store(0, Ordering::Release);
    }

    /// The descriptor address of the slab this frame holds, or 0.
    #[inline]
    pub fn slab(&self) -> u64 {
        self.slab.load(Ordering::Acquire)
    }

    /// Record the slab this allocated frame holds; 0 clears the record. The
    /// slab layer writes it under its cache lock, before an object of the
    /// slab is handed out, and clears it before the frame is returned.
    #[inline]
    pub fn set_slab(&self, descriptor: u64) {
        self.slab.store(descriptor, Ordering::Release);
    }

    /// The record of the vmap allocation whose first page this frame
    /// backs, or 0: the same word as `slab`, which a vmap frame does not use.
    pub fn vmap_record(&self) -> u64 {
        self.slab.load(Ordering::Acquire)
    }

    /// Record the vmap allocation whose first page this allocated frame
    /// backs; 0 clears it. The vmap layer clears it before the frame's
    /// allocation is freed.
    pub fn set_vmap_record(&self, record: u64) {
        self.slab.store(record, Ordering::Release);
    }

    /// The owning file cache's address, or 0 (E3 plan 4.4).
    #[inline]
    pub fn cache(&self) -> u64 {
        self.cache.load(Ordering::Acquire)
    }

    /// Record the frame's owner and page index as it enters a cache's tree,
    /// with its page flags cleared; `set_cache(0, 0)` as it leaves.
    #[inline]
    pub fn set_cache(&self, cache: u64, index: u64) {
        self.index.store(index, Ordering::Relaxed);
        if cache != 0 {
            self.pflags.store(0, Ordering::Relaxed);
        }
        self.cache.store(cache, Ordering::Release);
    }

    #[inline]
    pub fn page_index(&self) -> u64 {
        self.index.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn pflags(&self) -> u32 {
        self.pflags.load(Ordering::Acquire)
    }

    #[inline]
    pub fn pflags_set(&self, bits: u32) {
        self.pflags.fetch_or(bits, Ordering::AcqRel);
    }

    #[inline]
    pub fn pflags_clear(&self, bits: u32) {
        self.pflags.fetch_and(!bits, Ordering::AcqRel);
    }

    /// Replace the flags with `new` if they hold `current`; else return them.
    #[inline]
    pub fn pflags_exchange(&self, current: u32, new: u32) -> Result<u32, u32> {
        self.pflags.compare_exchange(current, new, Ordering::AcqRel, Ordering::Acquire)
    }

    #[inline]
    pub fn version(&self) -> u32 {
        self.version.load(Ordering::Acquire)
    }

    #[inline]
    pub fn bump_version(&self) {
        self.version.fetch_add(1, Ordering::AcqRel);
    }

    #[inline]
    pub fn dirty_gen(&self) -> u64 {
        self.dirty_gen.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_dirty_gen(&self, generation: u64) {
        self.dirty_gen.store(generation, Ordering::Release);
    }
}

/// Entries in one metadata page, and the frames that page describes.
pub const ENTRIES_PER_PAGE: usize = PAGE_SIZE as usize / size_of::<FrameMeta>();
const ENTRY_BITS: u32 = ENTRIES_PER_PAGE.trailing_zeros();
/// A section is 2^15 frames (128 MiB).
const SECTION_BITS: u32 = 15;
const PAGES_PER_SECTION: usize = 1 << (SECTION_BITS - ENTRY_BITS);
const SECTIONS_PER_LEAF: usize = PAGE_SIZE as usize / size_of::<usize>();
/// A leaf page covers 2^24 frames (64 GiB).
const LEAF_BITS: u32 = SECTION_BITS + SECTIONS_PER_LEAF.trailing_zeros();
const LEAVES_PER_ROOT: usize = PAGE_SIZE as usize / size_of::<usize>();
/// A root page covers 2^33 frames (32 TiB).
const ROOT_BITS: u32 = LEAF_BITS + LEAVES_PER_ROOT.trailing_zeros();
/// Frame numbers below the 52-bit physical address limit, the largest that
/// x86-64 (MAXPHYADDR) and ARMv8 (PARange) define.
const PFN_BITS: u32 = 52 - PAGE_SIZE.trailing_zeros();
const TOP_LEN: usize = 1 << (PFN_BITS - ROOT_BITS);
const DESCRIPTORS_PER_PAGE: usize = PAGE_SIZE as usize / size_of::<Section>();

const _: () = assert!(ENTRIES_PER_PAGE.is_power_of_two() && ENTRY_BITS < SECTION_BITS);
const _: () = assert!(size_of::<Section>() <= PAGE_SIZE as usize);
const _: () = assert!(size_of::<Leaf>() == PAGE_SIZE as usize);
const _: () = assert!(size_of::<Root>() == PAGE_SIZE as usize);

type MetaPage = [FrameMeta; ENTRIES_PER_PAGE];

/// One entry per metadata page of a section; empty where that 256 KiB holds
/// no usable RAM.
#[repr(C)]
struct Section([Option<&'static MetaPage>; PAGES_PER_SECTION]);

#[repr(C)]
struct Leaf([Option<&'static Section>; SECTIONS_PER_LEAF]);

#[repr(C)]
struct Root([Option<&'static Leaf>; LEAVES_PER_ROOT]);

/// What the boot carve spent on metadata, in pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetaStats {
    pub metadata_pages: usize,
    pub sections: usize,
    pub descriptor_pages: usize,
    pub leaf_pages: usize,
    /// Root pages, one per 32 TiB that holds usable RAM.
    pub root_pages: usize,
    /// Pages the last carve took beyond what the final range set needs: at
    /// most one for each of the four levels a carved page can empty.
    pub spare_pages: usize,
}

impl MetaStats {
    pub fn carved_pages(&self) -> usize {
        self.metadata_pages + self.descriptor_pages + self.leaf_pages + self.root_pages
            + self.spare_pages
    }
}

/// The sparse metadata directory. `build` makes it on the boot CPU, and the
/// shared references it is made of let nothing write it afterwards; the
/// entries themselves are atomics.
pub struct FrameMetaMap {
    top: [Option<&'static Root>; TOP_LEN],
    stats: MetaStats,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReturnOutcome {
    Returned,
    RefusedDoubleRelease,
    RefusedStale,
    RefusedNeverAllocated,
    RefusedUntracked,
    RefusedLiveLeaf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClaimError {
    /// The frame is allocated to another owner.
    Allocated,
    /// The frame is free but still mapped.
    LiveLeaf,
    /// The frame has no metadata.
    Untracked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeafMappingClass {
    Owned,
    External,
}

/// What `leaf_count` did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeafStep {
    /// One reference was counted; `leaf_confirm` finishes the acquire.
    Counted,
    /// The frame is external memory; the count did not change.
    External,
}

/// A mapping acquire between its steps (`leaf_observe`, `leaf_count`,
/// `leaf_confirm`): the frame and the allocated state word `leaf_observe` read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LeafTicket {
    pfn: u64,
    observed: u32,
}

/// A frame return between its two steps (`free_begin`, `free_finish`): the
/// frame and the allocated state word the return started from. Neither
/// `Copy` nor `Clone`, so each begin has one finish.
#[derive(Debug)]
pub struct FreeStep {
    pfn: u64,
    observed: u32,
}

/// The authority to return one allocated block of 2^order frames (4.3): the
/// head pfn, the order and the head's generation. It is neither `Copy` nor
/// `Clone`, and `return_block` and `split_block` take it by value, so one
/// lease authorises exactly one of them.
#[derive(Debug, PartialEq, Eq)]
pub struct BlockLease {
    pfn: u64,
    order: u8,
    generation: u32,
}

impl BlockLease {
    pub fn pfn(&self) -> u64 {
        self.pfn
    }

    pub fn order(&self) -> u8 {
        self.order
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// A lease built from recorded values, as a forged or retained copy
    /// would be; for the tests of the refusals only.
    #[cfg(test)]
    pub fn forged(pfn: u64, order: u8, generation: u32) -> Self {
        Self { pfn, order, generation }
    }
}

/// A block return whose first pass found 0 reasons to refuse (`check_block`);
/// `transition_block` moves its frames.
#[derive(Debug)]
pub struct CheckedBlock {
    lease: BlockLease,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decref {
    /// That was the last mapping: the owner may return the frame.
    Last,
    Remaining,
    External,
    /// Untracked, not live, or no mapping to drop.
    Refused,
}

impl FrameMetaMap {
    pub const fn empty() -> Self {
        Self { top: [None; TOP_LEN], stats: MetaStats {
            metadata_pages: 0, sections: 0, descriptor_pages: 0, leaf_pages: 0, root_pages: 0,
            spare_pages: 0,
        } }
    }

    pub fn stats(&self) -> MetaStats {
        self.stats
    }

    /// The entry of a usable frame, if the frame is usable RAM.
    /// claim-lint:ok: tools/kmem-host-tests/tests/frame_meta.rs each_usable_frame_has_one_entry_and_holes_have_none.
    #[inline]
    pub fn entry(&self, pfn: u64) -> Option<&FrameMeta> {
        let root = (*self.top.get(usize::try_from(pfn >> ROOT_BITS).ok()?)?)?;
        let leaf = root.0[(pfn >> LEAF_BITS) as usize & (LEAVES_PER_ROOT - 1)]?;
        let section = leaf.0[(pfn >> SECTION_BITS) as usize & (SECTIONS_PER_LEAF - 1)]?;
        let page = section.0[(pfn >> ENTRY_BITS) as usize & (PAGES_PER_SECTION - 1)]?;
        let meta = &page[pfn as usize & (ENTRIES_PER_PAGE - 1)];
        (meta.state_gen.load(Ordering::Relaxed) & STATE_MASK != ST_UNTRACKED).then_some(meta)
    }

    /// Visit the usable frames' entries in ascending frame order.
    pub fn for_each(&self, mut visit: impl FnMut(u64, &FrameMeta)) {
        for (t, root) in filled(&self.top) {
            for (l, leaf) in filled(&root.0) {
                for (s, section) in filled(&leaf.0) {
                    for (p, page) in filled(&section.0) {
                        let base = t << ROOT_BITS | l << LEAF_BITS | s << SECTION_BITS | p << ENTRY_BITS;
                        for (e, meta) in page.iter().enumerate() {
                            if meta.state_gen.load(Ordering::Relaxed) & STATE_MASK != ST_UNTRACKED {
                                visit(base | e as u64, meta);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Claim a never-allocated or free frame: advance its generation and
    /// record who allocated it. Returns the new generation.
    pub fn claim(&self, pfn: u64, site: u16, owner: u8) -> Result<u32, ClaimError> {
        let meta = self.entry(pfn).ok_or(ClaimError::Untracked)?;
        loop {
            let observed = meta.state_gen.load(Ordering::Acquire);
            match observed & STATE_MASK {
                ST_NEVER | ST_FREE => {
                    if meta.leaf_refs.load(Ordering::Acquire) != 0 {
                        return Err(ClaimError::LiveLeaf);
                    }
                    let generation = (observed >> 2).wrapping_add(1) & GENERATION_MASK;
                    let allocated = (generation << 2) | ST_ALLOCATED;
                    if meta
                        .state_gen
                        .compare_exchange(observed, allocated, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        meta.site.store(site, Ordering::Relaxed);
                        meta.owner.store(owner, Ordering::Relaxed);
                        return Ok(generation);
                    }
                }
                ST_ALLOCATED => return Err(ClaimError::Allocated),
                _ => return Err(ClaimError::Untracked),
            }
        }
    }

    /// The generation a frame carries now, or 0 for a frame with no entry.
    pub fn current_generation(&self, pfn: u64) -> u32 {
        self.entry(pfn).map_or(0, FrameMeta::generation)
    }

    /// Move an allocated frame to free, if `generation` is its current one and
    /// no mapping holds it. The caller puts a returned frame on its free list.
    ///
    /// A frame of an allocated block (`TAIL`, or a head of order above 0) is
    /// refused as stale: only the block's lease returns it (`return_block`),
    /// or `split_block` first turns it into a frame of its own.
    pub fn retire(&self, pfn: u64, generation: u32) -> ReturnOutcome {
        let Some(meta) = self.entry(pfn) else {
            return ReturnOutcome::RefusedUntracked;
        };
        if meta.state() == ST_ALLOCATED && (meta.flags() & TAIL != 0 || meta.order() != 0) {
            return ReturnOutcome::RefusedStale;
        }
        match self.free_begin(pfn, Some(generation)) {
            Ok(step) => self.free_finish(step),
            Err(refused) => refused,
        }
    }

    /// A frame return's first step: the checks, then the state word moves
    /// from allocated to free. With `generation`, `retire`'s checks: the
    /// frame was allocated, at that generation, and is not free already.
    /// Without, `transition_block`'s: the frame is allocated. Either way a
    /// frame with mapping references is refused.
    ///
    /// The return and a mapping acquire each write their own word and then
    /// read the other's, the four operations `SeqCst`: this step writes the state word
    /// and `free_finish` reads `leaf_refs`; `leaf_count` writes `leaf_refs`
    /// and `leaf_confirm` reads the state word. So at least one side reads what
    /// the other wrote or a later value (A4 in docs/UNSAFE.md): the acquire
    /// backs out of a free frame, or the return finds the
    /// reference and moves the frame back (the store-then-load pattern of Dekker's
    /// mutual exclusion, Dijkstra EWD123, 1965; Lamport 1979 defines the
    /// sequential-consistency order it needs).
    ///
    /// Until `free_finish` the frame reads free although its owner may keep
    /// it, and a claim would succeed. It is on no free list then, and only
    /// a frame just taken off one is claimed (I3).
    pub fn free_begin(&self, pfn: u64, generation: Option<u32>) -> Result<FreeStep, ReturnOutcome> {
        let meta = self.entry(pfn).ok_or(ReturnOutcome::RefusedUntracked)?;
        loop {
            let observed = meta.state_gen.load(Ordering::Acquire);
            if let Some(generation) = generation {
                if observed & STATE_MASK == ST_NEVER {
                    return Err(ReturnOutcome::RefusedNeverAllocated);
                }
                if observed >> 2 != generation {
                    return Err(ReturnOutcome::RefusedStale);
                }
                match observed & STATE_MASK {
                    ST_ALLOCATED => {}
                    ST_FREE => return Err(ReturnOutcome::RefusedDoubleRelease),
                    _ => return Err(ReturnOutcome::RefusedUntracked),
                }
            } else if observed & STATE_MASK != ST_ALLOCATED {
                return Err(ReturnOutcome::RefusedStale);
            }
            if meta.leaf_refs.load(Ordering::Acquire) != 0 {
                return Err(ReturnOutcome::RefusedLiveLeaf);
            }
            let free = (observed & !STATE_MASK) | ST_FREE;
            if meta.state_gen.compare_exchange(observed, free, Ordering::SeqCst, Ordering::Acquire).is_ok() {
                return Ok(FreeStep { pfn, observed });
            }
        }
    }

    /// A frame return's second step: re-read `leaf_refs` after the state
    /// word moved. 0 references returns the frame. A reference an acquire
    /// counted in between moves the frame back to its allocated word, with
    /// its generation, and is read again: still counted, the return is
    /// refused and the frame stays with its owner; backed out, the frame
    /// moves to free again. A frame whose free word changed under it, which
    /// only a claim of a frame on no list could do, is refused as stale and
    /// leaks.
    pub fn free_finish(&self, step: FreeStep) -> ReturnOutcome {
        let Some(meta) = self.entry(step.pfn) else {
            return ReturnOutcome::RefusedUntracked;
        };
        let free = (step.observed & !STATE_MASK) | ST_FREE;
        loop {
            if meta.leaf_refs.load(Ordering::SeqCst) == 0 {
                return ReturnOutcome::Returned;
            }
            if meta.state_gen.compare_exchange(free, step.observed, Ordering::SeqCst, Ordering::Acquire).is_err() {
                return ReturnOutcome::RefusedStale;
            }
            if meta.leaf_refs.load(Ordering::SeqCst) != 0 {
                return ReturnOutcome::RefusedLiveLeaf;
            }
            if meta.state_gen.compare_exchange(step.observed, free, Ordering::SeqCst, Ordering::Acquire).is_err() {
                return ReturnOutcome::RefusedStale;
            }
        }
    }

    /// Derive one mapping reference from allocator state before its
    /// descriptor is published. The caller rolls it back if mapping fails.
    pub fn acquire_leaf(&self, pfn: u64) -> Result<LeafMappingClass, &'static str> {
        let ticket = self.leaf_observe(pfn)?;
        let step = self.leaf_count(&ticket)?;
        self.leaf_confirm(ticket, step)
    }

    /// `acquire_leaf`'s first step: the frame is allocated, and its state
    /// word is recorded in the ticket.
    pub fn leaf_observe(&self, pfn: u64) -> Result<LeafTicket, &'static str> {
        let Some(meta) = self.entry(pfn) else {
            return Err("leaf frame is neither allocator-owned nor registered external memory");
        };
        let observed = meta.state_gen.load(Ordering::Acquire);
        if observed & STATE_MASK != ST_ALLOCATED {
            return Err("leaf frame is not allocator-owned and live");
        }
        Ok(LeafTicket { pfn, observed })
    }

    /// `acquire_leaf`'s second step: raise `leaf_refs`, unless the frame is
    /// external memory.
    pub fn leaf_count(&self, ticket: &LeafTicket) -> Result<LeafStep, &'static str> {
        let meta = self.entry(ticket.pfn).ok_or("leaf frame lost its metadata")?;
        loop {
            let refs = meta.leaf_refs.load(Ordering::Acquire);
            if refs == LEAF_EXTERNAL {
                return Ok(LeafStep::External);
            }
            if refs == LEAF_EXTERNAL - 1 {
                return Err("leaf mapping reference count exhausted");
            }
            if meta.leaf_refs.compare_exchange(refs, refs + 1, Ordering::SeqCst, Ordering::Acquire).is_ok() {
                return Ok(LeafStep::Counted);
            }
        }
    }

    /// `acquire_leaf`'s last step: the state word must still be the exact
    /// allocated word `leaf_observe` read, generation included. A return
    /// that moved the frame to free, or a return and a new claim that gave
    /// it to another owner, fails the acquire, and a counted reference is
    /// backed out. An external mark is trusted only at the same generation.
    pub fn leaf_confirm(&self, ticket: LeafTicket, step: LeafStep) -> Result<LeafMappingClass, &'static str> {
        let meta = self.entry(ticket.pfn).ok_or("leaf frame lost its metadata")?;
        let same = meta.state_gen.load(Ordering::SeqCst) == ticket.observed;
        match (step, same) {
            (LeafStep::External, true) => Ok(LeafMappingClass::External),
            (LeafStep::Counted, true) => Ok(LeafMappingClass::Owned),
            (LeafStep::External, false) => Err("leaf frame changed allocator state during classification"),
            (LeafStep::Counted, false) => {
                meta.leaf_refs.fetch_sub(1, Ordering::AcqRel);
                Err("leaf frame changed allocator state during classification")
            }
        }
    }

    /// Release one mapping reference. Untracked, external and non-live
    /// frames fail closed: this operation returns `Refused` or `External`.
    /// claim-lint:ok: tools/kmem-host-tests/tests/frame_meta.rs lease_refusals_match_the_old_ledger_seed_5eede103.
    pub fn decref_leaf(&self, pfn: u64) -> Decref {
        let Some(meta) = self.entry(pfn) else {
            return Decref::Refused;
        };
        if meta.state() != ST_ALLOCATED {
            return Decref::Refused;
        }
        loop {
            let refs = meta.leaf_refs.load(Ordering::Acquire);
            if refs == LEAF_EXTERNAL {
                return Decref::External;
            }
            if refs == 0 {
                return Decref::Refused;
            }
            if meta
                .leaf_refs
                .compare_exchange(refs, refs - 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return if refs == 1 { Decref::Last } else { Decref::Remaining };
            }
        }
    }

    /// The mapping count of a frame, or 0 for one with no entry.
    pub fn leaf_refs(&self, pfn: u64) -> u32 {
        self.entry(pfn).map_or(0, FrameMeta::leaf_refs)
    }

    /// Mark a live frame that nothing maps as one whose mappings are not
    /// counted. Nothing takes the mark away, so the frame is never given back
    /// (I9 in docs/UNSAFE.md): a return could not know about a mapping, or
    /// about one that `acquire_leaf` has allowed and that is not in its table
    /// yet. `Ok(false)` means the frame is not allocator memory.
    pub fn mark_external(&self, pfn: u64) -> Result<bool, &'static str> {
        let Some(meta) = self.entry(pfn) else {
            return Ok(false);
        };
        if meta.state() != ST_ALLOCATED {
            return Err("external leaf frame is not allocator-owned and live");
        }
        loop {
            let refs = meta.leaf_refs.load(Ordering::Acquire);
            if refs == LEAF_EXTERNAL {
                return Ok(true);
            }
            if refs != 0 {
                return Err("external leaf frame already has owned mappings");
            }
            if meta
                .leaf_refs
                .compare_exchange(0, LEAF_EXTERNAL, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(true);
            }
        }
    }

    /// Claim the 2^order frames of a block the buddy handed out at `pfn`,
    /// frame by frame, each frame's generation advancing (4.3). The tails
    /// are marked `TAIL` with the block's order and class.
    ///
    /// When frame `index` refuses its claim (it is live, mapped or
    /// untracked), the frames claimed before it are moved back to free with
    /// their order cleared, and `Err((index, why))` is returned: the caller gives
    /// each frame but that one back to the buddy, and the refused one leaks.
    pub fn claim_block(&self, pfn: u64, order: u8, site: u16, owner: u8, class: u8) -> Result<BlockLease, (u64, ClaimError)> {
        let frames = 1u64 << order;
        let mut generation = 0;
        for index in 0..frames {
            match self.claim(pfn + index, site, owner) {
                Ok(claimed) => {
                    let meta = self.entry(pfn + index).ok_or((index, ClaimError::Untracked))?;
                    if index == 0 {
                        generation = claimed;
                        meta.set_flags(0, class);
                    } else {
                        meta.set_flags(TAIL, class);
                    }
                    meta.set_order(order);
                }
                Err(error) => {
                    for back in 0..index {
                        if let Some(meta) = self.entry(pfn + back) {
                            meta.set_flags(0, class);
                            meta.set_order(0);
                            let _ = self.retire(pfn + back, meta.generation());
                        }
                    }
                    return Err((index, error));
                }
            }
        }
        Ok(BlockLease { pfn, order, generation })
    }

    /// The first pass of a block return (4.3), with no writes: the head's
    /// generation matches; each tail is allocated, `TAIL`, with the lease's
    /// order; and each frame's `leaf_refs` is 0. A refusal consumes the
    /// lease: the block leaks.
    pub fn check_block(&self, lease: BlockLease) -> Result<CheckedBlock, ReturnOutcome> {
        let head = self.entry(lease.pfn).ok_or(ReturnOutcome::RefusedUntracked)?;
        let observed = head.state_gen.load(Ordering::Acquire);
        match observed & STATE_MASK {
            ST_NEVER => return Err(ReturnOutcome::RefusedNeverAllocated),
            ST_FREE if observed >> 2 == lease.generation => return Err(ReturnOutcome::RefusedDoubleRelease),
            _ => {}
        }
        if observed >> 2 != lease.generation
            || observed & STATE_MASK != ST_ALLOCATED
            || head.flags() & TAIL != 0
            || head.order() != lease.order
        {
            return Err(ReturnOutcome::RefusedStale);
        }
        for index in 0..1u64 << lease.order {
            let meta = self.entry(lease.pfn + index).ok_or(ReturnOutcome::RefusedUntracked)?;
            if index != 0
                && (meta.state() != ST_ALLOCATED || meta.flags() & TAIL == 0 || meta.order() != lease.order)
            {
                return Err(ReturnOutcome::RefusedStale);
            }
            if meta.leaf_refs() != 0 {
                return Err(ReturnOutcome::RefusedLiveLeaf);
            }
        }
        Ok(CheckedBlock { lease })
    }

    /// The second pass (4.3): each frame by `retire`'s per-frame steps
    /// (`free_begin`, `free_finish`). On the first frame refused the block
    /// leaks whole: the frames already moved stay free with no list flag, so
    /// a later return of one is a double release and 0 of them are reused.
    /// `Ok` gives the block for the buddy to insert.
    pub fn transition_block(&self, checked: CheckedBlock) -> Result<(u64, u8), ReturnOutcome> {
        let BlockLease { pfn, order, .. } = checked.lease;
        for index in 0..1u64 << order {
            let meta = self.entry(pfn + index).ok_or(ReturnOutcome::RefusedUntracked)?;
            match self.free_finish(self.free_begin(pfn + index, None)?) {
                ReturnOutcome::Returned => {}
                refused => return Err(refused),
            }
            meta.set_flags(0, meta.class());
            meta.set_order(0);
        }
        Ok((pfn, order))
    }

    /// Return a whole block: `check_block`, then `transition_block`.
    pub fn return_block(&self, lease: BlockLease) -> Result<(u64, u8), ReturnOutcome> {
        self.transition_block(self.check_block(lease)?)
    }

    /// Turn a block lease into one lease per frame (4.3), for a caller that
    /// frees pages one at a time. Each frame's `TAIL` and order are cleared
    /// and the head's generation advances, so a retained or forged copy of
    /// the block lease fails `check_block`'s generation and `TAIL` checks.
    /// `each` gets each frame's pfn and current generation. This needs no
    /// zone lock. The buddy reads these frames too, their flags to find a free
    /// neighbor and their class to count a pageblock (`maybe_retag`), but it
    /// writes only their `block_class`; and no store here sets `BUDDY_HEAD` or
    /// changes the class.
    pub fn split_block(&self, lease: BlockLease, mut each: impl FnMut(u64, u32)) -> Result<(), ReturnOutcome> {
        let head = self.entry(lease.pfn).ok_or(ReturnOutcome::RefusedUntracked)?;
        let observed = head.state_gen.load(Ordering::Acquire);
        if observed >> 2 != lease.generation || observed & STATE_MASK != ST_ALLOCATED || head.order() != lease.order {
            return Err(ReturnOutcome::RefusedStale);
        }
        let advanced = ((((observed >> 2) + 1) & GENERATION_MASK) << 2) | ST_ALLOCATED;
        head.state_gen
            .compare_exchange(observed, advanced, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ReturnOutcome::RefusedStale)?;
        for index in 0..1u64 << lease.order {
            let meta = self.entry(lease.pfn + index).ok_or(ReturnOutcome::RefusedUntracked)?;
            meta.set_flags(0, meta.class());
            meta.set_order(0);
            each(lease.pfn + index, meta.generation());
        }
        Ok(())
    }
}

/// The tables in use among `slots`, each with its place.
fn filled<'a, T>(slots: &'a [Option<&'static T>]) -> impl Iterator<Item = (u64, &'static T)> + 'a {
    slots.iter().enumerate().filter_map(|(place, slot)| Some((place as u64, (*slot)?)))
}

/// Carved pages not yet given a place in the directory, linked through
/// their first word.
struct Pool {
    head: Option<NonNull<u8>>,
    count: usize,
}

impl Pool {
    /// Add the page that `build` just carved, at the address `storage_page`
    /// gave for it.
    fn put(&mut self, page: NonNull<u8>) {
        // SAFETY: [A1 A2 I1 I10] a carved page is the pool's alone, and its
        // first word can hold the link.
        unsafe { page.cast::<Option<NonNull<u8>>>().write(self.head) };
        self.head = Some(page);
        self.count += 1;
    }

    /// A page for one `T`, for good, which the caller writes.
    fn take<T>(&mut self) -> Result<&'static mut MaybeUninit<T>, RangeError> {
        const { assert!(size_of::<T>() <= PAGE_SIZE as usize && align_of::<T>() <= PAGE_SIZE as usize) };
        let page = self.head.ok_or(RangeError::NoFit)?;
        // SAFETY: [A1 A2 I1 I10] `put` wrote the link, this takes the page off
        // the list, and the reference is the only one made to it.
        let (next, page) = unsafe {
            (page.cast::<Option<NonNull<u8>>>().read(), &mut *page.cast::<MaybeUninit<T>>().as_ptr())
        };
        self.head = next;
        self.count -= 1;
        Ok(page)
    }
}

/// The directory while `build` writes it. The frames come in ascending order,
/// so one table of each level is open at a time, and only this holds it. A
/// table that is done goes into its parent as a shared reference.
struct Builder {
    top: [Option<&'static Root>; TOP_LEN],
    root: Option<(u64, &'static mut Root)>,
    leaf: Option<(u64, &'static mut Leaf)>,
    section: Option<(u64, &'static mut Section)>,
    page: Option<(u64, &'static mut MetaPage)>,
    /// The descriptors left in the page they were last taken from.
    descriptors: core::slice::IterMut<'static, Section>,
    pool: Pool,
    stats: MetaStats,
}

impl Builder {
    /// Shut each open table that does not hold the frame `next`, the lowest
    /// level first; without `next`, all of them.
    fn shut(&mut self, next: Option<u64>) {
        let done = |bits: u32, number: u64| next.is_none_or(|pfn| pfn >> bits != number);
        if let Some((number, page)) = self.page.take_if(|page| done(ENTRY_BITS, page.0)) {
            let (_, section) = self.section.as_mut().expect("an open metadata page has an open section");
            section.0[number as usize & (PAGES_PER_SECTION - 1)] = Some(page);
        }
        if let Some((number, section)) = self.section.take_if(|section| done(SECTION_BITS, section.0)) {
            let (_, leaf) = self.leaf.as_mut().expect("an open section has an open leaf page");
            leaf.0[number as usize & (SECTIONS_PER_LEAF - 1)] = Some(section);
        }
        if let Some((number, leaf)) = self.leaf.take_if(|leaf| done(LEAF_BITS, leaf.0)) {
            let (_, root) = self.root.as_mut().expect("an open leaf page has an open root page");
            root.0[number as usize & (LEAVES_PER_ROOT - 1)] = Some(leaf);
        }
        if let Some((number, root)) = self.root.take_if(|root| done(ROOT_BITS, root.0)) {
            self.top[number as usize] = Some(root);
        }
    }

    /// The metadata page of the frame `pfn`, with the tables above it.
    fn open(&mut self, pfn: u64) -> Result<&mut MetaPage, RangeError> {
        self.shut(Some(pfn));
        if self.root.is_none() {
            self.root = Some((pfn >> ROOT_BITS, self.pool.take()?.write(Root([None; LEAVES_PER_ROOT]))));
            self.stats.root_pages += 1;
        }
        if self.leaf.is_none() {
            self.leaf = Some((pfn >> LEAF_BITS, self.pool.take()?.write(Leaf([None; SECTIONS_PER_LEAF]))));
            self.stats.leaf_pages += 1;
        }
        if self.section.is_none() {
            if self.descriptors.len() == 0 {
                const EMPTY: Section = Section([None; PAGES_PER_SECTION]);
                self.descriptors = self.pool.take()?.write([EMPTY; DESCRIPTORS_PER_PAGE]).iter_mut();
                self.stats.descriptor_pages += 1;
            }
            let section = self.descriptors.next().ok_or(RangeError::NoFit)?;
            self.section = Some((pfn >> SECTION_BITS, section));
            self.stats.sections += 1;
        }
        let page = match self.page.take() {
            Some((_, page)) => page,
            None => {
                self.stats.metadata_pages += 1;
                self.pool.take()?.write([const { FrameMeta::untracked() }; ENTRIES_PER_PAGE])
            }
        };
        Ok(&mut *self.page.insert((pfn >> ENTRY_BITS, page)).1)
    }
}

/// The directory a range set needs.
#[derive(Default)]
struct Shape {
    pages: usize,
    sections: usize,
    leaves: usize,
    roots: usize,
}

impl Shape {
    fn carved_pages(&self) -> usize {
        self.pages + self.sections.div_ceil(DESCRIPTORS_PER_PAGE) + self.leaves + self.roots
    }
}

fn distinct(count: &mut usize, last: &mut Option<u64>, first: u64, end: u64) {
    *count += (end - first + 1) as usize - usize::from(*last == Some(first));
    *last = Some(end);
}

fn shape(set: &RangeSet) -> Result<Shape, RangeError> {
    let mut shape = Shape::default();
    let (mut page, mut section, mut leaf, mut root) = (None, None, None, None);
    for range in set.iter() {
        let (first, last) = (range.start / PAGE_SIZE, range.end / PAGE_SIZE - 1);
        if last >> ROOT_BITS >= TOP_LEN as u64 {
            return Err(RangeError::AboveAddressLimit);
        }
        distinct(&mut shape.pages, &mut page, first >> ENTRY_BITS, last >> ENTRY_BITS);
        distinct(&mut shape.sections, &mut section, first >> SECTION_BITS, last >> SECTION_BITS);
        distinct(&mut shape.leaves, &mut leaf, first >> LEAF_BITS, last >> LEAF_BITS);
        distinct(&mut shape.roots, &mut root, first >> ROOT_BITS, last >> ROOT_BITS);
    }
    Ok(shape)
}

/// Carve the metadata for the frames of `set` out of `set` itself and build
/// the directory over what remains. Each page is carved from RAM that
/// `storage` maps writable; a frame carved for metadata has no entry.
pub fn build(set: &mut RangeSet, storage: &impl RangeStorage) -> Result<FrameMetaMap, RangeError> {
    // Carve everything first: the walk below then sees the final set. A carve
    // that empties a span, section, leaf or root lowers what the set needs, so
    // the pool grows until it covers the set as it is now. One carved page
    // lowers the need by at most 4, so a batch of a fifth of the shortfall
    // takes at most 4 pages beyond the final need.
    let mut pool = Pool { head: None, count: 0 };
    loop {
        let need = shape(set)?.carved_pages();
        if pool.count >= need {
            break;
        }
        for _ in 0..(need - pool.count).div_ceil(5) {
            let phys = set.carve(PAGE_SIZE, PAGE_SIZE, u64::MAX)?.start;
            pool.put(storage.storage_page(phys).ok_or(RangeError::NoMappedStorage)?);
        }
    }

    let mut builder = Builder {
        top: [None; TOP_LEN],
        root: None,
        leaf: None,
        section: None,
        page: None,
        descriptors: Default::default(),
        pool,
        stats: MetaStats::default(),
    };
    for range in set.iter() {
        let (first, last) = (range.start / PAGE_SIZE, range.end / PAGE_SIZE - 1);
        for chunk in first >> ENTRY_BITS..=last >> ENTRY_BITS {
            let pfn = chunk << ENTRY_BITS;
            let low = first.max(pfn) - pfn;
            let high = last.min(pfn + ENTRIES_PER_PAGE as u64 - 1) - pfn;
            for meta in &mut builder.open(pfn)?[low as usize..=high as usize] {
                *meta.state_gen.get_mut() = ST_NEVER;
            }
        }
    }
    builder.shut(None);
    let Builder { top, mut stats, pool, .. } = builder;
    stats.spare_pages = pool.count;
    Ok(FrameMetaMap { top, stats })
}

#[cfg(kani)]
#[path = "../../../tools/frame-proofs/src/meta.rs"]
mod proofs;
