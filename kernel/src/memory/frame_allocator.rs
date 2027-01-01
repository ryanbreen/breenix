//! The physical frame allocator (E1 plan 5): the frame metadata carved at
//! boot (4.2, 4.3), a buddy allocator per zone with mobility pageblocks and
//! watermarks (`buddy.rs`, `zone.rs`), and per-CPU page caches in front of
//! it (`page_cache_cpu.rs`). This file is the kernel's glue: the locks, the
//! interrupt masking, the CPU's identity, the seeding from the boot ranges,
//! the leases, and the census.
#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::{FrameAllocator, PhysAddr, PhysFrame, Size4KiB};
use super::boot_ranges::RangeSet;
use super::buddy::Mobility;
use super::frame_meta::{BlockLease, ClaimError, Decref, FrameMeta, FrameMetaMap, LEAF_EXTERNAL, ST_ALLOCATED};
pub(crate) use super::frame_meta::{LeafMappingClass, ReturnOutcome};
use super::kmem_core::{AllocError, Ctx};
use super::page_cache_cpu::{self, CacheSlots, PageCache};
use super::zone::{self, Want, Zone, ZoneLocks, DMA32, NORMAL, ZONES};
use crate::task::scheduler::pressure::{Delay, Stall};
#[cfg(target_arch = "x86_64")]
use bootloader_api::info::{MemoryRegionKind, MemoryRegions};
use core::panic::Location;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU8, Ordering};
use spin::Mutex;
#[cfg(target_arch = "x86_64")]
use x86_64::structures::paging::{FrameAllocator, PhysFrame, Size4KiB};
#[cfg(target_arch = "x86_64")]
use x86_64::PhysAddr;

/// Low memory floor - we never allocate frames below 1MiB
/// This avoids issues with:
/// - Frame 0x0 (null pointer confusion)
/// - BIOS/firmware reserved areas
/// - Legacy device memory (VGA, etc)
const LOW_MEMORY_FLOOR: u64 = 0x100000; // 1 MiB

/// Pages the x86 application-processor startup trampoline needs below 1 MiB:
/// its code page and the three page-table pages of its identity map.
#[cfg(target_arch = "x86_64")]
pub const AP_TRAMPOLINE_PAGES: u64 = 4;

/// Base of a run of `AP_TRAMPOLINE_PAGES` usable pages below 1 MiB, or 0 when
/// the firmware reported none. A startup IPI can only start a processor at a
/// page below 1 MiB, and the allocator never hands out pages below its floor,
/// so nothing else in the kernel uses this run.
#[cfg(target_arch = "x86_64")]
static AP_TRAMPOLINE_BASE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The low run recorded for the x86 application-processor trampoline.
#[cfg(target_arch = "x86_64")]
pub fn ap_trampoline_base() -> Option<u64> {
    match AP_TRAMPOLINE_BASE.load(Ordering::Acquire) {
        0 => None,
        base => Some(base),
    }
}

/// Immutable boot ranges, published before the first frame allocation.
static MEMORY_INFO: spin::Once<&'static RangeSet> = spin::Once::new();
#[cfg(target_arch = "x86_64")]
static X86_BOOT_RANGES: spin::Once<(RangeSet, FrameMetaMap)> = spin::Once::new();

/// Per-frame metadata, carved from the boot ranges and published with them,
/// before the first frame allocation and before the heap exists.
static FRAME_META: spin::Once<&'static FrameMetaMap> = spin::Once::new();

#[inline]
fn frame_meta() -> Option<&'static FrameMetaMap> {
    FRAME_META.get().copied()
}

#[inline]
fn pfn(frame: PhysFrame) -> u64 {
    frame.start_address().as_u64() / 4096
}

#[inline]
fn frame_at(pfn: u64) -> PhysFrame {
    PhysFrame::containing_address(PhysAddr::new(pfn * 4096))
}

/// The code that allocated each frame: one entry per caller location of the
/// allocation functions (`#[track_caller]`), so the census in
/// `/proc/breenix/frames` can name the code that owns an allocated frame.
const FRAME_SITE_SLOTS: usize = 256;
static FRAME_SITES: [SiteSlot; FRAME_SITE_SLOTS] = [const { SiteSlot::empty() }; FRAME_SITE_SLOTS];

/// A slot of `FRAME_SITES`: a caller's location, once `enter` has put it there.
struct SiteSlot(AtomicPtr<Location<'static>>);

impl SiteSlot {
    const fn empty() -> Self {
        Self(AtomicPtr::new(core::ptr::null_mut()))
    }

    #[inline]
    fn get(&self) -> Option<&'static Location<'static>> {
        // SAFETY: the pointer is null, or `enter` made it from a
        // `&'static Location`.
        unsafe { self.0.load(Ordering::Acquire).as_ref() }
    }

    /// Put `location` in the slot if it is empty. Whether this call did.
    fn enter(&self, location: &'static Location<'static>) -> bool {
        let location = core::ptr::from_ref(location).cast_mut();
        self.0.compare_exchange(core::ptr::null_mut(), location, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

/// The mobility class (5.5) of each site's frames, read from the census
/// owner its source file implies: user pages are movable, the rest
/// unmovable. Written once, when the site is entered.
static FRAME_SITE_CLASS: [AtomicU8; FRAME_SITE_SLOTS] = [const { AtomicU8::new(Mobility::Unmovable as u8) }; FRAME_SITE_SLOTS];

/// The site number of `location`, entered in `FRAME_SITES` on first use; 0
/// when the table is full. Lock-free, so any allocation context may call it.
fn frame_site(location: &'static Location<'static>) -> u16 {
    let address = core::ptr::from_ref(location).addr() as u64;
    let mut index = (address.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize;
    for _ in 0..FRAME_SITE_SLOTS {
        let slot = &FRAME_SITES[index];
        let mut held = slot.get();
        if held.is_none() {
            if slot.enter(location) {
                // Until this store the site's frames are unmovable,
                // which only places them less well.
                let class = file_class(short_source_path(location.file()));
                FRAME_SITE_CLASS[index].store(class as u8, Ordering::Relaxed);
                return index as u16 + 1;
            }
            // Another CPU entered a location first, maybe this one.
            held = slot.get();
        }
        if held.is_some_and(|held| core::ptr::eq(held, location)) {
            return index as u16 + 1;
        }
        index = (index + 1) % FRAME_SITE_SLOTS;
    }
    0
}

/// The mobility class of the frames allocated in `file`: the block cache's
/// buffers are clean metadata its shrinker can drop (5.5;
/// docs/plans/e3-page-cache.md 14), whose frames block/cache_storage.rs
/// requests; the other files' frames follow their owner.
fn file_class(file: &str) -> Mobility {
    if file == "block/cache_storage.rs" {
        Mobility::Reclaimable
    } else {
        class_of(FrameOwner::of_site(file, false))
    }
}

/// The mobility class of a census owner's frames.
fn class_of(owner: FrameOwner) -> Mobility {
    match owner {
        FrameOwner::UserPages | FrameOwner::UserStacks => Mobility::Movable,
        _ => Mobility::Unmovable,
    }
}

/// The class of the frames allocated at `site`.
fn site_class(site: u16) -> Mobility {
    match site.checked_sub(1) {
        Some(index) => Mobility::from_u8(FRAME_SITE_CLASS[index as usize].load(Ordering::Relaxed)),
        None => Mobility::Unmovable,
    }
}

/// A frame, and the generation of the claim that gave it out. A return with it
/// is refused once the frame has been returned, or claimed again (up to 2^30
/// claims later, when the generation repeats). It is a check, not a proof
/// of ownership: it is `Copy`, and `current_lease_for_frame` makes one for
/// whoever names a frame.
#[derive(Clone, Copy)]
pub struct FrameLease {
    frame: PhysFrame,
    generation: u32,
}

impl FrameLease {
    pub fn frame(self) -> PhysFrame {
        self.frame
    }
}

/// The zones (5.2), each behind its own lock, taken with interrupts masked,
/// so a holder is not interrupted or switched out with it held. A zone's
/// lock is held only for list edits (5.1).
static ZONE_LOCKS: [Mutex<Zone>; ZONES] = [Mutex::new(Zone::new(DMA32)), Mutex::new(Zone::new(NORMAL))];
/// Whether each zone was seeded with any frame.
static ZONE_PRESENT: [AtomicBool; ZONES] = [AtomicBool::new(false), AtomicBool::new(false)];

/// The zones as `zone.rs` and `page_cache_cpu.rs` reach them.
struct KernelZones;

impl ZoneLocks for KernelZones {
    fn exists(&self, id: usize) -> bool {
        ZONE_PRESENT[id].load(Ordering::Acquire)
    }

    fn with<R>(&self, id: usize, wait: bool, f: impl FnOnce(&mut Zone) -> R) -> Option<R> {
        crate::arch_without_interrupts(|| {
            let mut zone = if wait { ZONE_LOCKS[id].lock() } else { ZONE_LOCKS[id].try_lock()? };
            let result = f(&mut zone);
            ZONE_MIRROR[id].note(&zone);
            Some(result)
        })
    }
}

/// Each zone's counts as its last lock hold left them, readable with no
/// lock (`zone_stats`).
struct ZoneMirror {
    present: AtomicU64,
    free: AtomicU64,
    min: AtomicU64,
    low: AtomicU64,
    high: AtomicU64,
    aside: AtomicU64,
    reserve: AtomicU64,
    pressure: AtomicBool,
}

impl ZoneMirror {
    const fn new() -> Self {
        Self {
            present: AtomicU64::new(0),
            free: AtomicU64::new(0),
            min: AtomicU64::new(0),
            low: AtomicU64::new(0),
            high: AtomicU64::new(0),
            aside: AtomicU64::new(0),
            reserve: AtomicU64::new(0),
            pressure: AtomicBool::new(false),
        }
    }

    fn note(&self, zone: &Zone) {
        self.present.store(zone.buddy.present_frames(), Ordering::Relaxed);
        self.free.store(zone.free_frames(), Ordering::Relaxed);
        self.min.store(zone.marks().min, Ordering::Relaxed);
        self.low.store(zone.marks().low, Ordering::Relaxed);
        self.high.store(zone.marks().high, Ordering::Relaxed);
        self.aside.store(zone.aside(), Ordering::Relaxed);
        self.reserve.store(zone.reserve_frames(), Ordering::Relaxed);
        if self.pressure.load(Ordering::Relaxed) != zone.pressure() {
            self.pressure.store(zone.pressure(), Ordering::Relaxed);
            if zone.pressure() {
                super::file_map::wake_page_daemon();
            }
        }
    }
}

/// The frames a fault may map ahead of itself (`memory::fault_ahead`): in
/// each zone, the free frames above its low watermark and its fallback
/// reserve, as the zone's last lock hold left them. Lock-free; the frames in
/// the CPUs' page caches are not counted, so it errs low.
pub(crate) fn fault_ahead_headroom() -> u64 {
    super::fault_ahead::headroom(ZONE_MIRROR.iter().map(|mirror| super::fault_ahead::ZoneLevel {
        free: mirror.free.load(Ordering::Relaxed),
        low: mirror.low.load(Ordering::Relaxed),
        reserve: mirror.reserve.load(Ordering::Relaxed),
    }))
}

static ZONE_MIRROR: [ZoneMirror; ZONES] = [ZoneMirror::new(), ZoneMirror::new()];

/// One CPU's page cache (5.4) and whether its owner has published it
/// (5.4a). The lock is taken with interrupts masked: uncontended on the
/// owner, and any CPU may take it to drain the cache.
struct PcpSlot {
    published: AtomicBool,
    cache: Mutex<PageCache>,
}

/// The page-cache slot table, one slot per CPU the firmware describes,
/// installed once by `init_cpu_page_caches`; empty before.
static PCP_SLOTS: spin::Once<&'static [PcpSlot]> = spin::Once::new();

struct KernelCaches;

impl KernelCaches {
    fn slot(cpu: usize) -> Option<&'static PcpSlot> {
        PCP_SLOTS.get()?.get(cpu)
    }
}

impl CacheSlots for KernelCaches {
    fn count(&self) -> usize {
        PCP_SLOTS.get().map_or(0, |slots| slots.len())
    }

    fn with<R>(&self, cpu: usize, wait: bool, f: impl FnOnce(&mut PageCache) -> R) -> Option<R> {
        let slot = Self::slot(cpu)?;
        if !slot.published.load(Ordering::Acquire) {
            return None;
        }
        crate::arch_without_interrupts(|| {
            if wait {
                Some(f(&mut slot.cache.lock()))
            } else {
                slot.cache.try_lock().map(|mut cache| f(&mut cache))
            }
        })
    }
}

/// Install the page-cache slot table for the `cpus` CPUs the firmware
/// describes, each slot unpublished, and register the caches' step-2
/// drain (7.2). Called once, on the boot CPU, from `kmem::init_cpu_slots`.
/// Without the table each CPU takes the shared path, which is correct and
/// slower.
pub(crate) fn init_cpu_page_caches(cpus: usize) {
    static DRAIN: super::kmem::Drain = super::kmem::Drain::new("page-cache", drain_page_caches);
    super::kmem::register_drain(&DRAIN);
    let mut slots = alloc::vec::Vec::new();
    if cpus == 0 || slots.try_reserve_exact(cpus).is_err() {
        return;
    }
    let batch = core::array::from_fn(|zone| {
        KernelZones.with(zone, true, |z| page_cache_cpu::batch_for(z.buddy.present_frames(), cpus)).unwrap_or(8)
    });
    slots.extend((0..cpus).map(|_| PcpSlot { published: AtomicBool::new(false), cache: Mutex::new(PageCache::new(batch)) }));
    PCP_SLOTS.call_once(|| slots.leak());
}

/// Publish this CPU's page cache (5.4a). The CPU calls this once its
/// per-CPU id is readable and before it enables interrupts; until then its
/// frames come from the zones directly.
pub(crate) fn register_cpu_page_cache() -> bool {
    crate::arch_without_interrupts(|| {
        let Some(cpu) = super::kmem::named_cpu() else { return false };
        match KernelCaches::slot(cpu) {
            Some(slot) => {
                slot.published.store(true, Ordering::Release);
                true
            }
            None => false,
        }
    })
}

/// 7.2 step 2 for the page caches, as a registered drain: each CPU's
/// cache in the slot table, under its lock taken with `try_lock`.
fn drain_page_caches() -> usize {
    let Some(meta) = frame_meta() else { return 0 };
    page_cache_cpu::drain_cpus(meta, &KernelZones, &KernelCaches, None, Ctx::Normal) as usize
}

/// The context a frame allocation runs in (6.6): `Normal`, lowered to
/// `Atomic` in an interrupt handler or inside a shrinker.
fn frame_ctx() -> Ctx {
    lowered(Ctx::Normal)
}

/// The waiting step (E1 7.2 step 4b, E3 plan 12.4) of a request for
/// `frames` frames in `limit`'s zones, in `ctx`
/// (`page_cache_cpu::wait_for_reclaim`): `attempt`, and after each refusal
/// for want of frames a waiting pass over `ZoneReclaim` and another attempt.
/// One stopping rule (DEV-280, review of #3582): the request is refused once
/// a pass frees 0 in a zone it can use, which means the pass walked every
/// eligible list in full without freeing a frame there, or once the passes
/// have freed as many frames as were reclaimable at the first refusal, which
/// bounds the work. A request that may not wait (`may_wait_for_reclaim`)
/// makes its one attempt. `attempt` is told whether it may run the shrinkers,
/// and its context: a thread that moves pages between memory and swap makes a
/// last attempt with what is set aside for that (`Ctx::Paging`), and a first
/// one when nothing else is left. A pass would look at every page for each of
/// its requests then, and find none until these have been served.
/// claim-lint:ok: tools/kmem-host-tests/tests/buddy_zones.rs a_block_request_waits_through_passes_that_free_no_block and tools/kmem-host-tests/tests/waiting_reclaim_callers.rs.
pub(crate) fn with_waiting_reclaim<T>(
    frames: usize,
    limit: Want,
    ctx: Ctx,
    mut attempt: impl FnMut(bool, Ctx) -> Result<T, AllocError>,
) -> Result<T, AllocError> {
    use crate::task::park;
    // Interrupts can be off here.
    let paging = park::paging() && lowered(ctx).may_shrink();
    if paging && only_aside_is_left(limit, frames as u64) {
        if let Ok(found) = park::from_the_set_aside(|| attempt(false, Ctx::Paging)) {
            return Ok(found);
        }
    }
    let wait = may_wait_for_reclaim(ctx);
    let result = match page_cache_cpu::wait_for_reclaim(frames, wait, &ZoneReclaim { limit }, |shrink| attempt(shrink, ctx)) {
        Err(_) if paging => park::from_the_set_aside(|| attempt(false, Ctx::Paging)),
        result => result,
    };
    if let Err(error) = &result {
        if !matches!(error, AllocError::NoVa { .. }) {
            super::oom::note_refused(frames);
        }
    }
    result
}

/// The free frames, as each zone's last lock hold left them.
pub(crate) fn free_frames() -> u64 {
    ZONE_MIRROR.iter().map(|zone| zone.free.load(Ordering::Relaxed)).sum()
}

/// The frames that the zones manage.
pub(crate) fn present_frames() -> u64 {
    ZONE_MIRROR.iter().map(|zone| zone.present.load(Ordering::Relaxed)).sum()
}

/// `zone::only_aside_is_left` for `limit`, with each zone as its last lock hold
/// left it.
fn only_aside_is_left(limit: Want, frames: u64) -> bool {
    let levels = ZONE_MIRROR.each_ref().map(|zone| zone::Level {
        free: zone.free.load(Ordering::Relaxed),
        min: zone.min.load(Ordering::Relaxed),
        // Read without the lock: never more than `min`.
        aside: zone.aside.load(Ordering::Relaxed).min(zone.min.load(Ordering::Relaxed)),
        reserve: zone.reserve.load(Ordering::Relaxed),
    });
    zone::only_aside_is_left(&levels, limit, frames)
}

/// `ctx` as it is on this CPU now (6.6): `Atomic` in an interrupt handler or
/// inside a shrinker.
fn lowered(ctx: Ctx) -> Ctx {
    let cpu = super::kmem::KernelCpu;
    use super::kmem_core::Cpu;
    ctx.lowered(cpu.in_irq_context(), super::kmem::RECLAIM.held_by(cpu.id()))
}

/// The kernel's reclaim for a waiting step limited to `limit`'s zones: the
/// page cache's walk over those zones, the block cache's walk of its entries
/// in them, and the kernel windows' pending unmaps, each counting the frames
/// it frees in those zones.
struct ZoneReclaim {
    limit: Want,
}

impl page_cache_cpu::WaitingReclaim for ZoneReclaim {
    fn flush_unmaps(&self) -> usize {
        super::kva::flush_pending_for(|pfn| usable_by(self.limit, pfn))
    }

    fn walk_pages(&self, ask: usize) -> usize {
        let _stall = Stall::new(Delay::Reclaim);
        super::file_map::reclaim_for_allocation(ask, self.limit)
    }

    fn walk_blocks(&self, ask: usize) -> usize {
        let _stall = Stall::new(Delay::Reclaim);
        crate::block::cache_kernel::reclaim_for_allocation(ask, self.limit)
    }

    fn listed(&self) -> usize {
        super::file_map::listed_for(self.limit).saturating_add(crate::block::cache_kernel::reclaimable_frames())
    }

    fn pending_unmaps(&self) -> usize {
        super::kva::pending_frames()
    }
}

/// Whether a request limited to `limit` can use the frame `pfn`: any frame
/// for `Want::Any`, a DMA32 frame for `Want::Dma32` (5.2).
pub(crate) fn usable_by(limit: Want, pfn: u64) -> bool {
    match limit {
        Want::Any => true,
        Want::Dma32 => frame_meta().and_then(|meta| meta.entry(pfn)).is_some_and(|entry| entry.zone() as usize == DMA32),
    }
}

/// Whether a request in `ctx` may run a waiting page-cache pass
/// (`file_map::reclaim_for_allocation`) before it is refused: one that may
/// run the shrinkers, outside an interrupt handler and a shrinker, with
/// interrupts enabled, so the pass's work does not hold them off. The pass
/// spins for the lists' locks, which no holder keeps across an allocation,
/// and takes each cache's lock with `try_lock` only.
pub(crate) fn may_wait_for_reclaim(ctx: Ctx) -> bool {
    lowered(ctx).may_shrink() && crate::arch_interrupts_enabled()
}

/// Frame and block requests refused after their slow path and waiting
/// passes (`note_refusal`).
static FRAME_REFUSALS: AtomicU64 = AtomicU64::new(0);

/// Record a frame or block request refused after its slow path: the
/// allocator's last refusal (`kmem::last_failure`), counted for `refusals`.
fn note_refusal(layout: core::alloc::Layout, ctx: Ctx, error: AllocError) -> AllocError {
    FRAME_REFUSALS.fetch_add(1, Ordering::Relaxed);
    super::file_map::wake_page_daemon();
    super::kmem::STATS.note_last(layout, ctx, error)
}

/// The refusals a caller may wait through reclaim for, so far: frame and
/// block requests refused after their slow path, and heap requests in
/// `Normal` that failed. The page daemon reports a change (DEV-275(3)).
pub(crate) fn refusals() -> u64 {
    FRAME_REFUSALS.load(Ordering::Relaxed)
        + super::kmem::STATS.failed[0].load(Ordering::Relaxed) // Normal's slot (kmem_core Ctx::index)
}

/// Why the slab layer's page request got no frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlabFrameMiss {
    /// A lock the request may not wait for was held, and no zone had a
    /// frame without it.
    Busy,
    /// No frame.
    Exhausted,
}

/// Test-only flag to simulate OOM conditions
///
/// When set to true, allocate_frame() will return None to simulate out-of-memory.
/// This is used to test that CoW fault handling gracefully terminates processes
/// when memory allocation fails.
///
/// # Safety
/// Only enable this flag briefly during testing. The flag affects ALL frame
/// allocations, so enabling it for too long will crash the kernel.
#[cfg(feature = "testing")]
static SIMULATE_OOM: AtomicBool = AtomicBool::new(false);

/// Enable OOM simulation for testing
///
/// After calling this, all frame allocations will return None until
/// `disable_oom_simulation()` is called.
///
/// # Warning
/// Only use this for brief tests! Extended OOM simulation will crash the kernel.
#[cfg(feature = "testing")]
pub fn enable_oom_simulation() {
    log::warn!("OOM simulation ENABLED - all frame allocations will fail");
    SIMULATE_OOM.store(true, Ordering::SeqCst);
}

/// Disable OOM simulation
#[cfg(feature = "testing")]
pub fn disable_oom_simulation() {
    SIMULATE_OOM.store(false, Ordering::SeqCst);
    log::info!("OOM simulation disabled - frame allocations restored");
}

/// Check if OOM simulation is currently active
#[cfg(feature = "testing")]
#[allow(dead_code)] // May be useful for future diagnostic output
pub fn is_oom_simulation_active() -> bool {
    SIMULATE_OOM.load(Ordering::SeqCst)
}

/// Register allocator-backed memory that remains owned outside process page
/// tables, for good: a marked frame is never given back (`mark_external`).
/// Mapping code does not choose this class: the owning allocator site
/// marks the frame before any user descriptor can be published.
pub(crate) fn register_external_leaf_frame(frame: PhysFrame) -> Result<(), &'static str> {
    let Some(meta) = frame_meta() else {
        return Err("frame metadata not initialized");
    };
    if meta.mark_external(pfn(frame))? {
        Ok(())
    } else {
        Err("external leaf frame is outside allocator memory")
    }
}

/// The metadata entry of an allocated frame, whose page-cache descriptor
/// fields the file cache keeps (E3 plan 4.4). The caller holds a reference
/// to the frame.
pub(crate) fn frame_desc(frame: PhysFrame) -> Option<&'static super::frame_meta::FrameMeta> {
    frame_meta()?.entry(pfn(frame))
}

/// Derive one mapping reference from allocator state before its descriptor is
/// published. The caller must roll the reference back if mapping fails.
pub(crate) fn acquire_leaf_mapping(frame: PhysFrame) -> Result<LeafMappingClass, &'static str> {
    let result = frame_meta()
        .ok_or("frame metadata not initialized")
        .and_then(|meta| meta.acquire_leaf(pfn(frame)));
    if result.is_err() {
        crate::trace_count!(crate::tracing::providers::teardown::LEAF_CUSTODY_REFUSED);
    }
    result
}

/// Release one allocator-derived mapping reference. Unregistered, external,
/// or non-live frames fail closed and can never be returned by this operation.
pub(crate) fn decref_leaf_mapping(frame: PhysFrame) -> bool {
    match frame_meta().map_or(Decref::Refused, |meta| meta.decref_leaf(pfn(frame))) {
        Decref::Last => true,
        Decref::Remaining | Decref::External => false,
        Decref::Refused => {
            crate::trace_count!(crate::tracing::providers::teardown::LEAF_DECREF_UNREGISTERED);
            false
        }
    }
}

pub(crate) fn leaf_mapping_refcount(frame: PhysFrame) -> u32 {
    frame_meta().map_or(0, |meta| meta.leaf_refs(pfn(frame)))
}

/// Whether `frame` is a page of a file's cache.
pub(crate) fn in_file_cache(frame: PhysFrame) -> bool {
    frame_desc(frame).is_some_and(|desc| desc.cache() != 0)
}

pub(crate) fn leaf_mapping_stats() -> (usize, u64) {
    let Some(meta) = frame_meta() else {
        return (0, 0);
    };
    let mut tracked = 0usize;
    let mut total_refs = 0u64;
    meta.for_each(|_, entry| {
        let refs = entry.leaf_refs();
        if refs != 0 && refs != LEAF_EXTERNAL {
            tracked += 1;
            total_refs += refs as u64;
        }
    });
    (tracked, total_refs)
}

/// Initialize the global frame allocator from the x86 bootloader's complete
/// map, carving the frame metadata out of it before anything can allocate.
#[cfg(target_arch = "x86_64")]
pub fn init(memory_regions: &'static MemoryRegions) {
    use super::boot_ranges::{from_x86, RangeStorage};
    use arm64_boot_contract::phys_memory::PhysRange;
    use core::ptr::NonNull;

    struct DirectMap(u64);

    // SAFETY: the sum is the page's address in the bootloader's map of
    // physical memory, which is writable and which the kernel keeps.
    unsafe impl RangeStorage for DirectMap {
        fn storage_page(&self, phys: u64) -> Option<NonNull<u8>> {
            NonNull::new(self.0.checked_add(phys)? as *mut u8)
        }
    }

    let usable = || memory_regions.iter().filter(|r| r.kind == MemoryRegionKind::Usable);
    for region in usable() {
        let Some(start) = region.start.max(0x1000).checked_next_multiple_of(4096) else {
            continue;
        };
        let end = region.end.min(0xA0000) & !0xfff;
        if start <= end && end - start >= AP_TRAMPOLINE_PAGES * 4096 {
            AP_TRAMPOLINE_BASE.store(end - AP_TRAMPOLINE_PAGES * 4096, Ordering::Release);
        }
    }

    let (ranges, meta) = X86_BOOT_RANGES.call_once(|| {
        let storage = DirectMap(super::physical_memory_offset().as_u64());
        let mut ranges = from_x86(&storage, usable().map(|r| PhysRange::new(r.start, r.end)))
            .unwrap_or_else(|error| panic!("boot: {}", error.as_str()));
        let meta = super::frame_meta::build(&mut ranges, &storage)
            .unwrap_or_else(|error| panic!("boot: frame metadata: {}", error.as_str()));
        (ranges, meta)
    });
    publish(ranges, meta);
    let stats = meta.stats();
    log::info!(
        "Frame allocator initialized with {} MiB of usable memory in {} regions (floor={:#x})",
        ranges.total_bytes() >> 20, ranges.len(), LOW_MEMORY_FLOOR
    );
    log::info!(
        "Frame metadata: metadata_pages={} sections={} descriptor_pages={} leaf_pages={} root_pages={} spare_pages={}",
        stats.metadata_pages, stats.sections, stats.descriptor_pages, stats.leaf_pages,
        stats.root_pages, stats.spare_pages
    );
}

/// Use the same immutable ranges and metadata the ARM64 boot path built
/// before the heap.
#[cfg(target_arch = "aarch64")]
pub fn init_aarch64(ranges: &'static RangeSet, meta: &'static FrameMetaMap) {
    publish(ranges, meta);
}

fn publish(ranges: &'static RangeSet, meta: &'static FrameMetaMap) {
    FRAME_META.call_once(|| meta);
    MEMORY_INFO.call_once(|| ranges);
    seed_zones(ranges, meta);
}

/// The zone of the frame at `pa`: `DMA32` when the address a device sees for
/// it (the IPA in a virtual machine, `platform_config::kernel_va_to_ipa`) ends
/// at or below 4 GiB (5.2).
pub(crate) fn zone_of(pa: u64) -> usize {
    #[cfg(target_arch = "aarch64")]
    let bus = crate::platform_config::kernel_va_to_ipa(crate::arch_impl::aarch64::constants::HHDM_BASE + pa);
    #[cfg(target_arch = "x86_64")]
    let bus = pa;
    if bus.saturating_add(4096) <= zone::DMA32_LIMIT { DMA32 } else { NORMAL }
}

/// The physical addresses at which a frame's zone can change: 4 GiB, and on
/// ARM64 the ends of the linked RAM alias and the point inside it whose
/// device address is 4 GiB.
fn zone_cuts() -> [u64; 4] {
    #[cfg(target_arch = "aarch64")]
    {
        use arm64_boot_contract::{LINKED_RAM_SIZE, LINKED_RAM_START};
        let offset = crate::platform_config::ram_base_offset();
        [zone::DMA32_LIMIT, LINKED_RAM_START, LINKED_RAM_START + LINKED_RAM_SIZE, zone::DMA32_LIMIT.saturating_sub(offset)]
    }
    #[cfg(target_arch = "x86_64")]
    {
        [zone::DMA32_LIMIT; 4]
    }
}

/// Each usable RAM range the allocator was built from, `[start, end)` in
/// ascending order, cut where its zone changes, with that zone. sysfs
/// names its memory blocks from these.
pub fn ram_pieces(each: &mut dyn FnMut(u64, u64, usize)) {
    let Some(ranges) = MEMORY_INFO.get() else {
        return;
    };
    let mut cuts = zone_cuts();
    cuts.sort_unstable();
    for range in ranges.iter() {
        let mut at = range.start;
        while at < range.end {
            let next = cuts.iter().copied().find(|&cut| cut > at && cut < range.end).unwrap_or(range.end);
            each(at, next, zone_of(at));
            at = next;
        }
    }
}

/// Seed each usable range into its zones, cut at `zone_cuts`, as the
/// largest naturally aligned blocks (5.1), and fix the zones' watermarks and
/// `DMA32`'s fallback reserve (5.2, 5.3). The pageblocks start movable, so
/// the first unmovable allocations take whole pageblocks (5.5). After this
/// the boot carve is closed: the range set is not allocated from again.
fn seed_zones(ranges: &RangeSet, meta: &FrameMetaMap) {
    let mut cuts = zone_cuts();
    cuts.sort_unstable();
    for range in ranges.iter() {
        let start = range.start.max(LOW_MEMORY_FLOOR);
        let mut at = start;
        while at < range.end {
            let next = cuts.iter().copied().find(|&cut| cut > at && cut < range.end).unwrap_or(range.end);
            let zone = zone_of(at);
            KernelZones.with(zone, true, |z| z.buddy.seed(meta, at / 4096, next / 4096, Mobility::Movable));
            ZONE_PRESENT[zone].store(true, Ordering::Release);
            at = next;
        }
    }
    let normal = KernelZones.with(NORMAL, true, |z| z.buddy.present_frames()).unwrap_or(0);
    KernelZones.with(DMA32, true, |z| {
        let reserve = zone::fallback_reserve(normal, z.buddy.present_frames());
        z.seal(reserve);
    });
    KernelZones.with(NORMAL, true, |z| z.seal(0));
}

/// Set `frames` frames aside for the threads that move pages between memory and
/// swap (`Ctx::Paging`), in place of what was before.
pub(crate) fn set_aside_for_paging(frames: u64) {
    zone::set_aside(&KernelZones, frames);
}

/// Whether the testing build's simulated frame exhaustion is on.
pub(super) fn simulated_oom() -> bool {
    #[cfg(feature = "testing")]
    return SIMULATE_OOM.load(Ordering::SeqCst);
    #[cfg(not(feature = "testing"))]
    return false;
}

/// Count a claim the metadata refused: the frame is live, mapped or
/// untracked, so handing it out could give it two owners. It is not put back
/// on a list.
fn count_refused_claim(error: ClaimError) {
    use crate::tracing::providers::teardown;
    match error {
        ClaimError::LiveLeaf => {
            crate::trace_count!(teardown::LEAF_CUSTODY_REFUSED);
        }
        ClaimError::Allocated => teardown::FRAME_DUPLICATE_ALLOC_REFUSED.increment(),
        ClaimError::Untracked => teardown::FRAME_RETURN_REFUSED_UNTRACKED.increment(),
    }
}

/// One order-0 frame for `want` and `class`, claimed for `site` and
/// `owner`. `reclaim` false is one attempt with no slow path, in `ctx`;
/// `reclaim` true runs the slow path of 7.2 once on a miss (drain this
/// CPU's page cache and the others', then the shrinkers) and tries again.
/// In an interrupt handler, or inside a shrinker, the request is `Atomic`.
/// A frame the metadata refuses is skipped (`count_refused_claim`).
fn allocate_claimed(site: u16, owner: u8, class: Mobility, want: Want, ctx: Ctx, reclaim: bool) -> Result<FrameLease, AllocError> {
    let meta = frame_meta().ok_or(AllocError::NO_FRAME)?;
    loop {
        let found = if reclaim {
            // The shrinkers' bounded pass can come up short; a request that
            // may wait then takes the waiting step before it is refused (E3
            // plan 12.4, DEV-275(3)). A refusal after it is the allocator's
            // last one, as a block's or the heap's is (`kmem::last_failure`).
            with_waiting_reclaim(1, want, ctx, |shrink, ctx| {
                crate::arch_without_interrupts(|| {
                    let cpu = super::kmem::named_cpu();
                    page_cache_cpu::allocate_or_reclaim(meta, &KernelZones, &KernelCaches, cpu, (want, 0, class, ctx), || {
                        if shrink { super::heap::reclaim_frames(1) } else { 0 }
                    })
                    .map(|(pfn, _)| pfn)
                })
            })
            .map_err(|error| note_refusal(core::alloc::Layout::new::<[u8; 4096]>(), ctx, error))?
        } else {
            // A slab page's attempt without the slow path is the slab
            // layer's to retry.
            crate::arch_without_interrupts(|| {
                let cpu = super::kmem::named_cpu();
                page_cache_cpu::allocate(meta, &KernelZones, &KernelCaches, cpu, want, class, ctx)
            })?
        };
        match meta.claim(found, site, owner) {
            Ok(generation) => {
                tally_claim(found, site, owner);
                return Ok(FrameLease { frame: frame_at(found), generation });
            }
            Err(error) => count_refused_claim(error),
        }
    }
}

/// The census file of frame site `site`.
fn site_file(site: u16) -> Option<&'static str> {
    let index = (site as usize).checked_sub(1)?;
    Some(short_source_path(FRAME_SITES[index].get()?.file()))
}

/// The code that allocated frame `pfn`, for a frame tally's report of a kept
/// frame.
#[cfg(feature = "boot_tests")]
pub(crate) fn allocated_site(pfn: u64) -> Option<&'static Location<'static>> {
    let index = (frame_meta()?.entry(pfn)?.site() as usize).checked_sub(1)?;
    FRAME_SITES[index].get()
}

/// A frame's census file and owner class (`FrameOwner`'s number, 0 when the
/// census cannot name one), for a frame tally.
#[cfg(feature = "boot_tests")]
fn tally_describe(site: u16, owner: u8) -> (Option<&'static str>, usize) {
    let file = site_file(site);
    let class = FrameOwner::from_tag(owner).or_else(|| file.map(|file| FrameOwner::of_site(file, false)));
    (file, class.map_or(0, |owner| owner as usize))
}

/// Whether a boot-oracle frame tally is armed, so block paths walk their
/// frames for it only then.
#[inline]
fn tally_armed() -> bool {
    #[cfg(feature = "boot_tests")]
    return super::frame_tally::armed();
    #[cfg(not(feature = "boot_tests"))]
    return false;
}

/// Tell an armed boot-oracle frame tally (`frame_tally`) about a claim.
#[inline]
fn tally_claim(pfn: u64, site: u16, owner: u8) {
    #[cfg(feature = "boot_tests")]
    super::frame_tally::note_claim(pfn, || tally_describe(site, owner));
    #[cfg(not(feature = "boot_tests"))]
    let _ = (pfn, site, owner);
}

/// A returning frame's site and owner tag, read before its return only while
/// a tally is armed; (0, 0) otherwise.
#[inline]
fn tally_site(meta: &FrameMetaMap, pfn: u64) -> (u16, u8) {
    if tally_armed() {
        return meta.entry(pfn).map_or((0, 0), |entry| (entry.site(), entry.owner()));
    }
    (0, 0)
}

/// Tell an armed frame tally about a returned frame.
#[inline]
fn tally_return(pfn: u64, (site, owner): (u16, u8)) {
    #[cfg(feature = "boot_tests")]
    super::frame_tally::note_return(pfn, || tally_describe(site, owner));
    #[cfg(not(feature = "boot_tests"))]
    let _ = (pfn, site, owner);
}

/// A user-facing frame request: the testing build's simulated exhaustion
/// applies, then `allocate_claimed` with the slow path.
fn allocate_for_site(site: u16, owner: u8, class: Mobility) -> Option<FrameLease> {
    try_allocate_for_site(site, owner, class).ok()
}

fn try_allocate_for_site(site: u16, owner: u8, class: Mobility) -> Result<FrameLease, AllocError> {
    if simulated_oom() {
        return Err(AllocError::NO_FRAME);
    }
    allocate_claimed(site, owner, class, Want::Any, frame_ctx(), true)
}

/// A frame for a slab page. The testing build's simulated frame exhaustion
/// (`enable_oom_simulation`) models user pages running out, and the fixed
/// heap the slab layer replaced did not see it, so this path does not either.
/// No logging, formatting or allocation: the slab layer calls it with its
/// cache lock held and interrupts masked, and runs the slow path itself.
/// With `wait` false it waits for no lock (E1 plan 6.6), and a held lock with
/// no frame elsewhere is `SlabFrameMiss::Busy`.
///
/// Heap memory is not DMA memory (E1-9), so slab pages come from `NORMAL`
/// first, as any kernel frame does, and leave `DMA32` for devices.
///
/// A thread that moves pages between memory and swap takes its page from what is
/// set aside for that in an attempt that may (`Ctx::Paging`): most of a commit's
/// requests are for a page or less. No other request gets any of that page
/// (`slab_cache::Backing::set_aside`).
#[track_caller]
pub(crate) fn allocate_slab_frame(wait: bool) -> Result<PhysFrame, SlabFrameMiss> {
    let ctx = match wait {
        true if crate::task::park::takes_the_set_aside() => Ctx::Paging,
        true => Ctx::NoReclaim,
        false => Ctx::Atomic,
    };
    allocate_claimed(frame_site(Location::caller()), 0, Mobility::Unmovable, Want::Any, ctx, false)
        .map(FrameLease::frame)
        .map_err(|error| if error == AllocError::Refused { SlabFrameMiss::Busy } else { SlabFrameMiss::Exhausted })
}

/// `count` physically contiguous frames for the heap's emergency reserve,
/// from `NORMAL` first, each claimed as kernel memory (`FrameOwner::Other`):
/// the first pfn. The reserve keeps them for the boot.
#[track_caller]
pub(crate) fn allocate_heap_run(count: usize) -> Option<u64> {
    if count == 0 {
        return None;
    }
    allocate_run(count, Want::Any, frame_site(Location::caller()), FrameOwner::Other as u8)
}

#[track_caller]
pub fn allocate_frame() -> Option<PhysFrame> {
    let site = frame_site(Location::caller());
    allocate_for_site(site, 0, site_class(site)).map(FrameLease::frame)
}

/// Frames for the pages a fault maps ahead of itself (`memory::fault_ahead`),
/// stored in `out` from the front, each claimed for the caller's site:
/// `page_cache_cpu::allocate_ahead`, with no slow path, so the run stops
/// where frames run short instead of making memory for them. The testing
/// build's simulated exhaustion applies. Returns how many were written; at
/// most `fault_ahead::MAX_RUN` - 1.
#[track_caller]
pub(crate) fn allocate_frames_ahead(out: &mut [Option<PhysFrame>]) -> usize {
    if simulated_oom() {
        return 0;
    }
    let Some(meta) = frame_meta() else {
        return 0;
    };
    let site = frame_site(Location::caller());
    let mut pfns = [0u64; super::fault_ahead::MAX_RUN - 1];
    let wanted = out.len().min(pfns.len());
    let request = (Want::Any, site_class(site), frame_ctx());
    let taken = crate::arch_without_interrupts(|| {
        let cpu = super::kmem::named_cpu();
        page_cache_cpu::allocate_ahead(meta, &KernelZones, &KernelCaches, cpu, request, &mut pfns[..wanted])
    });
    let mut kept = 0;
    for &pfn in &pfns[..taken] {
        match meta.claim(pfn, site, 0) {
            Ok(_) => {
                tally_claim(pfn, site, 0);
                out[kept] = Some(frame_at(pfn));
                kept += 1;
            }
            Err(error) => count_refused_claim(error),
        }
    }
    kept
}

/// `count` physically contiguous frames, exactly (5.6), within `limit`,
/// each claimed for `site` and `owner`: the first pfn. A miss drains each
/// CPU's page cache and runs the shrinkers once, then tries again, and a
/// request that may wait then takes the waiting step (`with_waiting_reclaim`).
/// On a refused claim the frames claimed before it are returned and the
/// rest given back to their zone, and the request fails.
fn allocate_run(count: usize, limit: Want, site: u16, owner: u8) -> Option<u64> {
    let meta = frame_meta()?;
    let frames = count;
    let count = count as u64;
    let (base, zone) = with_waiting_reclaim(frames, limit, Ctx::Normal, |shrink, _| {
        crate::arch_without_interrupts(|| {
            let cpu = super::kmem::named_cpu();
            page_cache_cpu::alloc_run_or_reclaim(meta, &KernelZones, &KernelCaches, cpu, limit, count, || {
                if shrink { super::heap::reclaim_frames(frames) } else { 0 }
            })
        })
    })
    .ok()?;
    for index in 0..count {
        if let Err(error) = meta.claim(base + index, site, owner) {
            count_refused_claim(error);
            for claimed in base..base + index {
                return_lease(FrameLease { frame: frame_at(claimed), generation: meta.current_generation(claimed) });
            }
            KernelZones.with(zone, true, |z| z.free_range(meta, base + index + 1, base + count));
            return None;
        }
        tally_claim(base + index, site, owner);
    }
    Some(base)
}

/// Reserve `count` physically contiguous frames whose device-visible
/// addresses `limit` allows, writing them in ascending address order into
/// `out[..count]`, and return the base frame.
///
/// The run is exact, not rounded to a power of two (5.6): a free block of
/// the next order is cut to `count` frames, or else adjacent free blocks of
/// lower orders make the run. Each frame is claimed in the metadata exactly
/// as a single-frame allocation is, and is returned with `deallocate_frame`.
///
/// Fail-closed: returns an empty result rather than a run that is not contiguous. A
/// caller that cannot get real contiguity must fail its own initialization.
/// Drivers use `dma::alloc`, which wraps this with the bus address.
#[track_caller]
pub fn allocate_contiguous_frames(
    count: usize,
    limit: Want,
    out: &mut [Option<PhysFrame>],
) -> Option<PhysFrame> {
    if count == 0 || out.len() < count || simulated_oom() {
        return None;
    }
    let base = allocate_run(count, limit, frame_site(Location::caller()), 0)?;
    for (index, slot) in out[..count].iter_mut().enumerate() {
        *slot = Some(frame_at(base + index as u64));
    }
    Some(frame_at(base))
}

/// `allocate_contiguous_frames`'s run for `dma::alloc`: the first pfn, each
/// frame claimed for the caller of `dma::alloc` as a device buffer.
#[track_caller]
pub(crate) fn allocate_dma_run(count: usize, limit: Want) -> Option<u64> {
    if count == 0 || simulated_oom() {
        return None;
    }
    allocate_run(count, limit, frame_site(Location::caller()), FrameOwner::Buffers as u8)
}

#[track_caller]
pub(crate) fn allocate_frame_leased() -> Option<FrameLease> {
    let site = frame_site(Location::caller());
    allocate_for_site(site, 0, site_class(site))
}

/// A block of 2^order frames from the zones `limit` allows, in `ctx`
/// (`kmem::alloc_pages`, 6.6): its lease. The block is returned whole with
/// `return_block`, or turned into one lease per frame with `split_block`.
#[track_caller]
pub fn alloc_pages(order: u8, limit: Want, ctx: Ctx) -> Result<BlockLease, AllocError> {
    let meta = frame_meta().ok_or(AllocError::NO_FRAME)?;
    let site = frame_site(Location::caller());
    let class = site_class(site);
    let ctx = ctx.lowered(frame_ctx() == Ctx::Atomic, false);
    // The block cache's metadata buffers are these blocks: the waiting step
    // runs before one is refused, as before a single frame (DEV-275(3)).
    loop {
        let (pfn, zone) = with_waiting_reclaim(1 << order, limit, ctx, |shrink, ctx| {
            crate::arch_without_interrupts(|| {
                let cpu = super::kmem::named_cpu();
                page_cache_cpu::allocate_or_reclaim(meta, &KernelZones, &KernelCaches, cpu, (limit, order, class, ctx), || {
                    if shrink { super::heap::reclaim_frames(1 << order) } else { 0 }
                })
            })
        })
        .map_err(|error| {
            let bytes = 4096usize << order;
            let layout = core::alloc::Layout::from_size_align(bytes, 4096).unwrap_or(core::alloc::Layout::new::<u8>());
            note_refusal(layout, ctx, error)
        })?;
        match meta.claim_block(pfn, order, site, 0, class as u8) {
            Ok(lease) => {
                if tally_armed() {
                    for frame in pfn..pfn + (1 << order) {
                        tally_claim(frame, site, 0);
                    }
                }
                return Ok(lease);
            }
            Err((refused, error)) => {
                count_refused_claim(error);
                KernelZones.with(zone, true, |z| {
                    z.free_range(meta, pfn, pfn + refused);
                    z.free_range(meta, pfn + refused + 1, pfn + (1 << order));
                });
            }
        }
    }
}

/// Return a block `alloc_pages` gave, by the two passes of 4.3. A refused
/// return leaks the block and counts it; the frames are not reused.
pub fn return_block(lease: BlockLease) -> ReturnOutcome {
    let Some(meta) = frame_meta() else {
        return counted(ReturnOutcome::RefusedUntracked);
    };
    match meta.return_block(lease) {
        Ok((pfn, order)) => {
            let site = tally_site(meta, pfn);
            if tally_armed() {
                for frame in pfn..pfn + (1 << order) {
                    tally_return(frame, site);
                }
            }
            let zone = meta.entry(pfn).map_or(DMA32, |entry| entry.zone() as usize);
            KernelZones.with(zone, true, |z| z.free(meta, pfn, order));
            counted(ReturnOutcome::Returned)
        }
        Err(outcome) => {
            LEAKED_FRAMES.fetch_add(1, Ordering::Relaxed);
            counted(outcome)
        }
    }
}

/// Turn a block lease into one lease per frame (4.3), each returned with
/// `return_lease` or `deallocate_frame`.
pub fn split_block(lease: BlockLease, mut each: impl FnMut(FrameLease)) -> ReturnOutcome {
    let Some(meta) = frame_meta() else {
        return counted(ReturnOutcome::RefusedUntracked);
    };
    match meta.split_block(lease, |pfn, generation| each(FrameLease { frame: frame_at(pfn), generation })) {
        Ok(()) => ReturnOutcome::Returned,
        Err(outcome) => counted(outcome),
    }
}

/// Block returns refused by their second pass, whose frames leak (4.3).
static LEAKED_FRAMES: AtomicU64 = AtomicU64::new(0);

fn counted(outcome: ReturnOutcome) -> ReturnOutcome {
    use crate::tracing::providers::teardown;
    match outcome {
        ReturnOutcome::RefusedDoubleRelease => teardown::FRAME_RETURN_REFUSED_DOUBLE.increment(),
        ReturnOutcome::RefusedStale => teardown::FRAME_RETURN_REFUSED_STALE.increment(),
        ReturnOutcome::RefusedNeverAllocated => {
            teardown::FRAME_RETURN_REFUSED_NEVER_ALLOCATED.increment()
        }
        ReturnOutcome::RefusedUntracked => teardown::FRAME_RETURN_REFUSED_UNTRACKED.increment(),
        ReturnOutcome::RefusedLiveLeaf => teardown::FRAME_RETURN_REFUSED_LIVE_LEAF.increment(),
        ReturnOutcome::Returned => {}
    }
    outcome
}

/// Return one frame by its lease: the generation transition, then this
/// CPU's page cache, or the frame's zone on the shared path (5.4). In an
/// interrupt handler a page cache over `high` does not wait for the zone.
pub(crate) fn return_lease(lease: FrameLease) -> ReturnOutcome {
    let Some(meta) = frame_meta() else {
        return counted(ReturnOutcome::RefusedUntracked);
    };
    let frame = pfn(lease.frame);
    let site = tally_site(meta, frame);
    let outcome = meta.retire(frame, lease.generation);
    if outcome == ReturnOutcome::Returned {
        let wait = frame_ctx() != Ctx::Atomic;
        tally_return(frame, site);
        crate::arch_without_interrupts(|| {
            page_cache_cpu::free(meta, &KernelZones, &KernelCaches, super::kmem::named_cpu(), frame, wait)
        });
    }
    counted(outcome)
}

fn current_lease_for_frame(frame: PhysFrame) -> FrameLease {
    FrameLease {
        frame,
        generation: frame_meta().map_or(0, |meta| meta.current_generation(pfn(frame))),
    }
}

/// The entry of an allocated frame the slab layer holds, for its slab record.
pub(crate) fn frame_entry(frame: PhysFrame) -> Option<&'static FrameMeta> {
    frame_meta()?.entry(pfn(frame))
}

/// Return a slab page's frame. No logging, formatting or allocation: the
/// slab layer returns pages with its cache lock held and interrupts masked.
pub(crate) fn deallocate_slab_frame(frame: PhysFrame) -> ReturnOutcome {
    return_lease(current_lease_for_frame(frame))
}

/// `deallocate_slab_frame` for a page that was set aside: on to its zone, with
/// what else this CPU's page cache has. From there any request on this CPU would
/// take it, however few frames the zone has.
pub(crate) fn deallocate_set_aside_frame(frame: PhysFrame) -> ReturnOutcome {
    crate::arch_without_interrupts(|| {
        let outcome = deallocate_slab_frame(frame);
        if let (Some(meta), Some(cpu)) = (frame_meta(), super::kmem::named_cpu()) {
            KernelCaches.with(cpu, true, |cache| page_cache_cpu::drain(cache, meta, &KernelZones, true));
        }
        outcome
    })
}

/// Return a leaf whose mapping refcount reached zero without adding logging,
/// formatting, allocation, or blocking lock acquisition to the drain path.
pub(crate) fn deallocate_leaf_frame(frame: PhysFrame) -> ReturnOutcome {
    return_lease(current_lease_for_frame(frame))
}

/// Deallocate a physical frame, returning it to the free pool
///
/// A return goes through the generation transition and fails closed; a
/// refusal leaks rather than risking reuse by two owners. The generation is
/// the one the frame has now, so a second return is refused only until the
/// frame is given out again. After that it takes the frame from its new
/// owner: each caller answers for the frame being its own.
pub fn deallocate_frame(frame: PhysFrame) {
    // Don't deallocate frames below the low memory floor
    if frame.start_address().as_u64() < LOW_MEMORY_FLOOR {
        log::warn!(
            "Refusing to deallocate frame {:#x} below low memory floor",
            frame.start_address().as_u64()
        );
        return;
    }

    if return_lease(current_lease_for_frame(frame)) == ReturnOutcome::Returned {
        log::trace!(
            "Frame allocator: Deallocated frame {:#x}",
            frame.start_address().as_u64()
        );
    }
}

#[cfg(feature = "boot_tests")]
#[path = "frame_allocator_tests.rs"]
mod boot_tests;
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub use boot_tests::run_x86_frame_custody_gate;
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub use boot_tests::run_aarch64_frame_custody_gate;
#[cfg(feature = "boot_tests")]
pub use boot_tests::{
    frame_custody_healthy_counters_test, frame_custody_refusal_gate_test, free_list_len_for_gate,
};

/// Memory statistics for procfs reporting
pub struct MemoryStats {
    /// Total usable memory in bytes
    pub total_bytes: u64,
    /// Frames the zones manage: each frame seeded into the buddy at boot.
    pub managed_frames: usize,
    /// Of those, the frames free now: on a buddy list or in a per-CPU page
    /// cache. `managed_frames - free_frames` are in use (or leaked).
    pub free_frames: usize,
}

impl MemoryStats {
    /// `/proc/meminfo`'s MemFree in kB: the total less the frames in use.
    /// Op 6's reading release records the same figure (`large.rs`).
    pub fn free_kb(&self) -> u64 {
        let used_kb = self.managed_frames.saturating_sub(self.free_frames) as u64 * 4;
        (self.total_bytes / 1024).saturating_sub(used_kb)
    }
}

/// Get current memory statistics for procfs /proc/meminfo
///
/// Returns total usable memory, the frames the zones manage and the frames
/// free now. These can be used to compute total, used, and free memory.
pub fn memory_stats() -> MemoryStats {
    // Calculate total memory from MEMORY_INFO regions (lock-free read)
    let total_bytes = MEMORY_INFO.get().map_or(0, |info| info.total_bytes());
    let zones = zone_counts(true);
    MemoryStats {
        total_bytes,
        managed_frames: zones.iter().map(|z| z.present).sum::<u64>() as usize,
        free_frames: zones.iter().map(|z| z.free + z.cached).sum::<u64>() as usize,
    }
}

/// One zone's frames, for `/proc/meminfo`, `/proc/breenix/kmem` and the
/// OOM record.
#[derive(Clone, Copy, Debug, Default)]
pub struct ZoneStats {
    pub present: u64,
    /// Free on the buddy's lists.
    pub free: u64,
    /// Free in the CPUs' page caches.
    pub cached: u64,
    pub min: u64,
    pub low: u64,
    pub high: u64,
    /// `DMA32`'s reserve against `NORMAL` fallback requests.
    pub reserve: u64,
    pub pressure: bool,
}

/// Each zone's frames. The free counts are the values each zone's last lock
/// hold left, and the cached counts are read under each page cache's lock
/// with `try_lock`, so neither waits for a lock another CPU, or this one,
/// holds: the OOM record reads them in any context. A busy cache is counted
/// as 0.
pub fn zone_stats() -> [ZoneStats; ZONES] {
    zone_counts(false)
}

/// `zone_stats`, waiting for each page cache's lock when `wait` is set, so a
/// count read where waiting is allowed (`memory_stats`) is exact against a
/// remote drain or refill.
fn zone_counts(wait: bool) -> [ZoneStats; ZONES] {
    let mut stats = [ZoneStats::default(); ZONES];
    for (zone, stat) in stats.iter_mut().enumerate() {
        let mirror = &ZONE_MIRROR[zone];
        stat.present = mirror.present.load(Ordering::Relaxed);
        stat.free = mirror.free.load(Ordering::Relaxed);
        stat.min = mirror.min.load(Ordering::Relaxed);
        stat.low = mirror.low.load(Ordering::Relaxed);
        stat.high = mirror.high.load(Ordering::Relaxed);
        stat.reserve = mirror.reserve.load(Ordering::Relaxed);
        stat.pressure = mirror.pressure.load(Ordering::Relaxed);
    }
    for cpu in 0..KernelCaches.count() {
        KernelCaches.with(cpu, wait, |cache| {
            for (zone, stat) in stats.iter_mut().enumerate() {
                stat.cached += cache.zone_frames(zone);
            }
        });
    }
    stats
}

/// Block returns refused by their second pass (4.3), whose frames leak.
pub fn leaked_blocks() -> u64 {
    LEAKED_FRAMES.load(Ordering::Relaxed)
}

/// The zones' lines of `/proc/breenix/kmem` (5.2 to 5.4): for each zone its
/// frames, watermarks and reserve, and its free blocks by order and class;
/// then the page-cache slots. Each zone's blocks are copied under its lock
/// and written after it.
pub(crate) fn write_zone_stats(out: &mut impl core::fmt::Write) -> core::fmt::Result {
    use super::buddy::ORDERS;
    let stats = zone_stats();
    for (zone, stat) in stats.iter().enumerate() {
        if !KernelZones.exists(zone) {
            continue;
        }
        writeln!(
            out,
            "zone_{} present={} free={} cached={} min={} low={} high={} reserve={} pressure={}",
            zone::name(zone), stat.present, stat.free, stat.cached, stat.min, stat.low, stat.high, stat.reserve,
            u8::from(stat.pressure)
        )?;
        let (blocks, steal_reads) = KernelZones
            .with(zone, true, |z| {
                let mut blocks = [[0u64; ORDERS]; super::buddy::CLASSES];
                for class in Mobility::ALL {
                    for (order, count) in blocks[class as usize].iter_mut().enumerate() {
                        *count = z.buddy.blocks(class, order as u8);
                    }
                }
                (blocks, z.buddy.steal_reads())
            })
            .unwrap_or_default();
        for class in Mobility::ALL {
            write!(out, "zone_{}_{}_blocks", zone::name(zone), class.name())?;
            for count in blocks[class as usize] {
                write!(out, " {count}")?;
            }
            writeln!(out)?;
        }
        writeln!(out, "zone_{}_steal_reads {steal_reads}", zone::name(zone))?;
    }
    let published = (0..KernelCaches.count())
        .filter(|&cpu| KernelCaches::slot(cpu).is_some_and(|slot| slot.published.load(Ordering::Acquire)))
        .count();
    writeln!(out, "page_cache_cpu_slots {}", KernelCaches.count())?;
    writeln!(out, "page_cache_cpus_registered {published}")?;
    writeln!(out, "block_returns_leaked {}", leaked_blocks())
}

/// What holds an allocated frame, for the census's `owner` rows: the owners a
/// suite's memory record breaks its frames down by (docs/suites/README.md,
/// "Memory record").
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameOwner {
    /// A process's stack pages, as exec and process creation map them.
    UserStacks = 1,
    /// Other pages mapped into processes: program, heap, anonymous and shared
    /// memory, copy-on-write copies.
    UserPages,
    /// Page-table frames, a process's and the kernel's.
    PageTables,
    /// File pages the per-inode cache holds (`memory::file_map`).
    PageCache,
    /// Kernel and per-CPU stacks.
    KernelStacks,
    /// Device and DMA buffers, and the display's.
    Buffers,
    /// Everything else, the kernel heap's growth among it.
    Other,
}

impl FrameOwner {
    const ALL: [FrameOwner; 7] = [
        FrameOwner::UserStacks,
        FrameOwner::UserPages,
        FrameOwner::PageTables,
        FrameOwner::PageCache,
        FrameOwner::KernelStacks,
        FrameOwner::Buffers,
        FrameOwner::Other,
    ];

    const fn name(self) -> &'static str {
        match self {
            FrameOwner::UserStacks => "user_stacks",
            FrameOwner::UserPages => "user_pages",
            FrameOwner::PageTables => "page_tables",
            FrameOwner::PageCache => "page_cache",
            FrameOwner::KernelStacks => "kernel_stacks",
            FrameOwner::Buffers => "buffers",
            FrameOwner::Other => "other",
        }
    }

    /// The owner of a frame allocated at `file` (as `short_source_path` names
    /// it) that a process page table maps (`mapped`) or does not. A frame
    /// `allocate_frame_for` tagged is that owner instead.
    fn of_site(file: &str, mapped: bool) -> FrameOwner {
        const STACKS: [&str; 3] = ["memory/kernel_stack.rs", "memory/per_cpu_stack.rs", "memory/stack.rs"];
        const BUFFERS: [&str; 4] = ["drivers/", "gpu/", "console/", "syscall/graphics.rs"];
        const TABLES: [&str; 3] = ["memory/process_memory.rs", "memory/kernel_page_table.rs", "/structures/paging/"];
        const USER: [&str; 8] = [
            "memory/anon_map.rs", "elf.rs", "process/fork.rs", "process/manager.rs", "syscall/memory",
            "ipc/shmem/", "interrupts.rs", "memory/cow_stats.rs",
        ];
        if file == "memory/file_map.rs" {
            FrameOwner::PageCache
        } else if STACKS.contains(&file) {
            FrameOwner::KernelStacks
        } else if BUFFERS.iter().any(|prefix| file.starts_with(prefix)) {
            FrameOwner::Buffers
        } else if mapped {
            FrameOwner::UserPages
        } else if TABLES.iter().any(|part| file.contains(part)) {
            FrameOwner::PageTables
        } else if USER.iter().any(|part| file.contains(part)) {
            FrameOwner::UserPages
        } else {
            FrameOwner::Other
        }
    }

    fn from_tag(tag: u8) -> Option<FrameOwner> {
        FrameOwner::ALL.into_iter().find(|owner| *owner as u8 == tag)
    }
}

/// Classify a tracked resident mapping using the same allocation site as the
/// global census. The caller holds the address space stable for the walk.
pub(crate) fn resident_frame_owner(address: PhysAddr) -> Option<FrameOwner> {
    let entry = frame_meta()?.entry(address.as_u64() / 4096)?;
    if entry.state() != ST_ALLOCATED {
        return None;
    }
    if let Some(owner) = FrameOwner::from_tag(entry.owner()) {
        return Some(owner);
    }
    let site = (entry.site() as usize).checked_sub(1)?;
    Some(FrameOwner::of_site(short_source_path(FRAME_SITES[site].get()?.file()), true))
}

/// `allocate_frame`, recording what the caller's frames are for where the
/// census cannot tell it from the caller's source file.
#[track_caller]
pub fn allocate_frame_for(owner: FrameOwner) -> Option<PhysFrame> {
    try_allocate_frame_for(owner).ok()
}

/// Like `allocate_frame_for`, with the allocator's reason for a refused frame.
#[track_caller]
pub(super) fn try_allocate_frame_for(owner: FrameOwner) -> Result<PhysFrame, AllocError> {
    try_allocate_for_site(frame_site(Location::caller()), owner as u8, class_of(owner)).map(FrameLease::frame)
}

/// Live allocator frames above the bootstrap direct-map window.
#[cfg(target_arch = "aarch64")]
pub(crate) fn allocated_high_frames() -> usize {
    use arm64_boot_contract::phys_memory::{DIRECT_MAP_RAM_END, PAGE_SIZE};

    let Some(meta) = frame_meta() else {
        return 0;
    };
    let mut allocated = 0;
    meta.for_each(|pfn, entry| {
        if pfn >= DIRECT_MAP_RAM_END / PAGE_SIZE && entry.state() == ST_ALLOCATED {
            allocated += 1;
        }
    });
    allocated
}

/// Allocated frames by the code that allocated them and by owner, and frames
/// lost to the allocator, read from the frame metadata (`/proc/breenix/frames`).
///
/// `used` is what `/proc/meminfo` counts as in use: the frames the zones
/// manage, less those free on a buddy list or in a page cache. It is `allocated`
/// plus `lost`: frames neither free on a list nor allocated, such as the frames
/// of a block return its second pass refused (4.3). The walk is
/// not atomic against concurrent allocation, so the parts can disagree by the
/// frames allocated or returned while it ran.
pub fn write_frame_census(
    out: &mut dyn core::fmt::Write,
    scratch: &mut crate::fs::procfs::report::Scratch<'_>,
) -> core::fmt::Result {
    let Some(meta) = frame_meta() else {
        return out.write_str("ledger 0\n");
    };
    super::frame_census::write(&CensusSource(meta), out, scratch)
}

/// The frame metadata and the site table, as the census reads them.
struct CensusSource(&'static FrameMetaMap);

/// The census's owner rows, in their order.
const CENSUS_OWNERS: [(u8, &str); FrameOwner::ALL.len()] = {
    let mut owners = [(0u8, ""); FrameOwner::ALL.len()];
    let mut i = 0;
    while i < owners.len() {
        owners[i] = (FrameOwner::ALL[i] as u8, FrameOwner::ALL[i].name());
        i += 1;
    }
    owners
};

impl super::frame_census::Source for CensusSource {
    fn walk(&self, visit: &mut dyn FnMut(super::frame_census::Frame)) {
        use super::frame_census::{Frame, Refs};
        self.0.for_each(|_, entry| {
            if entry.state() == ST_ALLOCATED {
                let refs = match entry.leaf_refs() {
                    0 => Refs::None,
                    LEAF_EXTERNAL => Refs::External,
                    _ => Refs::Owned,
                };
                visit(Frame { site: entry.site(), refs, owner: entry.owner() });
            }
        });
    }

    fn site(&self, slot: usize) -> Option<(&'static str, u32)> {
        let location = FRAME_SITES.get(slot)?.get()?;
        Some((location.file(), location.line()))
    }

    fn site_owner(&self, file: Option<&'static str>, mapped: bool) -> u8 {
        file.map_or(FrameOwner::Other, |file| FrameOwner::of_site(file, mapped)) as u8
    }

    fn owners(&self) -> &[(u8, &'static str)] {
        &CENSUS_OWNERS
    }

    fn used_and_free(&self) -> (usize, usize) {
        let stats = memory_stats();
        (stats.managed_frames.saturating_sub(stats.free_frames), stats.free_frames)
    }
}

/// A kernel source path without `kernel/src/`, and a dependency's (absolute,
/// on the build host) as `<crate directory>/src/...`.
fn short_source_path(file: &'static str) -> &'static str {
    super::frame_census::short_source_path(file)
}

/// A wrapper that allows using the global frame allocator with the mapper
pub struct GlobalFrameAllocator;

// SAFETY: each frame comes from `allocate_claimed`, which takes it off a free
// list and returns it only after its claim, so nobody else has it.
unsafe impl FrameAllocator<Size4KiB> for GlobalFrameAllocator {
    #[track_caller]
    fn allocate_frame(&mut self) -> Option<PhysFrame> {
        allocate_frame()
    }
}

/// Heap metadata retained by the physical allocator, sampled without
/// allocation: the frames in use, then the free lists' and the frame metadata's
/// heap bytes. Both are 0: the metadata and its list links are carved
/// from RAM at boot, outside the heap.
#[cfg(target_arch="x86_64")]
pub(crate) fn heap_footprint() -> [usize; 3] {
    let stats = memory_stats();
    [stats.managed_frames.saturating_sub(stats.free_frames), 0, 0]
}

/// proc_meminfo(5). Count physical pages once even for shared mappings.
/// Read the frame metadata on demand.
pub(crate) fn mapped_page_counts() -> (u64, u64, u64) {
    let (mut anon, mut mapped, mut shared) = (0, 0, 0);
    if let Some(meta) = frame_meta() {
        meta.for_each(|_, e| {
            if e.state() != ST_ALLOCATED {
                return;
            }
            let site = site_file(e.site());
            if site == Some("ipc/shmem/object.rs") {
                shared += 1;
                return;
            }
            if matches!(e.leaf_refs(), 0 | LEAF_EXTERNAL) {
                return;
            }
            let owner = FrameOwner::from_tag(e.owner())
                .or_else(|| site.map(|s| FrameOwner::of_site(s, true)));
            match owner {
                Some(FrameOwner::PageCache) => mapped += 1,
                Some(FrameOwner::UserPages | FrameOwner::UserStacks) => anon += 1,
                _ => {}
            }
        });
    }
    (anon, mapped, shared)
}
