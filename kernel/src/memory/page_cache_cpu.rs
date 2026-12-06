//! Per-CPU page caches (E1 plan 5.4 and 5.4a), with no kernel dependencies;
//! `tools/kmem-host-tests` compiles this file as is. This is the magazine
//! idea of Bonwick and Adams 2001 applied to order-0 frames.
//!
//! Each CPU keeps, per zone and per mobility class, a list of free order-0
//! frames threaded through their metadata and flagged `PCP_CACHED`, so the
//! buddy does not merge them. An allocation pops its own class's list, and an
//! empty list refills `batch` frames of that class under one zone-lock hold.
//! A free goes to the list of the frame's pageblock class, not the class the
//! caller names, and above `high` returns `batch` frames to the buddy. Each
//! cache has its own lock, so any CPU can drain another's without an IPI.
//!
//! A CPU whose cache is not published, or that cannot name itself yet,
//! takes the shared path: the zone lock for each frame (5.4a).
use super::buddy::{Mobility, CLASSES};
use super::frame_meta::{FrameMetaMap, PCP_CACHED};
use super::kmem_core::{AllocError, Ctx};
use super::zone::{self, Want, ZoneLocks, ZONES};

const NONE: u64 = u64::MAX;

/// `batch` for a zone of `frames` frames shared by `cpus` CPUs:
/// clamp(frames / (1024 × CPUs), 8, 64).
pub fn batch_for(frames: u64, cpus: usize) -> u32 {
    (frames / (1024 * cpus.max(1) as u64)).clamp(8, 64) as u32
}

#[derive(Clone, Copy)]
struct List {
    head: u64,
    len: u32,
}

/// One CPU's cached frames.
pub struct PageCache {
    lists: [[List; CLASSES]; ZONES],
    batch: [u32; ZONES],
}

impl PageCache {
    /// A cache with `batch` per zone (`batch_for`); `high` is 4 × `batch`
    /// per list.
    pub const fn new(batch: [u32; ZONES]) -> Self {
        Self { lists: [[List { head: NONE, len: 0 }; CLASSES]; ZONES], batch }
    }

    pub fn batch(&self, zone: usize) -> u32 {
        self.batch[zone]
    }

    pub fn high(&self, zone: usize) -> u32 {
        4 * self.batch[zone]
    }

    pub fn len(&self, zone: usize, class: Mobility) -> u32 {
        self.lists[zone][class as usize].len
    }

    /// Frames cached in `zone`, over its three lists.
    pub fn zone_frames(&self, zone: usize) -> u64 {
        self.lists[zone].iter().map(|list| u64::from(list.len)).sum()
    }

    fn pop(&mut self, map: &FrameMetaMap, zone: usize, class: Mobility) -> Option<u64> {
        let list = &mut self.lists[zone][class as usize];
        if list.head == NONE {
            return None;
        }
        let pfn = list.head;
        let meta = map.entry(pfn)?;
        list.head = meta.link_next();
        list.len -= 1;
        meta.set_flags(0, class as u8);
        meta.set_order(0);
        meta.clear_links();
        Some(pfn)
    }

    /// Put a free order-0 frame on the list of `zone` and `class`. The free
    /// path calls it; the kernel's boot tests call it to put a live frame on a
    /// list, as a corrupt return would, and check the allocation refuses it.
    pub fn put(&mut self, map: &FrameMetaMap, zone: usize, class: Mobility, pfn: u64) {
        let Some(meta) = map.entry(pfn) else { return };
        let list = &mut self.lists[zone][class as usize];
        meta.set_flags(PCP_CACHED, class as u8);
        meta.set_order(0);
        meta.set_link_next(list.head);
        list.head = pfn;
        list.len += 1;
    }

    /// Take `count` frames off one list, for the buddy.
    fn take(&mut self, map: &FrameMetaMap, zone: usize, class: Mobility, count: u32, out: &mut impl FnMut(u64)) -> u32 {
        let mut taken = 0;
        while taken < count {
            let Some(pfn) = self.pop(map, zone, class) else { break };
            out(pfn);
            taken += 1;
        }
        taken
    }
}

/// The CPUs' caches as the allocator reaches them.
pub trait CacheSlots {
    /// The slots, one per CPU the firmware describes.
    fn count(&self) -> usize;
    /// Run `f` on CPU `cpu`'s cache under that cache's lock, with this
    /// CPU's interrupts masked. An empty result means the slot is not
    /// published or, with `wait` false, the lock was busy (one `try_lock`).
    fn with<R>(&self, cpu: usize, wait: bool, f: impl FnOnce(&mut PageCache) -> R) -> Option<R>;
}

/// Pop a frame of `class` from `zone`'s list, refilling `batch` frames of
/// that class from the buddy under one zone-lock hold when it is empty. The
/// refill stops at the zone's `min`: an `Atomic` request's emergency reserve
/// is for its own frame, not for a batch (`allocate` takes that frame from
/// the zone directly).
fn take(cache: &mut PageCache, map: &FrameMetaMap, zones: &impl ZoneLocks, zone: usize, class: Mobility, ctx: Ctx) -> Option<u64> {
    if let Some(pfn) = cache.pop(map, zone, class) {
        return Some(pfn);
    }
    let batch = cache.batch(zone);
    zones.with(zone, ctx.may_wait(), |z| {
        for _ in 0..batch {
            match z.alloc(map, 0, class, Ctx::Normal, false) {
                Some(pfn) => cache.put(map, zone, class, pfn),
                None => break,
            }
        }
    })?;
    cache.pop(map, zone, class)
}

/// One order-0 frame for `class` on CPU `cpu` (or the shared path when
/// no CPU is named), with no slow path. A `NORMAL` request pops its CPU's `NORMAL`
/// list; its fallback to `DMA32` takes one frame from the zone directly, so
/// the fallback reserve is checked for each frame. The frame is left free in
/// its state word with order 0, for the caller to claim.
pub fn allocate(
    map: &FrameMetaMap,
    zones: &impl ZoneLocks,
    caches: &impl CacheSlots,
    cpu: Option<usize>,
    want: Want,
    class: Mobility,
    ctx: Ctx,
) -> Result<u64, AllocError> {
    let (tried, count) = zone::order(zones, want);
    let mut busy = false;
    for &(zone, fallback) in &tried[..count] {
        if !zones.exists(zone) {
            continue;
        }
        if !fallback {
            if let Some(Some(pfn)) = cpu.and_then(|cpu| caches.with(cpu, true, |cache| take(cache, map, zones, zone, class, ctx))) {
                return Ok(pfn);
            }
        }
        match zones.with(zone, ctx.may_wait(), |z| z.alloc(map, 0, class, ctx, fallback)) {
            Some(Some(pfn)) => return Ok(pfn),
            Some(None) => {}
            None => busy = true,
        }
    }
    // A zone whose lock an `Atomic` request could not take may still have
    // frames: that is a refused step, not exhaustion.
    Err(if busy { AllocError::Refused } else { zone::no_frames(zones, want, 0) })
}

/// Up to `out.len()` order-0 frames of `class` for pages a fault maps ahead
/// of itself (`memory::fault_ahead`), stored in `out` from the front, with
/// no slow path. Each zone in `want`'s order is read and taken from under
/// one hold of its lock, and gives frames only while it holds its low
/// watermark plus its fallback reserve: first the frames already on CPU
/// `cpu`'s list, which leave the zone's count as it is, then the zone's
/// own, each leaving it at or above that floor. No CPU's list is refilled,
/// since a refill moves `batch` frames toward `min` before any level is
/// read. Returns how many were written. Each frame is left free in its state
/// word with order 0, for the caller to claim.
pub fn allocate_ahead(
    map: &FrameMetaMap,
    zones: &impl ZoneLocks,
    caches: &impl CacheSlots,
    cpu: Option<usize>,
    request: (Want, Mobility, Ctx),
    out: &mut [u64],
) -> usize {
    let (want, class, ctx) = request;
    let (tried, count) = zone::order(zones, want);
    let mut taken = 0;
    for &(zone, fallback) in &tried[..count] {
        if taken == out.len() {
            break;
        }
        if !zones.exists(zone) {
            continue;
        }
        let rest = &mut out[taken..];
        let cached = match cpu.filter(|_| !fallback) {
            Some(cpu) => caches.with(cpu, ctx.may_wait(), |cache| take_ahead(Some(cache), map, zones, zone, class, ctx, &mut *rest)),
            None => None,
        };
        taken += match cached {
            Some(got) => got,
            None => take_ahead(None, map, zones, zone, class, ctx, rest),
        };
    }
    taken
}

/// `allocate_ahead` in one zone, under one hold of its lock: 0 frames while
/// the zone is below its low watermark plus its reserve, else `cache`'s
/// frames of `class` first, then the zone's down to that floor.
fn take_ahead(
    mut cache: Option<&mut PageCache>,
    map: &FrameMetaMap,
    zones: &impl ZoneLocks,
    zone: usize,
    class: Mobility,
    ctx: Ctx,
    out: &mut [u64],
) -> usize {
    zones
        .with(zone, ctx.may_wait(), |z| {
            let floor = z.marks().low.saturating_add(z.reserve_frames());
            if z.free_frames() < floor {
                return 0;
            }
            let mut taken = 0;
            if let Some(cache) = cache.as_deref_mut() {
                while taken < out.len() {
                    let Some(pfn) = cache.pop(map, zone, class) else { break };
                    out[taken] = pfn;
                    taken += 1;
                }
            }
            // `alloc`'s own floor, `min`, lies under this one.
            while taken < out.len() && z.free_frames() > floor {
                let Some(pfn) = z.alloc(map, 0, class, Ctx::Normal, false) else { break };
                out[taken] = pfn;
                taken += 1;
            }
            taken
        })
        .unwrap_or(0)
}

/// Return an order-0 frame, free in its state word, to CPU `cpu`'s list of
/// its pageblock's class, or to the buddy when no CPU is named or its slot
/// is unpublished.
/// Above `high` the list gives `batch` frames back under one zone-lock hold;
/// with `wait` false that lock is taken with `try_lock`, and a busy zone
/// leaves the list long until the next free.
pub fn free(map: &FrameMetaMap, zones: &impl ZoneLocks, caches: &impl CacheSlots, cpu: Option<usize>, pfn: u64, wait: bool) {
    let Some(meta) = map.entry(pfn) else { return };
    let (zone, class) = (meta.zone() as usize, Mobility::from_u8(meta.block_class()));
    let cached = cpu.and_then(|cpu| {
        caches.with(cpu, true, |cache| {
            cache.put(map, zone, class, pfn);
            if cache.len(zone, class) > cache.high(zone) {
                let batch = cache.batch(zone);
                give_back(cache, map, zones, zone, class, batch, wait);
            }
        })
    });
    if cached.is_none() {
        meta.set_flags(0, class as u8);
        free_to_zone(map, zones, zone, pfn);
    }
}

/// Give a frame to its zone's buddy, waiting for the zone lock: a frame
/// whose return has moved it to free must reach a list.
fn free_to_zone(map: &FrameMetaMap, zones: &impl ZoneLocks, zone: usize, pfn: u64) {
    zones.with(zone, true, |z| z.free(map, pfn, 0));
}

/// Move up to `count` frames of one list to the buddy, under one zone-lock
/// hold. Returns the frames moved.
fn give_back(cache: &mut PageCache, map: &FrameMetaMap, zones: &impl ZoneLocks, zone: usize, class: Mobility, count: u32, wait: bool) -> u64 {
    zones
        .with(zone, wait, |z| u64::from(cache.take(map, zone, class, count, &mut |pfn| z.free(map, pfn, 0))))
        .unwrap_or(0)
}

/// Empty a cache into the buddy, one zone-lock hold per list. Returns the
/// frames moved.
pub fn drain(cache: &mut PageCache, map: &FrameMetaMap, zones: &impl ZoneLocks, wait: bool) -> u64 {
    let mut moved = 0;
    for zone in 0..ZONES {
        for class in Mobility::ALL {
            let len = cache.len(zone, class);
            if len != 0 {
                moved += give_back(cache, map, zones, zone, class, len, wait);
            }
        }
    }
    moved
}

/// 7.2 steps 1 and 2 for the page caches: drain CPU `own`'s cache, waiting
/// for its lock when `ctx` may wait, then, unless `ctx` is `Atomic`, each
/// other CPU's under that CPU's lock taken with `try_lock`, skipping a CPU
/// in its fast path rather than waiting for it. Returns the frames moved.
pub fn drain_cpus(map: &FrameMetaMap, zones: &impl ZoneLocks, caches: &impl CacheSlots, own: Option<usize>, ctx: Ctx) -> u64 {
    let wait = ctx.may_wait();
    let mut moved = own.and_then(|cpu| caches.with(cpu, wait, |cache| drain(cache, map, zones, wait))).unwrap_or(0);
    if ctx == Ctx::Atomic {
        return moved;
    }
    for cpu in (0..caches.count()).filter(|&cpu| Some(cpu) != own) {
        moved += caches.with(cpu, false, |cache| drain(cache, map, zones, true)).unwrap_or(0);
    }
    moved
}

/// 7.2's slow path between two attempts: drain the page caches
/// (`drain_cpus`), then, when `ctx` may shrink, run `reclaim` and drain
/// again. A shrinker frees through the page caches, and a free below a
/// list's `high` stays there, so without the second drain a retry that
/// reads only the buddy (a run, a block, or a `NORMAL` request's fallback)
/// misses the frames reclaim freed. Returns the frames moved or freed.
fn release(map: &FrameMetaMap, zones: &impl ZoneLocks, caches: &impl CacheSlots, cpu: Option<usize>, ctx: Ctx, reclaim: impl FnOnce() -> usize) -> u64 {
    let mut freed = drain_cpus(map, zones, caches, cpu, ctx);
    if ctx.may_shrink() {
        freed += reclaim() as u64;
        drain_cpus(map, zones, caches, cpu, ctx);
    }
    freed
}

/// `count` exactly contiguous frames from the zones `want` allows (5.6),
/// with the slow path of 7.2: on a miss `release`, and try once more.
pub fn alloc_run_or_reclaim(
    map: &FrameMetaMap,
    zones: &impl ZoneLocks,
    caches: &impl CacheSlots,
    cpu: Option<usize>,
    want: Want,
    count: u64,
    reclaim: impl FnOnce() -> usize,
) -> Result<(u64, usize), AllocError> {
    let attempt = || zone::alloc_run(map, zones, want, count, Ctx::Normal);
    if let Ok(found) = attempt() {
        return Ok(found);
    }
    release(map, zones, caches, cpu, Ctx::Normal, reclaim);
    attempt()
}

/// One allocation of 2^order frames with the slow path of 7.2 for frames:
/// try once; on a miss drain this CPU's cache and then the others'
/// (`drain_cpus`), then, for a `Normal` request, run `reclaim` (the
/// shrinkers, 7.2 steps 3 and 4) and drain again (`release`); and try once
/// more if any frame came back. Order 0 uses the page caches; larger orders use the zones
/// directly. `NoReclaim` skips `reclaim`; `Atomic` drains only its own
/// cache, with `try_lock`, and its retry may use the emergency reserve.
pub fn allocate_or_reclaim(
    map: &FrameMetaMap,
    zones: &impl ZoneLocks,
    caches: &impl CacheSlots,
    cpu: Option<usize>,
    request: (Want, u8, Mobility, Ctx),
    reclaim: impl FnOnce() -> usize,
) -> Result<(u64, usize), AllocError> {
    let (want, order, class, ctx) = request;
    let attempt = || -> Result<(u64, usize), AllocError> {
        if order == 0 {
            let pfn = allocate(map, zones, caches, cpu, want, class, ctx)?;
            Ok((pfn, map.entry(pfn).map_or(0, |meta| meta.zone() as usize)))
        } else {
            zone::alloc_block(map, zones, want, order, class, ctx)
        }
    };
    let error = match attempt() {
        Ok(found) => return Ok(found),
        Err(error) => error,
    };
    if release(map, zones, caches, cpu, ctx, reclaim) == 0 {
        return Err(error);
    }
    attempt()
}

/// `attempt`, and after each refusal for want of frames a waiting reclaim
/// pass (`wait`, E1 7.2 step 4b and E3 plan 12.4) and another attempt,
/// while each pass frees frames and until the passes have freed as many
/// frames as `reclaimable` counted at the first refusal (DEV-275(3)). Frames
/// a pass frees need not form the block or run a request needs, so the
/// passes go on until a pass forms it or reclaim has given back what it
/// held, rather than for a fixed count. `wait` returns the frames it freed;
/// a caller that may not wait passes one that returns 0, or a `reclaimable`
/// that counts 0. Another error is returned at once: reclaim cannot fix it.
/// claim-lint:ok: tools/kmem-host-tests/tests/buddy_zones.rs a_block_request_waits_through_passes_that_free_no_block.
pub fn retry_while_reclaiming<T>(
    mut attempt: impl FnMut() -> Result<T, AllocError>,
    mut wait: impl FnMut() -> usize,
    reclaimable: impl FnOnce() -> usize,
) -> Result<T, AllocError> {
    let mut error = match attempt() {
        Err(error @ AllocError::NoFrames { .. }) => error,
        result => return result,
    };
    let mut left = reclaimable();
    while left > 0 {
        let freed = wait();
        if freed == 0 {
            break;
        }
        left = left.saturating_sub(freed);
        match attempt() {
            Err(next @ AllocError::NoFrames { .. }) => error = next,
            result => return result,
        }
    }
    Err(error)
}

/// What a waiting step (E1 7.2 step 4b, E3 plan 12.4) can reclaim for one
/// request, each counted in frames freed in a zone the request can use. The
/// kernel's is `frame_allocator::ZoneReclaim`; host tests give their own.
pub trait WaitingReclaim {
    /// Flush the kernel's pending unmaps (`kva::flush_pending_for`).
    fn flush_unmaps(&self) -> usize;
    /// The page cache's walk for `ask` frames (`file_map::reclaim_for_allocation`).
    fn walk_pages(&self, ask: usize) -> usize;
    /// The block cache's walk for `ask` frames (`cache_kernel::reclaim_for_allocation`).
    fn walk_blocks(&self, ask: usize) -> usize;
    /// The frames on the lists the two walks visit.
    fn listed(&self) -> usize;
    /// The frames the pending unmaps hold, in any zone: part of the bound.
    fn pending_unmaps(&self) -> usize;
}

/// The waiting step of a request for `frames` frames: `attempt`, and after
/// each refusal for want of frames a waiting pass (`waiting_pass`) and
/// another attempt, under `retry_while_reclaiming`'s stopping rule, bounded
/// by `reclaimable`. `attempt` is told whether it may run the shrinkers: only
/// the first may, since E1's registry is blind to zones. A request that may
/// not `wait` makes its one attempt.
pub fn wait_for_reclaim<T>(
    frames: usize,
    wait: bool,
    reclaim: &impl WaitingReclaim,
    mut attempt: impl FnMut(bool) -> Result<T, AllocError>,
) -> Result<T, AllocError> {
    let mut pass = 0u32;
    let mut first = true;
    retry_while_reclaiming(
        || attempt(core::mem::replace(&mut first, false)),
        || {
            let freed = waiting_pass(frames, pass, reclaim);
            pass = pass.saturating_add(1);
            freed
        },
        || if wait { reclaimable(reclaim) } else { 0 },
    )
}

/// Waiting pass `pass` of a request for `frames` frames. First the kernel's
/// pending unmaps are flushed: their frames cost no cache, and on x86 the
/// first attempt's shrinkers can meet their target with scattered slab
/// frames and stop before the pending unmaps that hold an aligned block
/// (DEV-281 (X)). A flush that frees frames in a usable zone is the pass, so
/// the next attempt sees them before any cache is evicted. Otherwise the
/// page cache's walk runs, and the block cache's on each pass for more than
/// one frame (a block cache entry can give back the whole block the page
/// cache's scattered frames do not form) and for one frame when the page
/// cache freed 0. Each walk stops once it frees what it was asked or has
/// walked its lists in full, so a pass that frees 0 flushed the pending
/// unmaps of each window whose lock was free and walked each list. The ask
/// doubles with each pass. Returns the
/// frames freed in a zone the request can use.
fn waiting_pass(frames: usize, pass: u32, reclaim: &impl WaitingReclaim) -> usize {
    let unmapped = reclaim.flush_unmaps();
    if unmapped > 0 {
        return unmapped;
    }
    let ask = frames.max(1).saturating_mul(1usize << pass.min(16));
    let pages = reclaim.walk_pages(ask);
    let blocks = if frames > 1 || pages == 0 { reclaim.walk_blocks(ask) } else { 0 };
    pages + blocks
}

/// The bound on a waiting step's frees: the frames on the walks' lists and
/// the frames pending unmap. The pending count includes zones the request
/// cannot use, which only loosens the bound: a pass still counts only usable
/// frames, and a flushed batch does not come back.
fn reclaimable(reclaim: &impl WaitingReclaim) -> usize {
    reclaim.listed().saturating_add(reclaim.pending_unmaps())
}
