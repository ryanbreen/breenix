//! The span layer's map, unmap, drain and reading-release paths and the
//! `/proc/breenix/kmem` rows they keep, moved verbatim from large.rs
//! (DEV-359(4)(b)). The names they use from outside this file come from
//! large.rs through `use super::*`, so tests/span_release_interleaving_test.py builds this
//! file whole against its own frames, windows, arena and atomics.

use super::*;

/// An arena's spans, block bytes and slack pages as a reading release left
/// them, read under the arena's lock in the same hold as the release, and
/// the release's epoch (DEV-144(2)).
#[derive(Clone, Copy)]
pub(super) struct Released {
    pub(super) epoch: u64,
    pub(super) spans: usize,
    pub(super) used: usize,
    pub(super) slack: usize,
}

/// Spans made and given back, for `/proc/breenix/kmem`.
pub(super) static SPANS_MAPPED: AtomicU64 = AtomicU64::new(0);
pub(super) static SPANS_UNMAPPED: AtomicU64 = AtomicU64::new(0);

/// The last reading release's epoch, and the last one that was complete.
pub(super) static RELEASE_LAST: AtomicU64 = AtomicU64::new(0);
pub(super) static RELEASE_COMPLETE: AtomicU64 = AtomicU64::new(0);
/// MemFree in pages as the last complete reading release left it.
pub(super) static RELEASE_FREE: AtomicU64 = AtomicU64::new(0);
pub(super) static RELEASE_KVA_TABLES: AtomicU64 = AtomicU64::new(0);
pub(super) static RELEASE_PAGEDAEMON: AtomicU64 = AtomicU64::new(0);
pub(super) static RELEASE_READAHEAD: AtomicU64 = AtomicU64::new(0);

/// The times a reading release takes the slab classes' stamp and its free
/// count while a slab page operation moved, or was in flight, between them.
const SLAB_STAMP_TRIES: usize = 4;
/// The spins a reading release waits, across its tries, for slab page
/// operations in flight at its check to end (`kmem::slab_pages_settled`).
/// A take or return holds its operation for one frame allocator call; past
/// this bound the release stays incomplete, as it did before it waited.
const SLAB_SETTLE_SPINS: usize = 1 << 16;
/// The stamps reading releases took again after the first, and the releases
/// whose stamp did not hold still in its tries (`span_release ... slab_stamp_retries=
/// slab_stamp_failed=`), so a run can tell an incomplete release this step
/// made from the others.
pub(super) static SLAB_STAMP_RETRIES: AtomicU64 = AtomicU64::new(0);
pub(super) static SLAB_STAMP_FAILED: AtomicU64 = AtomicU64::new(0);
/// The spins reading releases waited for slab page operations in flight, in
/// total and the most in one release (`span_release ... slab_settle_spins=
/// slab_settle_spins_max=`), against `SLAB_SETTLE_SPINS` (DEV-166(5)).
pub(super) static SLAB_SETTLE_SPUN: AtomicU64 = AtomicU64::new(0);
pub(super) static SLAB_SETTLE_SPUN_MAX: AtomicU64 = AtomicU64::new(0);
/// Whether a reading release is running (`ReleaseTurn`).
pub(super) static RELEASING: AtomicBool = AtomicBool::new(false);
/// Span operations begun and ended (`SpanOp`).
pub(super) static SPAN_OPS_BEGUN: AtomicU64 = AtomicU64::new(0);
pub(super) static SPAN_OPS_ENDED: AtomicU64 = AtomicU64::new(0);

/// One span map or unmap in progress: from before it changes a span's
/// frames or an arena's spans until after its last such change, the arena
/// adopting a new span included. A reading release is complete only when
/// the begun and ended counts were equal at its start and the begun count
/// grew by its own unmaps alone before it read its free count: an operation
/// straddling it moves the free count by a span its stamps do not show (the
/// review of f498c4d71).
struct SpanOp(());

impl SpanOp {
    fn begin() -> Self {
        SPAN_OPS_BEGUN.fetch_add(1, Ordering::SeqCst);
        core::sync::atomic::fence(Ordering::SeqCst);
        SpanOp(())
    }
}

impl Drop for SpanOp {
    fn drop(&mut self) {
        SPAN_OPS_ENDED.fetch_add(1, Ordering::SeqCst);
    }
}

/// The running reading release's turn, taken with one compare-exchange; a
/// release that finds another running returns incomplete (EAGAIN) at once
/// rather than wait. So a published free count, epoch and arena rows come
/// from one release (the review of f498c4d71).
struct ReleaseTurn(());

impl ReleaseTurn {
    fn take() -> Option<Self> {
        RELEASING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).ok().map(|_| ReleaseTurn(()))
    }
}

impl Drop for ReleaseTurn {
    fn drop(&mut self) {
        RELEASING.store(false, Ordering::SeqCst);
    }
}

/// Span frames per span.
const SPAN_FRAMES: isize = (SPAN_BYTES / 4096) as isize;

/// Map a new span: 2 MiB of the span window, backed by 512 order-0 frames
/// mapped 4 KiB at a time (6.4). The window's flush gives a span's frames
/// back one at a time, so an order-9 block under one 2 MiB leaf would need
/// a block return there; the plan's E1-9 decisions record why that waits.
fn map_span(ctx: Ctx) -> Result<Unmapped<Allocation>, AllocError> {
    let span = SPAN_BYTES as u64;
    let allocation = kva::reserve(WindowId::Span, span, span, ctx)?;
    let mut frames = match Frames::take(span / PAGE) {
        Ok(frames) => frames,
        Err(error) => {
            kva::release(WindowId::Span, allocation, ctx);
            return Err(error);
        }
    };
    if let Err(error) = kva::map(&allocation, span, |_| frames.pop(), ctx) {
        frames.give_back();
        kva::release(WindowId::Span, allocation, ctx);
        return Err(error);
    }
    SPANS_MAPPED.fetch_add(1, Ordering::Relaxed);
    kmem::note_heap_frames(SPAN_FRAMES);
    // SAFETY: the span window hands out 2 MiB-aligned spans.
    let base = unsafe { NonNull::new_unchecked(allocation.start as *mut u8) };
    Ok(Unmapped { base, token: allocation, unmapped_pages: 0 })
}

/// The frames a span given back still maps: those its purged runs did not
/// already give back.
fn mapped_frames(span: &Unmapped<Allocation>) -> isize {
    SPAN_FRAMES - span.unmapped_pages as isize
}

/// Give a span back to the span window; its frames return after the flush.
fn unmap_span(span: Unmapped<Allocation>, ctx: Ctx) {
    SPANS_UNMAPPED.fetch_add(1, Ordering::Relaxed);
    kmem::note_heap_frames(-mapped_frames(&span));
    kva::release(WindowId::Span, span.token, ctx);
}

/// The runs one `purge_arena` pass holds and unmaps before its flush.
const PURGE_RUNS: usize = 32;
/// Purges and the frames they gave back, and recommits and the frames they
/// mapped, for `/proc/breenix/kmem`.
pub(super) static PURGES: AtomicU64 = AtomicU64::new(0);
pub(super) static PURGED_FRAMES: AtomicU64 = AtomicU64::new(0);
pub(super) static RECOMMITS: AtomicU64 = AtomicU64::new(0);
pub(super) static RECOMMITTED_FRAMES: AtomicU64 = AtomicU64::new(0);

/// The slack a reading release leaves an arena: one span's pages, the most
/// a suite's verdict lets an arena's slack grow (`SPAN_SLACK_GROWTH_LIMIT_PAGES`
/// in libs/libbreenix/src/suite_memory.rs). An arena at or under it keeps its
/// pages mapped as before; one over it, which holds spans its live blocks no
/// longer fill, gives the excess back (#3705). Either way the release gives
/// back each whole free page a recommit mapped (`SpanArena::purge`): with a
/// span or less of slack, a held run mapped again for a block since freed
/// would otherwise stay mapped, and a reading counts it (sweep 1 at
/// 3b3cd6554: 342 such pages in ui-testing on the R240). An arena that
/// maps more pages than at its last reading release also gives back the
/// free ones it mapped since, down to the slack it had then
/// (`SpanArena::reading_keep`).
const READING_SLACK_PAGES: usize = SPAN_FRAMES as usize;

/// Give whole free pages inside `arena`'s spans back to the frame allocator
/// until its slack is at most `keep` pages (`SpanArena::purge`), under the
/// arena's lock, which the caller holds until this returns: each pass holds
/// up to `PURGE_RUNS` runs, then unmaps and flushes them and frees their
/// frames (`kva::purge`) before the next pass or the lock's release, so no
/// allocation reaches a run whose frame is gone and no recommit maps over a
/// leaf still awaiting its flush. Returns the frames freed.
fn purge_arena(arena: &mut SpanArena, keep: usize) -> usize {
    let mut freed = 0;
    loop {
        let mut runs = [(0u64, 0u64); PURGE_RUNS];
        let mut listed = 0;
        let held = arena.purge(PURGE_RUNS, keep, |token, offset, len| {
            runs[listed] = (token.start + offset as u64, len as u64);
            listed += 1;
        });
        if held == 0 {
            break;
        }
        let frames = kva::purge(&runs[..listed]);
        kmem::note_heap_frames(-(frames as isize));
        PURGES.fetch_add(1, Ordering::Relaxed);
        PURGED_FRAMES.fetch_add(frames as u64, Ordering::Relaxed);
        freed += frames;
        if held < PURGE_RUNS {
            break;
        }
    }
    freed
}

/// 7.2 step 2 for the span arenas: each arena's kept empty span back to the
/// span window, and the free pages inside its other spans back to the frame
/// allocator, with `try_lock` on the arena and the window, so a busy one is
/// skipped. Returns the frames free now.
pub(super) fn drain_retained() -> usize {
    let mut freed = 0;
    for id in arena_ids() {
        freed += with_arena(id, false, |arena| {
            let kept = match arena.take_retained().map(try_unmap_kept) {
                Some(Ok(frames)) => frames,
                Some(Err(span)) => {
                    // SAFETY: the span is still mapped and its record intact.
                    unsafe { arena.restore(span) };
                    0
                }
                None => 0,
            };
            let _op = SpanOp::begin();
            kept + purge_arena(arena, 0)
        })
        .unwrap_or(0);
    }
    freed
}

/// Give a kept empty span back to the span window with `try_lock`.
/// Returns the frames free now; a busy window returns the span.
fn try_unmap_kept(span: Unmapped<Allocation>) -> Result<usize, Unmapped<Allocation>> {
    let _op = SpanOp::begin();
    let (base, unmapped_pages, frames) = (span.base, span.unmapped_pages, mapped_frames(&span));
    match kva::try_release(WindowId::Span, span.token) {
        Ok(freed) => {
            SPANS_UNMAPPED.fetch_add(1, Ordering::Relaxed);
            kmem::note_heap_frames(-frames);
            Ok(freed)
        }
        Err(token) => Err(Unmapped { base, token, unmapped_pages }),
    }
}

/// Serve `layout` from pages of one of arena `id`'s held runs mapped again
/// (`SpanArena::recommit`), when the arena has a run long enough. Without
/// one, or after another CPU took it, the caller maps a new span. The frames are taken before the arena's lock and the leftover
/// given back after it.
fn recommit_allocate(id: usize, layout: Layout, ctx: Ctx) -> Result<Option<NonNull<u8>>, AllocError> {
    let Some(pages) = with_arena(id, ctx.may_wait(), |arena| arena.recommit_pages(layout)).flatten() else {
        return Ok(None);
    };
    if !ctx.may_map() {
        return Ok(None);
    }
    let _op = SpanOp::begin();
    let mut frames = Frames::take(pages as u64)?;
    let served = with_arena(id, true, |arena| {
        let mapped = arena.recommit(layout, pages, |token, offset, len| {
            kva::map_at(token, offset as u64, len as u64, |_| frames.pop(), ctx).is_ok()
        });
        mapped.map(|mapped| (mapped, arena.allocate(layout).ok()))
    })
    .expect("a waiting arena lock is always taken");
    if let Some((mapped, _)) = served {
        kmem::note_heap_frames(mapped as isize);
        RECOMMITS.fetch_add(1, Ordering::Relaxed);
        RECOMMITTED_FRAMES.fetch_add(mapped as u64, Ordering::Relaxed);
    }
    frames.give_back();
    Ok(served.and_then(|(_, block)| block))
}

/// Each arena's kept empty span back to the span window, and the window's
/// pending frames back to the frame allocator, for a suite's memory reading
/// (DEV-141(3)). An arena keeps one empty span by design (6.4), so a suite
/// whose peak needed one more span on a CPU leaves it kept: 512 pages short
/// with no retained object. An arena's only span goes too when it is empty
/// (`release_retained`): kept, it is capacity a leak fills unseen. Spans
/// holding a live block stay and count, less the whole free pages inside
/// them, which `purge_arena` gives back to the frame allocator (#3705): a
/// span stays mapped for its live blocks only, wherever the transients
/// beside them were freed.
///
/// The arenas' locks and the window's are taken with `try_lock`, as the
/// drain takes them. Returns whether the release was complete: false when
/// a busy lock left a kept span a later release could give back, which
/// would offset a leak between two readings (#3421's rule).
///
/// Each arena whose release was complete records, in the same lock hold,
/// its spans, block bytes (held runs included, `SpanArena::block_bytes`)
/// and slack with this release's epoch, and a
/// complete release publishes its epoch (`write_stats`'s `span_release`
/// and `span_slack_<arena>` rows). A reading counts span blocks by those
/// bytes (DEV-144(2)). They are taken here rather than when the reader asks
/// because the reader's own buffer is a span block: read live, it would sit
/// in some arena's bytes, or map a span the free count read before it had
/// not seen.
///
/// A complete release also records MemFree's figure after its flush
/// (`span_release ... free_pages=`), which a reading takes as its free
/// count. Read later from `/proc/meminfo`, the free count could include a
/// span mapped after this release and given back by the next one, which
/// moves neither release's stamps (the review of 03982e437). A span map or
/// unmap by anyone else in progress at the start of this pass, or begun
/// before its free count, could have moved that count by a span no
/// arena's stamp shows (`SpanOp`), so the release is then not complete;
/// so is a release that finds another one running (`ReleaseTurn`).
///
/// Just before its free count it also stamps each slab size class's slabs,
/// live objects and empty slabs with its epoch (`kmem::stamp_slab_classes`,
/// DEV-158(2)(a)). A stamp refused, or a slab page taken or given back
/// between the stamp and the free count or still being, takes both again,
/// up to [`SLAB_STAMP_TRIES`] times; the last try's failure leaves the
/// release incomplete.
pub fn release_kept_spans() -> bool {
    let Some(_turn) = ReleaseTurn::take() else { return false };
    let epoch = RELEASE_LAST.fetch_add(1, Ordering::SeqCst) + 1;
    // Ended before begun: equal counts mean 0 operations in progress here.
    let ended = SPAN_OPS_ENDED.load(Ordering::SeqCst);
    let begun = SPAN_OPS_BEGUN.load(Ordering::SeqCst);
    let mut own = 0;
    let mut complete = begun == ended;
    for id in arena_ids() {
        complete &= with_locked(id, false, |locked| {
            let done = locked.arena.release_retained(|span| {
                own += 1;
                try_unmap_kept(span).map(|_| ())
            });
            // The free pages past one span's slack inside the spans that
            // stay, those the arena mapped since its last reading release
            // past the slack it had then (`SpanArena::reading_keep`), and
            // the whole free pages a recommit mapped, in the same hold as
            // the stamp: their frames are free before the free count.
            let keep = locked.arena.reading_keep(READING_SLACK_PAGES);
            purge_arena(&mut locked.arena, keep);
            if done {
                locked.arena.note_reading();
                let arena = &locked.arena;
                locked.released = Released { epoch, spans: arena.spans(), used: arena.block_bytes(), slack: arena.slack_pages() };
            }
            done
        })
        .unwrap_or(false);
    }
    // x86 gives an unmapped span's frames back only at the window's flush,
    // and ARM64's flush in `try_release` is skipped when the lock is busy.
    kva::flush(WindowId::Span);
    // The size classes' slabs and live objects with the same free count
    // (DEV-158(2)(a)): a slab page taken or given back by anyone between the
    // stamp and the free count, or an operation still in flight, could move
    // that count by a page no class's stamp shows. The stamp and the free
    // count are then taken again, up to `SLAB_STAMP_TRIES` times, so an
    // operation that ends finds the release retrying rather than missed
    // (the round 2 review of #3443, Major 8); one still moving at the last
    // try leaves the release incomplete. An operation in flight at the check
    // that has moved no page is waited out, for up to `SLAB_SETTLE_SPINS`
    // spins across the tries, rather than spending a try: a take may yet find
    // no frame (the review of f6fb77e57, Major 8).
    let mut free = 0;
    let mut slab_stamped = false;
    let mut cache = None;
    let mut settle_spins = 0;
    for attempt in 0..SLAB_STAMP_TRIES {
        if attempt > 0 {
            SLAB_STAMP_RETRIES.fetch_add(1, Ordering::Relaxed);
        }
        let slab_ops = kmem::release_slab_stamp_begin();
        let stamped = kmem::stamp_slab_classes(epoch);
        let observed_cache = cache_stamp();
        free = frame_allocator::memory_stats().free_kb() / 4;
        core::sync::atomic::fence(Ordering::SeqCst);
        cache = observed_cache.filter(|observed| Some(*observed) == cache_stamp());
        slab_stamped = stamped && kmem::slab_pages_settled(slab_ops, || {
            settle_spins += 1;
            core::hint::spin_loop();
            settle_spins <= SLAB_SETTLE_SPINS
        });
        if slab_stamped && cache.is_some() {
            break;
        }
        core::hint::spin_loop();
    }
    if !slab_stamped {
        SLAB_STAMP_FAILED.fetch_add(1, Ordering::Relaxed);
    }
    SLAB_SETTLE_SPUN.fetch_add(settle_spins as u64, Ordering::Relaxed);
    SLAB_SETTLE_SPUN_MAX.fetch_max(settle_spins as u64, Ordering::Relaxed);
    complete &= slab_stamped;
    complete &= SPAN_OPS_BEGUN.load(Ordering::SeqCst) == begun + own;
    let Some(((_, tables), (daemon, ahead))) = cache else { return false };
    if complete {
        RELEASE_FREE.store(free, Ordering::SeqCst);
        RELEASE_KVA_TABLES.store(tables, Ordering::SeqCst);
        RELEASE_PAGEDAEMON.store(daemon, Ordering::SeqCst);
        RELEASE_READAHEAD.store(ahead, Ordering::SeqCst);
        RELEASE_COMPLETE.store(epoch, Ordering::SeqCst);
    }
    complete
}

pub(super) fn span_allocate(layout: Layout, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
    let ctx = kva::lowered(ctx);
    let wait = ctx.may_wait();
    let id = crate::arch_without_interrupts(local_arena);
    match with_arena(id, wait, |arena| arena.allocate(layout)) {
        Some(Ok(ptr)) => return Ok(ptr),
        Some(Err(Miss::TooLarge)) => return Err(AllocError::Refused),
        Some(Err(Miss::NeedSpan)) => {}
        None => return Err(kmem::STATS.refuse(ctx)),
    }
    // Pages a purge gave back come before a new span's 512.
    if let Some(ptr) = recommit_allocate(id, layout, ctx)? {
        return Ok(ptr);
    }
    // Held through the adopt, or the unmap of a span it refused.
    let _op = SpanOp::begin();
    let span = map_span(ctx)?;
    // SAFETY: a new span, mapped and owned by this arena from here on.
    match with_arena(id, true, |arena| unsafe { arena.adopt(span.base, span.token, layout) }) {
        Some(Ok(ptr)) => Ok(ptr),
        Some(Err(span)) => {
            unmap_span(span, ctx);
            Err(AllocError::Refused)
        }
        None => unreachable!("a waiting arena lock is always taken"),
    }
}

pub(super) unsafe fn span_free(ptr: NonNull<u8>, layout: Layout) {
    let id = unsafe { span_arena::owner::<Allocation>(ptr) };
    // A span the free takes from the arena begins its unmap in the same
    // lock hold, so no reading release stamps the arena between the two.
    let result = with_arena(id, true, |arena| {
        unsafe { arena.free(ptr, layout.size()) }.map(|span| span.map(|span| (span, SpanOp::begin())))
    })
    .expect("a waiting arena lock is always taken");
    match result {
        Ok(Some((span, _op))) => unmap_span(span, Ctx::Normal),
        Ok(None) => {}
        Err(mismatch) => panic!(
            "span arena: block {:#x} holds {} bytes, freed as {} bytes",
            ptr.as_ptr() as usize,
            mismatch.usable,
            layout.size()
        ),
    }
}

/// The layers' counts as `name value` lines for `/proc/breenix/kmem`, then a
/// `span_arena_<cpu>` or `span_arena_shared` row per installed arena: its
/// spans, whether one of them is its kept empty span, its blocks' bytes,
/// the pages of its spans a purge gave back that are not mapped again, and
/// the pages a recommit mapped that no purge has held since.
/// A suite's memory readings print these on both sides, so a span mapped,
/// kept or filled between them is named by arena (DEV-141(3)). Last, the
/// reading release's epochs and the free count the last complete one
/// recorded (`span_release last= complete= free_pages=`), and a
/// `span_slack_<arena>` row per arena: its shape at its last complete
/// reading release and that release's epoch, which a reading counts
/// (DEV-144(2)).
pub fn write_stats(out: &mut impl core::fmt::Write) -> core::fmt::Result {
    writeln!(out, "span_spans_mapped {}", SPANS_MAPPED.load(Ordering::Relaxed))?;
    writeln!(out, "span_spans_unmapped {}", SPANS_UNMAPPED.load(Ordering::Relaxed))?;
    writeln!(out, "vmap_live {}", VMAP_LIVE.load(Ordering::Relaxed))?;
    writeln!(out, "vmap_bytes {}", VMAP_BYTES.load(Ordering::Relaxed))?;
    writeln!(out, "vmap_moves {}", VMAP_MOVES.load(Ordering::Relaxed))?;
    writeln!(out, "span_purges {}", PURGES.load(Ordering::Relaxed))?;
    writeln!(out, "span_purged_frames {}", PURGED_FRAMES.load(Ordering::Relaxed))?;
    writeln!(out, "span_recommits {}", RECOMMITS.load(Ordering::Relaxed))?;
    writeln!(out, "span_recommitted_frames {}", RECOMMITTED_FRAMES.load(Ordering::Relaxed))?;
    for id in arena_ids() {
        // Read before writing: a writer that allocates may need this arena.
        let (spans, kept, used, held, marked) = arena_shape(id);
        let kept = u8::from(kept);
        if id == SHARED {
            writeln!(out, "span_arena_shared spans={spans} kept={kept} used_bytes={used} held_pages={held} recommitted_pages={marked}")?;
        } else {
            writeln!(out, "span_arena_{id} spans={spans} kept={kept} used_bytes={used} held_pages={held} recommitted_pages={marked}")?;
        }
    }
    // One release runs at a time (`ReleaseTurn`). It counts its epoch, then
    // stores its free count, then publishes its epoch: read in the other
    // order, `last` equals `complete` only when no release has begun since
    // `free` was stored with that epoch.
    let complete = RELEASE_COMPLETE.load(Ordering::SeqCst);
    let free = RELEASE_FREE.load(Ordering::SeqCst);
    let tables = RELEASE_KVA_TABLES.load(Ordering::SeqCst);
    let daemon = RELEASE_PAGEDAEMON.load(Ordering::SeqCst);
    let ahead = RELEASE_READAHEAD.load(Ordering::SeqCst);
    let last = RELEASE_LAST.load(Ordering::SeqCst);
    let retries = SLAB_STAMP_RETRIES.load(Ordering::Relaxed);
    let failed = SLAB_STAMP_FAILED.load(Ordering::Relaxed);
    let spun = SLAB_SETTLE_SPUN.load(Ordering::Relaxed);
    let spun_max = SLAB_SETTLE_SPUN_MAX.load(Ordering::Relaxed);
    writeln!(
        out,
        "span_release last={last} complete={complete} free_pages={free} kva_tables={tables} pagedaemon={daemon} \
         readahead={ahead} slab_stamp_retries={retries} \
         slab_stamp_failed={failed} slab_settle_spins={spun} slab_settle_spins_max={spun_max}"
    )?;
    for id in arena_ids() {
        let Released { epoch, spans, used, slack } = with_locked(id, true, |locked| locked.released)
            .unwrap_or(Released { epoch: 0, spans: 0, used: 0, slack: 0 });
        if id == SHARED {
            writeln!(out, "span_slack_shared epoch={epoch} spans={spans} used_bytes={used} slack={slack}")?;
        } else {
            writeln!(out, "span_slack_{id} epoch={epoch} spans={spans} used_bytes={used} slack={slack}")?;
        }
    }
    Ok(())
}
