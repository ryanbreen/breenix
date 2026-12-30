//! The kernel side of allocation contexts and reclaim (E1 plan, 6.6 and 7):
//! the shrinker registry, the explicit fallible allocation API, and the
//! counts `/proc/breenix/kmem` and the OOM record read. The algorithms are in
//! `kmem_core.rs`, which the host tests include.
//!
//! It is also the glue of the slab layer (6.2, 6.3, 5.4a): slab pages are
//! frames reached through the direct map, each frame's `FrameMeta` names its
//! slab, and each CPU registers its magazines in a slot table sized from the
//! CPU count the firmware describes. The algorithms are `slab_cache.rs` and
//! `magazine.rs`.
use core::alloc::Layout;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use super::magazine::{ClassLive, CpuCaches, Kmem};
#[cfg(target_arch = "aarch64")]
use super::magazine::owner::{FreezeKind, FreezeTurn, RemoteEnv, WaitEnd};
#[cfg(target_arch = "aarch64")]
use crate::arch_impl::aarch64::slab_window::{self, FastRoot};
use super::slab_cache::{class_of, Backing, Short, Slab, SlabCache, SpinLock, CLASSES, CLASS_COUNT, PAGE};

#[path = "kmem_core.rs"]
pub(super) mod core_impl;
pub use core_impl::{moved_layer, route, AllocError, Ctx, Drain, Layer, ReclaimCtx, Shrinker};
pub(super) use core_impl::{reserve_frames, Cpu, Front, Large, Miss, Pool, Reclaim, Registry, Small, Stats};

pub(super) static SHRINKERS: Registry = Registry::new();
pub(super) static RECLAIM: Reclaim = Reclaim::new();
pub(super) static STATS: Stats = Stats::new();

/// The allocator's last refusal, heap or frame: its cause, context and
/// request size, for a caller that reports a memory failure it was handed
/// (the BreenFS latch line, DEV-275(2)(b)). Lock-free.
pub fn last_failure() -> Option<(AllocError, Ctx, u64)> {
    STATS.last_failure().map(|(cause, ctx)| (cause, ctx, STATS.last_failure_size()))
}

/// Page faults that found no frame to back the page (`FaultOutcome::OutOfMemory`).
static FAULT_OUT_OF_MEMORY: AtomicU64 = AtomicU64::new(0);
/// CPUs whose magazines are published, and CPUs that stayed on the shared
/// path because their slot or their block could not be had.
static CPUS_REGISTERED: AtomicU64 = AtomicU64::new(0);
static CPUS_UNREGISTERED: AtomicU64 = AtomicU64::new(0);

/// Frames the heap's layers hold now (slab pages, span and vmap frames and
/// the emergency reserve), and the most they have held at once. They change
/// when a layer takes or gives back a frame, not on each object.
static HEAP_FRAMES: AtomicUsize = AtomicUsize::new(0);
static HEAP_PEAK_FRAMES: AtomicUsize = AtomicUsize::new(0);

/// Count `delta` frames a heap layer took (positive) or gave back.
pub(super) fn note_heap_frames(delta: isize) {
    if delta >= 0 {
        let now = HEAP_FRAMES.fetch_add(delta as usize, Ordering::Relaxed) + delta as usize;
        HEAP_PEAK_FRAMES.fetch_max(now, Ordering::Relaxed);
    } else {
        HEAP_FRAMES.fetch_sub(delta.unsigned_abs(), Ordering::Relaxed);
    }
}

/// The frames the heap holds now and at most since boot.
pub fn heap_frames() -> (usize, usize) {
    (HEAP_FRAMES.load(Ordering::Relaxed), HEAP_PEAK_FRAMES.load(Ordering::Relaxed))
}

/// Slab page operations begun and not yet ended (`begin_slab_page_op`),
/// and slab pages taken from the page layer or given back to it, so a
/// reading release can tell whether one moved, or could have, between its
/// stamp and its free count (`release_slab_stamp_begin`).
static SLAB_PAGE_OPS_IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
static SLAB_PAGES_MOVED: AtomicU64 = AtomicU64::new(0);

/// Each size class's slabs, live objects and empty slabs at the last
/// reading release that stamped them, with that release's epoch
/// (`stamp_slab_classes`).
struct SlabStamp {
    epoch: u64,
    classes: [ClassLive; CLASS_COUNT],
}

static SLAB_STAMP: SpinLock<SlabStamp> = SpinLock::new(SlabStamp { epoch: 0, classes: [ClassLive::ZERO; CLASS_COUNT] });

/// The slab pages moved, which a reading release reads before its stamp
/// and compares after its free count (`slab_pages_settled`).
pub(super) fn release_slab_stamp_begin() -> u64 {
    SLAB_PAGES_MOVED.load(Ordering::SeqCst)
}

/// Whether the slab pages held still since `begin`: the moved count still
/// equals `begin` once 0 operations are in flight. While one is, and the
/// moved count is unchanged, `wait` is called and the check asked again; `wait`
/// answering false ends the check, not still.
///
/// An operation in flight when the release read `begin` either is still in
/// flight now or has ended, and it counts a moved frame before it ends, so
/// it is seen either way (the round 2 review of #3443, Major 8: with one
/// counter bumped before the frame moved, an operation counted before the
/// release's first read and moving its frame after it was missed). The
/// in-flight count is read first: an operation seen ended here has its
/// moved frame counted already. An operation still in flight may yet find
/// no frame and so move no page, and the check waits for it to end rather than
/// call the pages moved (the review of f6fb77e57, Major 8: four takes in
/// flight at the check, each finding no frame, spent the release's tries).
pub(super) fn slab_pages_settled(begin: u64, mut wait: impl FnMut() -> bool) -> bool {
    loop {
        let in_flight = SLAB_PAGE_OPS_IN_FLIGHT.load(Ordering::SeqCst);
        if SLAB_PAGES_MOVED.load(Ordering::SeqCst) != begin {
            return false;
        }
        if in_flight == 0 {
            return true;
        }
        if !wait() {
            return false;
        }
    }
}

/// A slab page operation in flight, from before its frame can move until
/// after it has; dropping it ends the operation.
struct SlabPageOp;

/// Begin a slab page operation, before its frame can move (the review of
/// e0ba6976a: counted after, a release could read the free count with the
/// frame moved and its check before the count, and so call a stale stamp
/// complete). The fence pairs with the release's fence between its free
/// count and its check (`release_kept_spans`): a free count that sees this
/// operation's frame move then comes with a check that sees it in flight,
/// or ended with its frame counted.
fn begin_slab_page_op() -> SlabPageOp {
    SLAB_PAGE_OPS_IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    core::sync::atomic::fence(Ordering::SeqCst);
    SlabPageOp
}

impl SlabPageOp {
    /// Count the operation's frame as moved, once it has, before the
    /// operation ends. A take that finds no frame does not call this, nor does
    /// a return the frame allocator refuses, so neither leaves a release
    /// incomplete once it ends (Major 8, and the review of f6fb77e57's Minor).
    fn moved(self) {
        SLAB_PAGES_MOVED.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for SlabPageOp {
    fn drop(&mut self) {
        SLAB_PAGE_OPS_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Stamp each size class's slabs, live objects and empty slabs for the
/// reading release `epoch` (DEV-158(2)(a)). A suite memory reading counts
/// the slab layer by these live objects, as it counts span blocks by their
/// bytes: a slab page holding one live object reads as a whole page in the
/// free count, whichever page the magazines handed it out from. Returns
/// false, with no stamp stored, when a class's locks were busy or a retire was
/// in progress (`Kmem::class_live`), so the release is not complete. The
/// named caches, descriptors and magazines are not in the stamp: their
/// pages count page for page.
///
/// On ARM64 the classes are read while each owner is frozen
/// (`with_freeze`), since another CPU's magazines are edited without its lock.
pub(super) fn stamp_slab_classes(epoch: u64) -> bool {
    #[cfg(target_arch = "aarch64")]
    return with_freeze(&KMEM, FreezeKind::Stamp, |turn| {
        let mut classes = [ClassLive::ZERO; CLASS_COUNT];
        for (class, stamp) in classes.iter_mut().enumerate() {
            match KMEM.frozen_class_live(turn, class) {
                Some(live) => *stamp = live,
                None => return false,
            }
        }
        *SLAB_STAMP.lock() = SlabStamp { epoch, classes };
        true
    })
    .unwrap_or(false);
    #[cfg(target_arch = "x86_64")]
    crate::arch_without_interrupts(|| {
        let mut classes = [ClassLive::ZERO; CLASS_COUNT];
        for (class, stamp) in classes.iter_mut().enumerate() {
            match KMEM.class_live(class) {
                Some(live) => *stamp = live,
                None => return false,
            }
        }
        *SLAB_STAMP.lock() = SlabStamp { epoch, classes };
        true
    })
}

/// The heap's size, as `kmem::stats()` of the plan's 6.6 gives it to
/// `/proc/meminfo`, the console and the GPU core's heap trace.
#[derive(Clone, Copy, Debug)]
pub struct HeapStats {
    /// Bytes the heap's live blocks hold: slab objects handed out and not in
    /// a magazine, span blocks with their headers, vmap blocks as sized,
    /// and the emergency reserve's blocks.
    pub live_bytes: usize,
    /// Frames the heap's layers hold, free space inside them included.
    pub frames: usize,
    /// The most frames they have held at once.
    pub peak_frames: usize,
}

/// The heap's size now. The slab counts read each CPU's magazines with
/// `try_lock`, so rounds in a busy CPU's magazines count as live.
pub fn heap_stats() -> HeapStats {
    let slab: usize = (0..CLASS_COUNT)
        .map(|class| {
            let stats = class_stats(class);
            stats.slabs.objects.saturating_sub(stats.depot_rounds + stats.cpu_rounds) * CLASSES[class]
        })
        .sum();
    let reserve = super::heap::reserve_bytes().saturating_sub(super::heap::reserve_free_bytes());
    let (frames, peak_frames) = heap_frames();
    HeapStats { live_bytes: slab + super::large::live_bytes() + reserve, frames, peak_frames }
}

/// Add a reclaim hook. Shrinkers run in cost order from the allocator's slow
/// path, and must follow `Shrinker`'s rules.
pub fn register_shrinker(shrinker: &'static Shrinker) {
    SHRINKERS.register(shrinker);
}

/// Add a step-2 drain (7.2): a layer's per-CPU frames, given back from each
/// CPU with `try_lock` before the shrinkers run.
pub fn register_drain(drain: &'static Drain) {
    SHRINKERS.register_drain(drain);
}

/// Allocate `layout` in `ctx`, which the allocator lowers in interrupt context
/// and inside reclaim. A zero-size layout is refused.
pub fn try_alloc(layout: Layout, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
    if layout.size() == 0 {
        return Err(AllocError::Refused);
    }
    super::heap::allocate(layout, ctx)
}

/// The executing CPU's number. ARM64 reads MPIDR_EL1 before TPIDR_EL1 is
/// set; x86-64 is the boot CPU, 0, before its per-CPU data exists.
pub(super) fn cpu_number() -> usize {
    #[cfg(target_arch = "aarch64")]
    return crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    #[cfg(target_arch = "x86_64")]
    return if crate::per_cpu::is_initialized() { crate::per_cpu::cpu_id() } else { 0 };
}

/// The executing CPU's logical number from its own per-CPU data. On ARM64 a
/// CPU names itself once `per_cpu_aarch64::init_cpu` points its TPIDR_EL1 at
/// its entry of the per-CPU array, and on x86-64 once the boot CPU's per-CPU
/// data exists; before that it takes the slab layer's shared path (5.4a).
/// TPIDR_EL1's reset value is UNKNOWN, so on ARM64 the value is compared with
/// the array's entries and not read through (`cpu_of_base`).
pub(super) fn named_cpu() -> Option<usize> {
    #[cfg(target_arch = "aarch64")]
    return {
        let (first, stride, count) = crate::per_cpu_aarch64::cpu_data_array();
        core_impl::cpu_of_base(crate::arch_impl::aarch64::percpu::percpu_base(), first, stride, count)
    };
    #[cfg(target_arch = "x86_64")]
    return crate::per_cpu::is_initialized().then(crate::per_cpu::cpu_id);
}

/// The executing CPU, as the allocator's front sees it.
pub(super) struct KernelCpu;

impl Cpu for KernelCpu {
    fn in_irq_context(&self) -> bool {
        crate::per_cpu::is_initialized() && crate::per_cpu::in_irq_context()
    }

    fn id(&self) -> usize {
        cpu_number()
    }

    fn masked<R>(&self, f: impl FnOnce() -> R) -> R {
        crate::arch_without_interrupts(f)
    }
}

#[cfg(not(target_arch = "x86_64"))]
use super::arch_stub::{PhysAddr, PhysFrame};
#[cfg(target_arch = "x86_64")]
use x86_64::{structures::paging::PhysFrame, PhysAddr};

/// The slab layer's pages: frames through the direct map.
pub(super) struct KernelPages;

/// The frame behind a direct-map page address.
fn frame_of(page: NonNull<u8>) -> Option<PhysFrame> {
    let physical = (page.as_ptr() as u64).checked_sub(super::direct_map_offset()?)?;
    Some(PhysFrame::containing_address(PhysAddr::new(physical)))
}

impl Backing for KernelPages {
    fn take_page(&self, wait: bool) -> Result<NonNull<u8>, Short> {
        use super::frame_allocator::SlabFrameMiss;
        let offset = super::direct_map_offset().ok_or(Short::NoPage)?;
        let op = begin_slab_page_op();
        let frame = super::frame_allocator::allocate_slab_frame(wait).map_err(|miss| match miss {
            SlabFrameMiss::Busy => Short::Busy,
            SlabFrameMiss::Exhausted => Short::NoPage,
        })?;
        op.moved();
        note_heap_frames(1);
        NonNull::new((offset + frame.start_address().as_u64()) as *mut u8).ok_or(Short::NoPage)
    }

    fn give_page(&self, page: NonNull<u8>) {
        if let Some(frame) = frame_of(page) {
            let op = begin_slab_page_op();
            // A refused return (a stale or double release) moves no frame, so it
            // leaves no release incomplete (the review of f6fb77e57's Minor).
            if super::frame_allocator::deallocate_slab_frame(frame)
                == super::frame_allocator::ReturnOutcome::Returned
            {
                op.moved();
            }
            note_heap_frames(-1);
        }
    }

    fn give_page_set_aside(&self, page: NonNull<u8>) {
        if let Some(frame) = frame_of(page) {
            let op = begin_slab_page_op();
            // As in `give_page`.
            if super::frame_allocator::deallocate_set_aside_frame(frame)
                == super::frame_allocator::ReturnOutcome::Returned
            {
                op.moved();
            }
            note_heap_frames(-1);
        }
    }

    fn set_slab(&self, page: NonNull<u8>, slab: *mut Slab) {
        if let Some(entry) = frame_of(page).and_then(super::frame_allocator::frame_entry) {
            entry.set_slab(slab as u64);
        }
    }

    fn slab(&self, page: NonNull<u8>) -> *mut Slab {
        frame_of(page)
            .and_then(super::frame_allocator::frame_entry)
            .map_or(core::ptr::null_mut(), |entry| entry.slab() as *mut Slab)
    }

    fn now_ms(&self) -> u64 {
        crate::time::get_monotonic_time()
    }

    fn set_aside(&self) -> bool {
        // An interrupt handler's request is not the interrupted thread's.
        crate::task::park::takes_the_set_aside() && !KernelCpu.in_irq_context()
    }
}

/// The size classes, their depots and the per-CPU magazines.
static KMEM: Kmem<KernelPages> = Kmem::new(KernelPages);

fn miss(short: Short) -> Miss {
    match short {
        Short::Busy => Miss::Busy,
        Short::NoPage => Miss::Exhausted,
    }
}

/// The slab layer as the allocator's front reaches it.
///
/// On x86-64 each operation masks this CPU's interrupts and reads the CPU's
/// identity inside the masked region, so it neither migrates nor reenters its
/// own lock (6.3).
///
/// On ARM64 a hit runs in a restartable window with interrupts enabled
/// (`arch_impl/aarch64/slab_window.rs`, plan section 24): the window resolves
/// the CPU itself and an interrupt before its commit restarts it. A miss
/// takes the owner's slow path with interrupts masked. A CPU's magazines are
/// edited only by that CPU; other CPUs ask it to drain them
/// (`drain_others`, `drain_interrupt`).
pub(super) struct KernelSmall;

impl Small for KernelSmall {
    #[inline]
    fn serves(&self, layout: Layout) -> bool {
        class_of(layout.size(), layout.align()).is_some()
    }

    #[inline]
    fn take(&self, layout: Layout, wait: bool) -> Result<NonNull<u8>, Miss> {
        let class = class_of(layout.size(), layout.align()).ok_or(Miss::Exhausted)?;
        #[cfg(target_arch = "aarch64")]
        {
            if let Some(object) = slab_window::pop(class, &SLAB_ROOT) {
                #[cfg(feature = "profile")]
                crate::profile::slab_count(crate::profile::WORK_SLAB_TAKE_HIT);
                return Ok(object);
            }
            #[cfg(feature = "profile")]
            crate::profile::slab_count(crate::profile::WORK_SLAB_TAKE_SLOW);
            crate::arch_without_interrupts(|| KMEM.owner_alloc(class, named_cpu(), wait)).map_err(miss)
        }
        #[cfg(target_arch = "x86_64")]
        {
            crate::arch_without_interrupts(|| KMEM.alloc(class, named_cpu(), wait)).map_err(miss)
        }
    }

    #[inline]
    unsafe fn give(&self, ptr: NonNull<u8>, layout: Layout) {
        let Some(class) = class_of(layout.size(), layout.align()) else {
            panic!(
                "slab: free of {:#x} with a {}-byte layout aligned to {}, which no size class serves",
                ptr.as_ptr() as usize,
                layout.size(),
                layout.align()
            );
        };
        if KMEM.is_set_aside(ptr, class) {
            return crate::arch_without_interrupts(|| KMEM.free_set_aside(ptr, class));
        }
        #[cfg(target_arch = "aarch64")]
        {
            KMEM.check(ptr, class);
            if slab_window::push(class, ptr, &SLAB_ROOT) {
                #[cfg(feature = "profile")]
                crate::profile::slab_count(crate::profile::WORK_SLAB_GIVE_HIT);
                return;
            }
            #[cfg(feature = "profile")]
            crate::profile::slab_count(crate::profile::WORK_SLAB_GIVE_SLOW);
            crate::arch_without_interrupts(|| KMEM.owner_free(ptr, class, named_cpu()));
        }
        #[cfg(target_arch = "x86_64")]
        crate::arch_without_interrupts(|| KMEM.free(ptr, class, named_cpu()));
    }

    fn same_object(&self, old: Layout, new: Layout) -> bool {
        let old = class_of(old.size(), old.align());
        old.is_some() && old == class_of(new.size(), new.align())
    }

    fn drain_own(&self, wait: bool) {
        crate::arch_without_interrupts(|| {
            if let Some(cpu) = named_cpu() {
                #[cfg(target_arch = "aarch64")]
                KMEM.owner_drain_local(cpu, wait);
                #[cfg(target_arch = "x86_64")]
                KMEM.drain(cpu, wait);
            }
        });
    }

    #[cfg(target_arch = "x86_64")]
    fn drain(&self, cpu: usize) -> bool {
        crate::arch_without_interrupts(|| KMEM.drain(cpu, false))
    }

    /// Only the owner drains its magazines: this CPU's here, another CPU's
    /// through `drain_others`.
    #[cfg(target_arch = "aarch64")]
    fn drain(&self, cpu: usize) -> bool {
        crate::arch_without_interrupts(|| named_cpu() == Some(cpu) && KMEM.owner_drain_local(cpu, false))
    }

    /// Ask each CPU holding magazines of the classes `wanted` needs (each
    /// class when `wanted` is absent) to drain them, and wait at most
    /// `DRAIN_WAIT_NS` for the acknowledgements. This CPU is asked too: the
    /// thread may have migrated since `drain_own`, and naming its CPU here,
    /// with interrupts enabled, could leave out the CPU it migrated to.
    #[cfg(target_arch = "aarch64")]
    fn drain_others(&self, wanted: Option<Layout>) {
        let class = wanted.and_then(|layout| class_of(layout.size(), layout.align()));
        let _end = KMEM.drain_others(class, &mut KernelEnv);
        #[cfg(feature = "profile")]
        if _end == WaitEnd::TimedOut {
            crate::profile::slab_count(crate::profile::WORK_SLAB_DRAIN_TIMEOUT);
        }
    }

    fn cpus(&self) -> usize {
        KMEM.slot_count()
    }

    fn release_freed(&self, target: usize) -> usize {
        crate::arch_without_interrupts(|| {
            if let Some(cpu) = named_cpu() {
                #[cfg(target_arch = "aarch64")]
                KMEM.owner_drain_local(cpu, false);
                #[cfg(target_arch = "x86_64")]
                KMEM.drain(cpu, false);
            }
            KMEM.shrink(target) + super::slab::release_empty()
        })
    }
}

/// The ARM64 hit windows' root over `KMEM`, installed with its slot table.
#[cfg(target_arch = "aarch64")]
static SLAB_ROOT: FastRoot = FastRoot::new();

/// Point `root` at `kmem`'s slot table, once the table is installed.
#[cfg(target_arch = "aarch64")]
pub(super) fn install_root<B: Backing>(root: &FastRoot, kmem: &Kmem<B>) {
    let probe = CpuCaches::new();
    root.install(kmem.slots_address(), kmem.slot_count() as u64, probe.pairs_offset(), probe.frozen_offset());
}

/// A requester's or a freeze controller's CPU, as the owner protocol sees it.
#[cfg(target_arch = "aarch64")]
pub(super) struct KernelEnv;

#[cfg(target_arch = "aarch64")]
impl RemoteEnv for KernelEnv {
    fn kick(&mut self, cpu: usize) {
        #[cfg(feature = "profile")]
        crate::profile::slab_count(crate::profile::WORK_SLAB_DRAIN_ASK);
        crate::arch_impl::aarch64::gic::send_sgi(crate::arch_impl::aarch64::constants::SGI_SLAB_DRAIN as u8, cpu as u8);
    }

    fn now_ns(&mut self) -> u64 {
        crate::arch_ticks_to_nanos(crate::arch_read_timestamp())
    }

    /// DAIF.I or DAIF.F: either one holds this CPU's drain interrupt off,
    /// since VMware delivers the GIC's interrupts as FIQs.
    fn masked(&self) -> bool {
        let daif: u64;
        // SAFETY: reads a status register.
        unsafe { core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack, preserves_flags)) };
        super::magazine::owner::daif_holds_drain_off(daif)
    }

    /// `arch_without_interrupts` sets DAIF.I and DAIF.F, so no hit, slow
    /// path or drain interrupt on this CPU runs inside `f`, and the CPU
    /// named inside cannot change under it.
    fn quiet<R>(&mut self, f: impl FnOnce(Option<usize>) -> R) -> R {
        crate::arch_without_interrupts(|| f(named_cpu()))
    }

    fn relax(&mut self) {
        core::hint::spin_loop();
    }
}

/// `SGI_SLAB_DRAIN`'s handler, in hard IRQ context after `handle_irq`'s
/// rewind: one service step of this CPU's mailbox (`Kmem::drain_interrupt`),
/// raising the interrupt again if more is due. A `boot_tests` kernel serves
/// the slab fixture's mailbox the same way, so its oracle reaches this path.
#[cfg(target_arch = "aarch64")]
pub fn drain_interrupt() {
    let Some(cpu) = named_cpu() else { return };
    #[cfg(feature = "profile")]
    crate::profile::slab_count(crate::profile::WORK_SLAB_DRAIN_SERVE);
    KMEM.drain_interrupt(cpu, &mut KernelEnv);
    #[cfg(feature = "boot_tests")]
    super::slab_fixture::drain_interrupt(cpu);
}

/// Freeze turns a reading or release tries before it is called incomplete.
#[cfg(target_arch = "aarch64")]
const FREEZE_TRIES: usize = 50;

/// Run `read` while each owner of `kmem` is frozen with `kind`, with this
/// CPU's interrupts masked for `read`. The wait for acknowledgements runs
/// with this CPU's interrupt state as the caller left it. Absent when no
/// turn completed within `FREEZE_TRIES`.
#[cfg(target_arch = "aarch64")]
pub(super) fn with_freeze<B: Backing, R>(kmem: &Kmem<B>, kind: FreezeKind, read: impl FnOnce(&FreezeTurn) -> R) -> Option<R> {
    let mut env = KernelEnv;
    for _ in 0..FREEZE_TRIES {
        let Some(turn) = kmem.freeze_begin(kind, &mut env) else {
            env.relax();
            continue;
        };
        let end = loop {
            if let Some(end) = kmem.freeze_step(&turn, &mut env) {
                break end;
            }
            env.relax();
        };
        if end == WaitEnd::Complete {
            let result = crate::arch_without_interrupts(|| read(&turn));
            kmem.freeze_end(turn);
            return Some(result);
        }
        kmem.freeze_end(turn);
    }
    None
}

/// Install the per-CPU slot table for the `cpus` CPUs the firmware
/// describes (5.4a): one null slot each, from the shared path. Called once,
/// on the boot CPU, before another CPU starts. If the table cannot be had,
/// the CPUs stay on the shared path, which is correct and slower.
pub fn init_cpu_slots(cpus: usize) {
    let count = cpus.max(1);
    let Ok(layout) = Layout::array::<AtomicPtr<CpuCaches>>(count) else {
        return;
    };
    let Ok(table) = try_alloc(layout, Ctx::Normal) else {
        CPUS_UNREGISTERED.fetch_add(count as u64, Ordering::Relaxed);
        return;
    };
    let table = table.cast::<AtomicPtr<CpuCaches>>().as_ptr();
    // SAFETY: the block holds `count` slots and no code frees it.
    let slots = unsafe {
        for index in 0..count {
            table.add(index).write(AtomicPtr::new(core::ptr::null_mut()));
        }
        core::slice::from_raw_parts(table, count)
    };
    if KMEM.install_slots(slots) {
        #[cfg(target_arch = "aarch64")]
        install_root(&SLAB_ROOT, &KMEM);
    }
    super::large::init_cpu_arenas(count);
    super::frame_allocator::init_cpu_page_caches(count);
}

/// Build this CPU's magazines from the shared path and publish them in its
/// slot (5.4a). The CPU calls this once its per-CPU id is readable and
/// before it enables interrupts. A CPU with no slot, or whose block cannot
/// be had, stays on the shared path.
pub fn register_cpu() {
    super::frame_allocator::register_cpu_page_cache();
    let registered = crate::arch_without_interrupts(|| {
        let cpu = named_cpu()?;
        if cpu >= KMEM.slot_count() {
            return None;
        }
        let block = try_alloc(Layout::new::<CpuCaches>(), Ctx::Normal).ok()?.cast::<CpuCaches>();
        // SAFETY: the block is sized and aligned for `CpuCaches`, and a
        // published block lives for the kernel's lifetime.
        let caches: &'static CpuCaches = unsafe {
            block.as_ptr().write(CpuCaches::new());
            &*block.as_ptr()
        };
        KMEM.register(cpu, caches).then_some(())
    });
    let counter = if registered.is_some() { &CPUS_REGISTERED } else { &CPUS_UNREGISTERED };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// One object of a named cache (memory/slab.rs), from its slabs.
pub(crate) fn named_take(cache: &SlabCache) -> Option<NonNull<u8>> {
    let mut one = [core::ptr::null_mut(); 1];
    crate::arch_without_interrupts(|| cache.take(&mut one, true, KMEM.backing(), KMEM.descriptors())).ok()?;
    NonNull::new(one[0])
}

/// Free an object of a named cache, checked against its slab first.
pub(crate) fn named_put(cache: &SlabCache, object: NonNull<u8>) {
    cache.check(object, KMEM.backing());
    crate::arch_without_interrupts(|| cache.put(&[object.as_ptr()], KMEM.backing(), KMEM.descriptors()));
}

/// Give back a named cache's empty slabs, for the slab shrinker.
pub(crate) fn named_release_empty(cache: &SlabCache) -> usize {
    cache.release_empty(KMEM.backing(), KMEM.descriptors())
}

fn slab_count() -> usize {
    KMEM.reclaimable() + super::slab::reclaimable()
}

fn slab_scan(target: usize, _ctx: ReclaimCtx) -> usize {
    let pages = KMEM.shrink(target);
    pages + super::slab::release_empty()
}

/// The slab layer's cached objects back to the page layer, as reclaim's
/// `release_freed` gives them back but from each CPU and with no target:
/// the named caches' empty slabs, then each CPU's magazines into the depots,
/// the depot magazines to their slabs and the empty slabs
/// (`Kmem::release_cached`). A suite's memory reading calls it after the
/// block cache's release (DEV-139), whose freed entries otherwise stay in
/// magazines and keep their slabs' pages. It leaves the span arenas' kept
/// spans and the page caches alone, so both readings hold them alike.
///
/// Its locks are taken with `try_lock`. Returns whether the release was
/// complete: false when a busy lock left rounds or an empty slab a later
/// release could give back, which would offset a leak between two readings
/// (the review of #3421). The named caches go first, because their slabs'
/// descriptors return to the descriptor cache `release_cached` empties.
///
/// On ARM64 each owner moves its own magazines to the depots under a
/// `Release` freeze, which holds through the shrinker and the completeness
/// check, so no owner refills a magazine between them.
pub fn release_slab_caches() -> bool {
    #[cfg(target_arch = "aarch64")]
    return with_freeze(&KMEM, FreezeKind::Release, |_| {
        super::slab::release_empty();
        let (_, room) = KMEM.shrink_for_reading();
        room && KMEM.reclaimable_for_reading() == 0 && super::slab::reclaimable() == 0
    })
    .unwrap_or(false);
    #[cfg(target_arch = "x86_64")]
    crate::arch_without_interrupts(|| {
        super::slab::release_empty();
        let (_, complete) = KMEM.release_cached();
        complete && super::slab::reclaimable() == 0
    })
}

/// The slab shrinker, the cheapest (7.3): depot magazines back to their
/// slabs, then empty slabs back to the page layer.
static SLAB_SHRINKER: Shrinker = Shrinker::new("slab", 10, slab_count, slab_scan);

/// Register the slab shrinker; called once, when the heap is set up.
pub(super) fn init_slab_layer() {
    register_shrinker(&SLAB_SHRINKER);
}

pub(crate) fn auxiliary_stats() -> (super::slab_cache::CacheStats,
    [super::slab_cache::CacheStats; super::magazine::ROUNDS.len()]) {
    KMEM.auxiliary_stats()
}

/// One class's counts. Reading the CPUs' magazines takes their locks with
/// `try_lock`, so this CPU's interrupts are masked for the read: an
/// interrupt that allocates must not find this CPU's own lock held.
///
/// On ARM64 only this CPU's magazines are read: another owner edits its own
/// without its lock, so their rounds count as live here.
pub(crate) fn class_stats(class: usize) -> super::magazine::ClassStats {
    #[cfg(target_arch = "aarch64")]
    return crate::arch_without_interrupts(|| KMEM.class_stats_owner(class, named_cpu()));
    #[cfg(target_arch = "x86_64")]
    crate::arch_without_interrupts(|| KMEM.class_stats(class))
}

/// Pages the slab layer holds: its slabs, descriptors and magazines.
pub fn slab_pages() -> usize {
    (0..CLASS_COUNT).map(|class| class_stats(class).slabs.slabs).sum::<usize>() + KMEM.overhead_pages()
}

/// Count a page fault that could not get a frame. Its process still gets
/// SIGKILL until E3 chooses a victim.
pub fn note_fault_out_of_memory() {
    FAULT_OUT_OF_MEMORY.fetch_add(1, Ordering::Relaxed);
}

/// Lines `write_stats` writes, for a reader that reserves its buffer first:
/// 3 heap lines, 18 allocator and slab lines, a row per class, the kernel
/// windows' 14, the span and vmap layers' 5, a row per span arena for up to
/// 8 CPUs and the shared one (more grow the buffer), the reading release's
/// row, a slack row per arena for the same 9, and a stamp row per class;
/// and a page row for the descriptors, the magazines and each of the 2
/// named caches.
pub const STATS_LINES: usize = 3 + 18 + CLASS_COUNT + 14 + 5 + 9 + 1 + 9 + CLASS_COUNT + 4;

/// The heap's size, the slow path's counts, and a row per size class, as
/// `name value` lines.
pub fn write_stats(out: &mut impl core::fmt::Write) -> core::fmt::Result {
    let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
    let heap = heap_stats();
    writeln!(out, "heap_live_bytes {}", heap.live_bytes)?;
    writeln!(out, "heap_frames {}", heap.frames)?;
    writeln!(out, "heap_peak_frames {}", heap.peak_frames)?;
    for (index, ctx) in ["normal", "noreclaim", "atomic"].iter().enumerate() {
        writeln!(out, "alloc_slow_{ctx} {}", load(&STATS.slow[index]))?;
        writeln!(out, "alloc_refused_{ctx} {}", load(&STATS.refused[index]))?;
        writeln!(out, "alloc_failed_{ctx} {}", load(&STATS.failed[index]))?;
    }
    writeln!(out, "alloc_reserve_hits {}", load(&STATS.reserve_hits))?;
    writeln!(out, "reclaim_runs {}", load(&STATS.reclaim_runs))?;
    writeln!(out, "reclaim_frames {}", load(&STATS.reclaim_frames))?;
    writeln!(out, "reclaim_busy {}", load(&STATS.reclaim_busy))?;
    writeln!(out, "fault_out_of_memory {}", load(&FAULT_OUT_OF_MEMORY))?;
    writeln!(out, "slab_cpu_slots {}", KMEM.slot_count())?;
    writeln!(out, "slab_cpus_registered {}", load(&CPUS_REGISTERED))?;
    writeln!(out, "slab_cpus_shared {}", load(&CPUS_UNREGISTERED))?;
    writeln!(out, "slab_overhead_pages {}", KMEM.overhead_pages())?;
    // The slab page source's pages outside the size classes, by kind, so a
    // reader can tell one kind's page from another's at the frames report's
    // shared site (the round 2 review of #3443, Major 5).
    writeln!(out, "slab_pages_descriptors {}", KMEM.descriptor_pages())?;
    writeln!(out, "slab_pages_magazines {}", KMEM.magazine_pages())?;
    for (name, pages) in super::slab::slab_pages() {
        writeln!(out, "slab_pages_named_{name} {pages}")?;
    }
    for (class, size) in CLASSES.iter().enumerate() {
        let stats = class_stats(class);
        writeln!(
            out,
            "slab_{size} slabs={} objects={} empty={} cpu_rounds={} depot_rounds={} magazine={}",
            stats.slabs.slabs,
            stats.slabs.objects,
            stats.slabs.empty,
            stats.cpu_rounds,
            stats.depot_rounds,
            stats.magazine_rounds
        )?;
    }
    super::frame_allocator::write_zone_stats(out)?;
    super::kva::write_stats(out)?;
    super::large::write_stats(out)?;
    super::heap_holders::write(out)?;
    write_slab_stamp(out)
}

/// `slab_stamp_<size> epoch= slabs= live= empty= slack=` per class: the
/// last reading release's stamp, with its slack, slabs less
/// ceil(live / (4096 / size)): a size class's slab holds `PAGE / size`
/// objects (`SlabCache::new`), so each live object takes that share of a
/// slab, the slab's unused tail included. A reading counts it only when its
/// epoch is the last complete release's (`span_release ... complete=`).
fn write_slab_stamp(out: &mut impl core::fmt::Write) -> core::fmt::Result {
    let (epoch, classes) = crate::arch_without_interrupts(|| {
        let stamp = SLAB_STAMP.lock();
        (stamp.epoch, stamp.classes)
    });
    for (class, size) in CLASSES.iter().enumerate() {
        let ClassLive { slabs, live, empty } = classes[class];
        // A live count past its slabs' room is impossible; written as 0 slack, the
        // reader's check of slack against slabs and live then refuses the row.
        let slack = slabs.saturating_sub(live.div_ceil(PAGE / size));
        writeln!(out, "slab_stamp_{size} epoch={epoch} slabs={slabs} live={live} empty={empty} slack={slack}")?;
    }
    Ok(())
}

/// Queue an item in space already reserved by a caller's prepare phase.
pub(crate) fn push_back_reserved<T>(queue: &mut alloc::collections::VecDeque<T>, item: T) {
    assert!(queue.len() < queue.capacity());
    queue.push_back(item);
}
