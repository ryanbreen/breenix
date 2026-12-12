//! The kernel side of the larger-request layers (E1 plan, 6.1 rows 2 and 3,
//! 6.4 and 6.5; PR E1-7): span arenas running `heap_index` in the span
//! window, and vmap allocations of order-0 frames in the vmap window. The
//! algorithms are `span_arena.rs` and `vmap.rs`, which the host tests
//! include; this file supplies the locks, the windows (`kva.rs`) and the
//! frames.
//!
//! `GlobalAlloc` routes each request above a page here (6.1; E1-9), so these
//! layers hold the kernel heap's larger blocks. Their pages are order-0
//! frames in no particular order, so a block is not DMA memory:
//! `dma::bus_address` refuses both windows.
//!
//! - Each CPU the firmware describes has a span arena, installed with the
//!   magazine slot table (5.4a), and a CPU that cannot name itself, or has
//!   no arena, uses the shared one. A free goes to the block's own arena,
//!   which its span's record names.
//! - A vmap allocation's record is a slab object, found from the
//!   allocation's first frame: the second word of that frame's `FrameMeta`,
//!   which a slab page uses for its descriptor (4.3's `use` union).
//! - 7.2 step 2 gives back each arena's kept empty span through a
//!   registered drain, with `try_lock` on the arena and on the span window.

use core::alloc::Layout;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use spin::Mutex;

use super::frame_allocator::{self, FrameOwner};
use super::heap::{CaseCounts, CaseTotals, LockWait};
use super::kmem::{self, AllocError, Ctx, Layer};
use super::kva::{self, WindowId};
use super::kva_extent::Allocation;
use super::large_check::{self, Place};
use super::span_arena::{self, Arena, Miss, Unmapped, SPAN_BYTES};
use super::vmap::{self, Block, Space, PAGE};

type SpanArena = Arena<Allocation>;

/// One arena and its counts for an active suite case (`heap_case.rs`),
/// under the arena's lock.
struct Locked {
    arena: SpanArena,
    case: CaseCounts,
    /// The arena's shape at its last complete reading release.
    released: Released,
}

/// An arena's spans, block bytes and slack pages as a reading release left
/// them, read under the arena's lock in the same hold as the release, and
/// the release's epoch (DEV-144(2)).
#[derive(Clone, Copy)]
struct Released {
    epoch: u64,
    spans: usize,
    used: usize,
    slack: usize,
}

impl Locked {
    const fn new(id: usize) -> Self {
        Self { arena: Arena::new(id), case: CaseCounts::new(), released: Released { epoch: 0, spans: 0, used: 0, slack: 0 } }
    }
}

type ArenaLock = Mutex<Locked>;

/// The arena number of the shared arena, in its spans' records.
const SHARED: usize = usize::MAX;
static SHARED_ARENA: ArenaLock = Mutex::new(Locked::new(SHARED));
/// The per-CPU arenas, one per described CPU, installed once.
static ARENAS: AtomicPtr<ArenaLock> = AtomicPtr::new(core::ptr::null_mut());
static ARENA_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Spans and vmap allocations made and given back, for `/proc/breenix/kmem`.
static SPANS_MAPPED: AtomicU64 = AtomicU64::new(0);
static SPANS_UNMAPPED: AtomicU64 = AtomicU64::new(0);
static VMAP_LIVE: AtomicU64 = AtomicU64::new(0);
static VMAP_MOVES: AtomicU64 = AtomicU64::new(0);
/// The live vmap blocks' sizes, as their callers asked for them.
static VMAP_BYTES: AtomicU64 = AtomicU64::new(0);
/// The last reading release's epoch, and the last one that was complete.
static RELEASE_LAST: AtomicU64 = AtomicU64::new(0);
static RELEASE_COMPLETE: AtomicU64 = AtomicU64::new(0);
/// MemFree in pages as the last complete reading release left it.
static RELEASE_FREE: AtomicU64 = AtomicU64::new(0);
static RELEASE_KVA_TABLES: AtomicU64 = AtomicU64::new(0);
static RELEASE_PAGEDAEMON: AtomicU64 = AtomicU64::new(0);
static RELEASE_READAHEAD: AtomicU64 = AtomicU64::new(0);

/// Counts only boot-lifetime cache infrastructure. The growth witness is
/// compared across the free count but is not part of the proc record.
fn cache_stamp() -> Option<((u64, u64), (u64, u64))> {
    Some((kva::table_stamp()?, super::file_map::cache_worker_stack_pages()?))
}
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
static SLAB_STAMP_RETRIES: AtomicU64 = AtomicU64::new(0);
static SLAB_STAMP_FAILED: AtomicU64 = AtomicU64::new(0);
/// The spins reading releases waited for slab page operations in flight, in
/// total and the most in one release (`span_release ... slab_settle_spins=
/// slab_settle_spins_max=`), against `SLAB_SETTLE_SPINS` (DEV-166(5)).
static SLAB_SETTLE_SPUN: AtomicU64 = AtomicU64::new(0);
static SLAB_SETTLE_SPUN_MAX: AtomicU64 = AtomicU64::new(0);
/// Whether a reading release is running (`ReleaseTurn`).
static RELEASING: AtomicBool = AtomicBool::new(false);
/// Span operations begun and ended (`SpanOp`).
static SPAN_OPS_BEGUN: AtomicU64 = AtomicU64::new(0);
static SPAN_OPS_ENDED: AtomicU64 = AtomicU64::new(0);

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

static SPAN_DRAIN: kmem::Drain = kmem::Drain::new("span-empty", drain_retained);

/// Register the span arenas' step-2 drain; called once, after the windows.
pub fn init() {
    kmem::register_drain(&SPAN_DRAIN);
}

/// Install one span arena for each of the `cpus` CPUs the firmware describes
/// (5.4a), from the shared path. With no table, each CPU uses the shared
/// arena, which is correct and slower.
pub(super) fn init_cpu_arenas(cpus: usize) {
    let Ok(layout) = Layout::array::<ArenaLock>(cpus) else { return };
    if cpus == 0 {
        return;
    }
    let Ok(table) = kmem::try_alloc(layout, Ctx::Normal) else { return };
    let table = table.cast::<ArenaLock>().as_ptr();
    // SAFETY: the block holds `cpus` arenas, and no code frees it.
    unsafe {
        for cpu in 0..cpus {
            table.add(cpu).write(Mutex::new(Locked::new(cpu)));
        }
    }
    ARENA_COUNT.store(cpus, Ordering::Relaxed);
    ARENAS.store(table, Ordering::Release);
}

/// The most bytes `write_stats` writes for one arena: its `span_arena_` and
/// `span_slack_` rows with the id and each number at `u64::MAX`'s 20 digits,
/// 169 and 145 bytes.
const REPORT_ARENA_BYTES: usize = 314;

/// The most bytes `write_stats` writes for the installed arenas' rows, the
/// shared arena's included: the room the kmem report adds for them.
pub fn report_row_bytes() -> usize {
    REPORT_ARENA_BYTES * arena_ids().count()
}

/// The installed arena ids, the shared one last.
fn arena_ids() -> impl Iterator<Item = usize> {
    let count = if ARENAS.load(Ordering::Acquire).is_null() { 0 } else { ARENA_COUNT.load(Ordering::Relaxed) };
    (0..count).chain(core::iter::once(SHARED))
}

/// Arena `id`, the shared one for an id with no per-CPU arena.
fn arena(id: usize) -> &'static ArenaLock {
    let table = ARENAS.load(Ordering::Acquire);
    if table.is_null() || id >= ARENA_COUNT.load(Ordering::Relaxed) {
        return &SHARED_ARENA;
    }
    // SAFETY: an installed table holds `ARENA_COUNT` arenas for good.
    unsafe { &*table.add(id) }
}

/// This CPU's arena number. Read with interrupts masked by the caller, so
/// the CPU cannot change under it.
fn local_arena() -> usize {
    match kmem::named_cpu() {
        Some(cpu) if cpu < ARENA_COUNT.load(Ordering::Relaxed) => cpu,
        _ => SHARED,
    }
}

/// Run `f` on arena `id` with this CPU's interrupts masked. `wait` false
/// takes the lock with one `try_lock`, and a busy lock gives an empty
/// `Option`. While a suite case is active, the wait for the lock and the
/// `heap_index` walk of `f`'s allocation are counted (`heap_case.rs`).
fn with_arena<R>(id: usize, wait: bool, f: impl FnOnce(&mut SpanArena) -> R) -> Option<R> {
    with_locked(id, wait, |locked| f(&mut locked.arena))
}

/// `with_arena`, with the arena's whole locked record.
fn with_locked<R>(id: usize, wait: bool, f: impl FnOnce(&mut Locked) -> R) -> Option<R> {
    crate::arch_without_interrupts(|| {
        let mutex = arena(id);
        let mut timed = LockWait::new();
        let mut locked = match mutex.try_lock() {
            Some(locked) => locked,
            None if wait => {
                timed.contended();
                mutex.lock()
            }
            None => return None,
        };
        timed.acquired();
        let result = f(&mut *locked);
        let walk = locked.arena.take_walk();
        locked.case.record(timed, walk);
        Some(result)
    })
}

/// The span arenas' counts for suite case `epoch`, from each arena whose
/// lock is free now (`heap_case.rs`).
pub(super) fn case_totals(epoch: u64) -> CaseTotals {
    let mut totals = CaseTotals::default();
    for id in arena_ids() {
        let counted = crate::arch_without_interrupts(|| {
            let locked = arena(id).try_lock()?;
            locked.case.add_to(epoch, locked.arena.spans(), locked.arena.largest_free(), &mut totals);
            Some(())
        });
        if counted.is_none() {
            totals.busy += 1;
        }
    }
    totals
}

/// The bytes the span arenas' blocks and the vmap blocks hold, as their
/// callers sized them (span blocks with `heap_index`'s headers), for
/// `kmem::heap_stats`. Each arena's lock is waited for with interrupts
/// masked.
pub(super) fn live_bytes() -> usize {
    let spans: usize = arena_ids().map(|id| with_arena(id, true, |arena| arena.used_bytes()).unwrap_or(0)).sum();
    spans + VMAP_BYTES.load(Ordering::Relaxed) as usize
}

/// The spans mapped now and the live vmap blocks, for the OOM record.
pub(super) fn block_counts() -> (u64, u64) {
    let spans = SPANS_MAPPED.load(Ordering::Relaxed).saturating_sub(SPANS_UNMAPPED.load(Ordering::Relaxed));
    (spans, VMAP_LIVE.load(Ordering::Relaxed))
}

/// A list of frames threaded through their own first word, through the
/// direct map, so taking 512 of them needs no other memory.
struct Frames {
    head: u64,
    count: u64,
}

impl Frames {
    fn direct(pa: u64) -> *mut u64 {
        (super::physical_memory_offset().as_u64() + pa) as *mut u64
    }

    /// `count` frames, or `NoFrames` with each one taken given back.
    fn take(count: u64) -> Result<Frames, AllocError> {
        let mut frames = Frames { head: 0, count: 0 };
        while frames.count < count {
            let frame = match frame_allocator::try_allocate_frame_for(FrameOwner::Other) {
                Ok(frame) => frame,
                Err(error) => {
                    frames.give_back();
                    return Err(error);
                }
            };
            let pa = frame.start_address().as_u64();
            // SAFETY: a new frame, which the direct map covers.
            unsafe { Self::direct(pa).write(frames.head) };
            frames.head = pa;
            frames.count += 1;
        }
        Ok(frames)
    }

    fn pop(&mut self) -> u64 {
        assert!(self.count != 0, "a mapping took more frames than it reserved");
        let pa = self.head;
        // SAFETY: a listed frame holds the next one's address.
        self.head = unsafe { Self::direct(pa).read() };
        self.count -= 1;
        pa
    }

    fn give_back(&mut self) {
        while self.count != 0 {
            let pa = self.pop();
            frame_allocator::deallocate_frame(super::PhysFrame::containing_address(super::PhysAddr::new(pa)));
        }
    }
}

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
static PURGES: AtomicU64 = AtomicU64::new(0);
static PURGED_FRAMES: AtomicU64 = AtomicU64::new(0);
static RECOMMITS: AtomicU64 = AtomicU64::new(0);
static RECOMMITTED_FRAMES: AtomicU64 = AtomicU64::new(0);

/// The slack a reading release leaves an arena: one span's pages, the most
/// a suite's verdict lets an arena's slack grow (`SPAN_SLACK_GROWTH_LIMIT_PAGES`
/// in libs/libbreenix/src/suite_memory.rs). One over it, which holds spans
/// its live blocks no longer fill, gives the excess back (#3705). An arena
/// whose slack grew since its last reading release gives back whole free
/// pages down to the slack it had then (`SpanArena::reading_keep`), so
/// blocks a suite frees in one arena and allocates in another count no
/// pages (boot 20261211T225032Z-metal: signals and time after toolchain).
/// Either way the release gives back each whole free page a recommit mapped
/// (`SpanArena::purge`): with a span or less of slack, a held run mapped
/// again for a block since freed would otherwise stay mapped, and a reading
/// counts it (sweep 1 at 3b3cd6554: 342 such pages in ui-testing on the
/// R240).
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
fn drain_retained() -> usize {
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
            // The whole free pages inside the spans that stay past the
            // slack the arena had at its last reading release, at most one
            // span's (`SpanArena::reading_keep`), and the whole free pages
            // a recommit mapped, in the same hold as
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

/// The vmap window's size, the alignment bound of 6.1 row 3.
fn vmap_bytes() -> u64 {
    kva::placement(WindowId::Vmap).map_or(0, |placement| placement.bytes)
}

/// Allocate `layout`, which routes to a span arena or to vmap (6.1 rows 2
/// and 3), in `ctx`. A layout of row 1 is the slab layer's and is refused.
pub fn allocate(layout: Layout, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
    match kmem::route(layout, vmap_bytes())? {
        Layer::Slab => Err(AllocError::Refused),
        Layer::Span => span_allocate(layout, ctx),
        Layer::Vmap => vmap_allocate(layout, ctx),
    }
}

fn span_allocate(layout: Layout, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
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

/// Whether `ptr` is in the span window or the vmap window.
pub fn contains(ptr: NonNull<u8>) -> bool {
    matches!(kva::window_of(ptr.as_ptr() as u64), Some(WindowId::Span | WindowId::Vmap))
}

/// Free `ptr`, allocated or last resized for `layout`, to the layer whose
/// window holds it (6.1's routing by address). A layout that does not match
/// the layer's record of the block is memory corruption and panics with both
/// values, holding no allocator lock.
///
/// # Safety
///
/// `ptr` came from `allocate` or `reallocate` and is not freed twice.
pub unsafe fn deallocate(ptr: NonNull<u8>, layout: Layout) {
    match kva::window_of(ptr.as_ptr() as u64) {
        Some(WindowId::Span) => unsafe { span_free(ptr, layout) },
        Some(WindowId::Vmap) => unsafe { vmap_free(ptr, layout) },
        _ => panic!("large: free of {:#x}, which is in neither the span nor the vmap window", ptr.as_ptr() as usize),
    }
}

unsafe fn span_free(ptr: NonNull<u8>, layout: Layout) {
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

/// `ptr`, allocated or last resized for `layout`, as a block of `new_size`
/// bytes (6.6): in place where its layer allows, moving a vmap block's pages
/// without copying them, and otherwise a new span or vmap block
/// (`kmem::moved_layer`) with the bytes both sizes hold copied, so each
/// result is one `deallocate` frees. The block keeps its layer while it
/// stays in place, and a later free with the new size finds its record.
///
/// # Safety
///
/// As for `deallocate`; `new_size` rounded up to `layout.align()` does not
/// overflow `isize`.
pub unsafe fn reallocate(ptr: NonNull<u8>, layout: Layout, new_size: usize, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
    match kva::window_of(ptr.as_ptr() as u64) {
        Some(WindowId::Span) => {
            let id = unsafe { span_arena::owner::<Allocation>(ptr) };
            let resized = with_arena(id, true, |arena| unsafe { arena.resize(ptr, layout.size(), new_size) })
                .expect("a waiting arena lock is always taken");
            match resized {
                Ok(true) => return Ok(ptr),
                Ok(false) => {}
                Err(mismatch) => panic!(
                    "span arena: block {:#x} holds {} bytes, resized from {} bytes",
                    ptr.as_ptr() as usize,
                    mismatch.usable,
                    layout.size()
                ),
            }
        }
        Some(WindowId::Vmap) => return unsafe { vmap_resize(ptr, layout, new_size, ctx) },
        _ => panic!("large: resize of {:#x}, which is in neither the span nor the vmap window", ptr.as_ptr() as usize),
    }
    let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
    let new_ptr = match kmem::moved_layer(new_layout, vmap_bytes())? {
        // `moved_layer` gives no slab block, and a span serves row 1 too.
        Layer::Slab | Layer::Span => span_allocate(new_layout, ctx)?,
        Layer::Vmap => vmap_allocate(new_layout, ctx)?,
    };
    // SAFETY: both blocks are live and distinct, each at least the length copied.
    unsafe {
        core::ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr(), layout.size().min(new_size));
        deallocate(ptr, layout);
    }
    Ok(new_ptr)
}

/// The vmap window as `vmap.rs` reaches it, in one request's context.
struct KernelVmap {
    ctx: Ctx,
}

impl Space for KernelVmap {
    type Error = AllocError;

    fn reserve(&mut self, len: u64, align: u64) -> Result<Allocation, AllocError> {
        kva::reserve(WindowId::Vmap, len, align, self.ctx)
    }

    fn extend(&mut self, allocation: &Allocation, extra: u64) -> Option<Allocation> {
        kva::extend(WindowId::Vmap, allocation, extra)
    }

    fn settle(&mut self) {
        kva::settle(WindowId::Vmap);
    }

    fn retract(&mut self, allocation: &Allocation, extra: u64) -> Allocation {
        kva::retract(WindowId::Vmap, allocation, extra)
    }

    fn map_fresh(&mut self, allocation: &Allocation, offset: u64, len: u64) -> Result<(), AllocError> {
        let mut frames = Frames::take(len / PAGE)?;
        kva::map_at(allocation, offset, len, |_| frames.pop(), self.ctx).inspect_err(|_| frames.give_back())
    }

    fn map_moved(&mut self, from: &Allocation, to: &Allocation, moved: u64) -> Result<(), AllocError> {
        let mut frames = Frames::take((to.len - moved) / PAGE)?;
        kva::remap(from, to, moved, |_| frames.pop(), self.ctx).inspect_err(|_| frames.give_back())
    }

    fn forward(&mut self, allocation: Allocation) {
        kva::forward(WindowId::Vmap, allocation, self.ctx);
    }

    fn release(&mut self, allocation: Allocation) {
        kva::release(WindowId::Vmap, allocation, self.ctx);
    }
}

/// The metadata entry of the frame a vmap block's first page maps, which
/// holds the block's record.
fn record_entry(start: u64) -> Option<&'static super::frame_meta::FrameMeta> {
    let pa = kva::frame_of(start)?;
    frame_allocator::frame_entry(super::PhysFrame::containing_address(super::PhysAddr::new(pa)))
}

/// The record of the vmap block at `ptr`, checked against `size`, the size
/// the caller says it was allocated or last resized for.
fn vmap_record(ptr: NonNull<u8>, size: usize) -> NonNull<Block> {
    let start = ptr.as_ptr() as u64;
    let record = record_entry(start)
        .and_then(|entry| NonNull::new(entry.vmap_record() as *mut Block))
        .unwrap_or_else(|| panic!("vmap: {start:#x} is not the start of a vmap block"));
    // SAFETY: a published record is live until its block is freed.
    let block = unsafe { record.as_ptr().read() };
    if block.allocation.start != start || block.size != size {
        panic!(
            "vmap: block {:#x} of {} bytes, freed or resized at {start:#x} as {size} bytes",
            block.allocation.start, block.size
        );
    }
    record
}

fn vmap_allocate(layout: Layout, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
    let ctx = kva::lowered(ctx);
    if !ctx.may_map() {
        return Err(kmem::STATS.refuse(ctx));
    }
    let record = kmem::try_alloc(Layout::new::<Block>(), ctx)?.cast::<Block>();
    let mut space = KernelVmap { ctx };
    let block = match vmap::allocate(&mut space, layout.size(), layout.align()) {
        Ok(block) => block,
        Err(error) => {
            // SAFETY: the record was allocated above for this layout.
            unsafe { alloc::alloc::dealloc(record.as_ptr().cast(), Layout::new::<Block>()) };
            return Err(error);
        }
    };
    // SAFETY: the record is a new block sized and aligned for `Block`.
    unsafe { record.as_ptr().write(block) };
    record_entry(block.allocation.start)
        .expect("a vmap block's first page maps a tracked frame")
        .set_vmap_record(record.as_ptr() as u64);
    VMAP_LIVE.fetch_add(1, Ordering::Relaxed);
    VMAP_BYTES.fetch_add(block.size as u64, Ordering::Relaxed);
    kmem::note_heap_frames((block.mapped / PAGE) as isize);
    // SAFETY: window VA lies in the kernel half, so it is not 0.
    Ok(unsafe { NonNull::new_unchecked(block.allocation.start as *mut u8) })
}

unsafe fn vmap_free(ptr: NonNull<u8>, layout: Layout) {
    let record = vmap_record(ptr, layout.size());
    // SAFETY: as in `vmap_record`; the record is this block's alone.
    let block = unsafe { record.as_ptr().read() };
    if let Some(entry) = record_entry(block.allocation.start) {
        entry.set_vmap_record(0);
    }
    vmap::free(&mut KernelVmap { ctx: Ctx::Normal }, block);
    VMAP_LIVE.fetch_sub(1, Ordering::Relaxed);
    VMAP_BYTES.fetch_sub(block.size as u64, Ordering::Relaxed);
    kmem::note_heap_frames(-((block.mapped / PAGE) as isize));
    // SAFETY: the record was allocated in `vmap_allocate` for this layout.
    unsafe { alloc::alloc::dealloc(record.as_ptr().cast(), Layout::new::<Block>()) };
}

unsafe fn vmap_resize(ptr: NonNull<u8>, layout: Layout, new_size: usize, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
    let record = vmap_record(ptr, layout.size());
    // SAFETY: as in `vmap_free`.
    let mut block = unsafe { record.as_ptr().read() };
    let (size, mapped) = (block.size, block.mapped);
    let resized = vmap::resize(&mut KernelVmap { ctx }, &mut block, new_size);
    // The first frame moves with the pages, so its entry still names the record.
    // SAFETY: as above.
    unsafe { record.as_ptr().write(block) };
    VMAP_BYTES.fetch_add(block.size as u64, Ordering::Relaxed);
    VMAP_BYTES.fetch_sub(size as u64, Ordering::Relaxed);
    kmem::note_heap_frames((block.mapped / PAGE) as isize - (mapped / PAGE) as isize);
    if resized? == vmap::Resized::Moved {
        VMAP_MOVES.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: window VA lies in the kernel half, so it is not 0.
    Ok(unsafe { NonNull::new_unchecked(block.allocation.start as *mut u8) })
}

/// What `self_check` did.
pub struct SelfCheck {
    pub spans: u64,
    pub vmap_moves: u64,
}

/// The span and vmap layers as `large_check` reaches them, at boot.
struct KernelLayers;

impl large_check::Layers for KernelLayers {
    fn allocate(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        allocate(layout, Ctx::Normal).ok()
    }

    unsafe fn reallocate(&mut self, ptr: NonNull<u8>, layout: Layout, new_size: usize) -> Option<NonNull<u8>> {
        unsafe { reallocate(ptr, layout, new_size, Ctx::Normal) }.ok()
    }

    unsafe fn deallocate(&mut self, ptr: NonNull<u8>, layout: Layout) {
        unsafe { deallocate(ptr, layout) }
    }

    fn place(&self, ptr: NonNull<u8>) -> Place {
        match kva::window_of(ptr.as_ptr() as u64) {
            Some(WindowId::Span) => Place::Span,
            Some(WindowId::Vmap) => Place::Vmap,
            _ => Place::Elsewhere,
        }
    }

    fn dma_refused(&self, ptr: NonNull<u8>, len: usize) -> bool {
        crate::memory::dma::bus_address(ptr.as_ptr(), len).is_err()
    }

    unsafe fn fill(&mut self, ptr: NonNull<u8>, len: usize, tag: u8) {
        for i in 0..len {
            // SAFETY: the caller's block holds `len` bytes.
            unsafe { ptr.as_ptr().add(i).write_volatile(large_check::pattern(tag, i)) };
        }
    }

    unsafe fn holds(&self, ptr: NonNull<u8>, len: usize, tag: u8) -> bool {
        // SAFETY: as in `fill`.
        (0..len).all(|i| unsafe { ptr.as_ptr().add(i).read_volatile() } == large_check::pattern(tag, i))
    }
}

/// The init self-check (E1-7): `large_check::run` over the kernel's span
/// and vmap layers, then `dma::bus_address` accepting a direct-map frame.
pub fn self_check() -> Result<SelfCheck, &'static str> {
    let spans_before = SPANS_MAPPED.load(Ordering::Relaxed);
    let moves_before = VMAP_MOVES.load(Ordering::Relaxed);
    let checked = large_check::run(&mut KernelLayers);
    // Give the checks' frames back now rather than at the next flush.
    kva::flush(WindowId::Span);
    kva::flush(WindowId::Vmap);
    checked?;

    let frame = frame_allocator::allocate_frame_for(FrameOwner::Other).ok_or("no frame for the DMA check")?;
    let pa = frame.start_address().as_u64();
    let direct = (super::physical_memory_offset().as_u64() + pa) as *const u8;
    let bus = crate::memory::dma::bus_address(direct, 4096);
    frame_allocator::deallocate_frame(frame);
    #[cfg(target_arch = "x86_64")]
    let expected = pa;
    #[cfg(target_arch = "aarch64")]
    let expected = crate::platform_config::kernel_va_to_ipa(direct as u64);
    if bus != Ok(expected) {
        return Err("dma::bus_address refused or mistranslated a direct-map frame");
    }
    Ok(SelfCheck {
        spans: SPANS_MAPPED.load(Ordering::Relaxed) - spans_before,
        vmap_moves: VMAP_MOVES.load(Ordering::Relaxed) - moves_before,
    })
}

/// One arena's spans, whether it keeps an empty one, and its blocks' bytes,
/// read under its lock, which is waited for with interrupts masked.
fn arena_shape(id: usize) -> (usize, bool, usize, usize, usize) {
    with_arena(id, true, |arena| (arena.spans(), arena.has_retained(), arena.used_bytes(), arena.held_pages(), arena.recommitted_pages()))
        .unwrap_or((0, false, 0, 0, 0))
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
