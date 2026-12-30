//! The kernel's `GlobalAlloc` (E1 plan, 6.1 and 6.6; PR E1-9). E1-9 retired
//! the fixed heap: requests up to a page go to the slab caches and their
//! per-CPU magazines (`kmem.rs`), larger ones to the span arenas and vmap
//! allocations (`large.rs`), each backed by frames from the buddy, so the
//! heap grows and shrinks with RAM. A free is routed by the pointer's
//! address. An `Atomic` request that misses may use the emergency reserve,
//! a `heap_index` pool with its own lock.
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};
use spin::Mutex;

use super::heap_index::Heap;
use super::kmem;

#[path = "heap_case.rs"]
mod case;
pub(crate) use case::{sys_heap_case, PR_HEAP_CASE};
pub(super) use case::{CaseCounts, CaseTotals, LockWait};

/// The lowest address heap memory has on ARM64, where slab pages are in the
/// high-half direct map and the span and vmap windows above it (TTBR1), and
/// the lowest kernel-half address on x86-64, below the windows' PML4 slots
/// (257 and up). No user address reaches either.
#[cfg(target_arch = "x86_64")]
pub const HEAP_REGION_START: u64 = super::layout::KERNEL_HIGHER_HALF_BASE;
#[cfg(target_arch = "aarch64")]
pub const HEAP_REGION_START: u64 = crate::arch_impl::aarch64::constants::HHDM_BASE;

/// The emergency reserve: a `heap_index` pool over frames taken at `init`,
/// behind a mutex of its own, which the refill paths do not take. Each hold
/// masks local interrupts and restores the exact prior state after the one
/// operation; do not acquire another lock, allocate, or format output while
/// holding it.
struct ReservePool {
    heap: Mutex<Heap>,
    /// The pool's address range, set once at `init`.
    start: AtomicUsize,
    end: AtomicUsize,
}

impl ReservePool {
    const fn empty() -> Self {
        Self { heap: Mutex::new(Heap::empty()), start: AtomicUsize::new(0), end: AtomicUsize::new(0) }
    }

    fn with<R>(&self, wait: bool, operation: impl FnOnce(&mut Heap) -> R) -> Option<R> {
        crate::arch_without_interrupts(|| {
            if wait {
                Some(operation(&mut self.heap.lock()))
            } else {
                self.heap.try_lock().map(|mut heap| operation(&mut heap))
            }
        })
    }

    /// # Safety
    ///
    /// `[bottom, bottom + bytes)` is mapped, writable and this pool's alone.
    unsafe fn init(&self, bottom: *mut u8, bytes: usize) {
        self.with(true, |heap| unsafe { heap.init(bottom, bytes) });
        self.start.store(bottom as usize, Ordering::Relaxed);
        self.end.store(bottom as usize + bytes, Ordering::Relaxed);
    }

    /// The pool's free bytes and largest free extent, if its lock is free now.
    fn shape(&self) -> Option<(usize, u32)> {
        self.with(false, |heap| (heap.free(), heap.free_shape().1))
    }
}

impl kmem::Pool for ReservePool {
    fn take(&self, layout: Layout, wait: bool) -> Result<NonNull<u8>, kmem::Miss> {
        self.with(wait, |heap| heap.allocate(layout).0)
            .ok_or(kmem::Miss::Busy)?
            .ok_or(kmem::Miss::Exhausted)
    }

    fn contains(&self, ptr: NonNull<u8>) -> bool {
        let address = ptr.as_ptr() as usize;
        address >= self.start.load(Ordering::Relaxed) && address < self.end.load(Ordering::Relaxed)
    }

    unsafe fn give(&self, ptr: NonNull<u8>) {
        self.with(true, |heap| unsafe { heap.deallocate(ptr) });
    }

    unsafe fn resize(&self, ptr: NonNull<u8>, new_size: usize) -> bool {
        self.with(true, |heap| unsafe { heap.resize_in_place(ptr, new_size) }).unwrap_or(false)
    }
}

/// The span arenas and vmap allocations as the front reaches them.
struct KernelLarge;

impl kmem::Large for KernelLarge {
    fn take(&self, layout: Layout, ctx: kmem::Ctx) -> Result<NonNull<u8>, kmem::AllocError> {
        super::large::allocate(layout, ctx)
    }

    fn contains(&self, ptr: NonNull<u8>) -> bool {
        super::large::contains(ptr)
    }

    unsafe fn give(&self, ptr: NonNull<u8>, layout: Layout) {
        unsafe { super::large::deallocate(ptr, layout) }
    }

    unsafe fn resize(
        &self,
        ptr: NonNull<u8>,
        layout: Layout,
        new_size: usize,
        ctx: kmem::Ctx,
    ) -> Result<NonNull<u8>, kmem::AllocError> {
        unsafe { super::large::reallocate(ptr, layout, new_size, ctx) }
    }
}

/// The kernel's allocator: the routed front over the slab layer, the span
/// and vmap layers and the emergency reserve.
struct KernelHeap {
    reserve: ReservePool,
}

impl KernelHeap {
    fn front(&self) -> kmem::Front<'_, KernelLarge, ReservePool, kmem::KernelSmall> {
        kmem::Front {
            large: &KernelLarge,
            reserve: &self.reserve,
            small: &kmem::KernelSmall,
            shrinkers: &kmem::SHRINKERS,
            reclaim: &kmem::RECLAIM,
            stats: &kmem::STATS,
        }
    }
}

/// Allocate from the kernel heap through the front, in `ctx`.
pub(super) fn allocate(layout: Layout, ctx: kmem::Ctx) -> Result<NonNull<u8>, kmem::AllocError> {
    let block = ALLOCATOR.allocate_or_reclaim(layout, ctx)?;
    super::heap_holders::took(block.as_ptr(), layout.size());
    Ok(block)
}

impl KernelHeap {
    /// The front's allocation. When its slow path came up short for want of
    /// frames, in a context that may wait for reclaim, the frame
    /// allocator's waiting step for the request's pages (E3 plan 12.4,
    /// DEV-275(3)): the shrinkers' pass is bounded and takes the lists'
    /// lock with `try_lock`, so it can free 0 pages with the cache clean.
    /// The front runs its own slow path on each attempt: its frames may come
    /// from any zone, so the registry's blindness to zones is no loss to it.
    fn allocate_or_reclaim(&self, layout: Layout, ctx: kmem::Ctx) -> Result<NonNull<u8>, kmem::AllocError> {
        let pages = layout.size().div_ceil(4096);
        super::frame_allocator::with_waiting_reclaim(pages, super::zone::Want::Any, ctx, |_, ctx| {
            self.front().allocate(layout, ctx, &kmem::KernelCpu)
        })
    }
}

/// The slow path for `frames` frames the frame allocator could not find
/// (`kmem::Front::reclaim_frames`). Returns the frames given back.
pub(super) fn reclaim_frames(frames: usize) -> usize {
    ALLOCATOR.front().reclaim_frames(frames, &kmem::KernelCpu)
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::tally(crate::profile::TALLY_ALLOC);
        if let Some(ptr) = super::checkpoint::allocate(layout) { return ptr; }
        let block = self.allocate_or_reclaim(layout, kmem::Ctx::Normal)
            .map_or(core::ptr::null_mut(), NonNull::as_ptr);
        super::heap_holders::took(block, layout.size());
        block
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if unsafe { super::checkpoint::release(ptr) } { return; }
        super::heap_holders::gives(ptr, layout.size());
        unsafe { self.front().deallocate(NonNull::new_unchecked(ptr), layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { self.alloc(layout) };
        if !ptr.is_null() {
            // Zeroing does not touch allocator metadata, so do it after interrupt
            // state is restored.
            unsafe {
                ptr.write_bytes(0, layout.size());
            }
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::tally(crate::profile::TALLY_ALLOC);
        if super::checkpoint::scoped() || super::checkpoint::owns(ptr) {
            return unsafe { self.move_block(ptr, layout, new_size) };
        }
        // A block that keeps its place (6.6) is freed later with the new
        // layout by the layer that holds it.
        super::heap_holders::gives(ptr, layout.size());
        unsafe {
            match self.front().reallocate(NonNull::new_unchecked(ptr), layout, new_size, &kmem::KernelCpu) {
                Ok(block) => {
                    super::heap_holders::took(block.as_ptr(), new_size);
                    block.as_ptr()
                }
                // A new block can wait for memory as any other request does.
                Err(_) => {
                    super::heap_holders::took(ptr, layout.size());
                    self.move_block(ptr, layout, new_size)
                }
            }
        }
    }
}

impl KernelHeap {
    /// `realloc` through a new block. Null leaves the old one as it is.
    ///
    /// # Safety
    ///
    /// As for `GlobalAlloc::realloc`.
    unsafe fn move_block(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        unsafe {
            let new = self.alloc(Layout::from_size_align_unchecked(new_size, layout.align()));
            if !new.is_null() {
                core::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
            new
        }
    }
}

#[global_allocator]
static ALLOCATOR: KernelHeap = KernelHeap { reserve: ReservePool::empty() };

/// Set up the heap: the emergency reserve, from one run of frames sized
/// from the RAM the zones manage (`kmem::reserve_frames`), and the slab
/// layer's shrinker. Requests up to a page work from the frame allocator's
/// start; larger ones need the kernel VA windows, which the caller opens
/// next with `kva::init` and `large::init`, before any request above a page.
pub fn init() -> Result<(), &'static str> {
    let managed = super::frame_allocator::memory_stats().managed_frames;
    let frames = kmem::reserve_frames(managed);
    let base = super::frame_allocator::allocate_heap_run(frames).ok_or("no frames for the emergency reserve")?;
    let offset = super::direct_map_offset().ok_or("no direct map for the emergency reserve")?;
    let bottom = (offset + base * 4096) as *mut u8;
    // SAFETY: the run's frames were just claimed for the reserve and are
    // reached through the direct map, which covers usable RAM (4.4).
    unsafe { ALLOCATOR.reserve.init(bottom, frames * 4096) };
    kmem::note_heap_frames(frames as isize);
    kmem::init_slab_layer();
    log::info!(
        "Heap initialized from frames: slab caches, span arenas and vmap, with a {} KiB emergency reserve",
        frames * 4
    );
    Ok(())
}

/// The emergency reserve's free bytes, for `kmem::heap_stats`, waiting for
/// its lock with interrupts masked.
pub(super) fn reserve_free_bytes() -> usize {
    ALLOCATOR.reserve.with(true, |heap| heap.free()).unwrap_or(0)
}

/// The emergency reserve's size in bytes.
pub(super) fn reserve_bytes() -> usize {
    ALLOCATOR.reserve.end.load(Ordering::Relaxed) - ALLOCATOR.reserve.start.load(Ordering::Relaxed)
}

/// Print the failing allocation, the slow path's state and, on x86-64, its
/// callers, before the general panic handler. The heap and serial paths may
/// already be under contention.
#[cold]
fn report_oom(layout: Layout) {
    use crate::capture::record::Writer;
    use crate::per_cpu;
    use core::sync::atomic::Ordering::Relaxed;

    let mut writer = Writer::new();
    if !writer.open("OOM") {
        return;
    }
    writer.kv_dec("size", layout.size() as u64);
    writer.kv_dec("align", layout.align() as u64);
    if let Some((cause, ctx)) = kmem::STATS.last_failure() {
        writer.kv_text("cause", cause.name());
        if let kmem::AllocError::NoFrames { zone, order } = cause {
            writer.kv_text("zone", match usize::from(zone) {
                super::zone::DMA32 => "dma32",
                super::zone::NORMAL => "normal",
                _ => "unknown",
            });
            writer.kv_dec("order", u64::from(order));
        }
        writer.kv_text("ctx", ctx.name());
    }
    let (frames, peak) = kmem::heap_frames();
    writer.kv_dec("heap_frames", frames as u64);
    writer.kv_dec("heap_peak_frames", peak as u64);
    let (spans, vmap_blocks) = super::large::block_counts();
    writer.kv_dec("spans", spans);
    writer.kv_dec("vmap_blocks", vmap_blocks);
    if let Some((free, largest)) = ALLOCATOR.reserve.shape() {
        writer.kv_dec("reserve_free", free as u64);
        writer.kv_dec("reserve_largest", u64::from(largest));
    }
    writer.kv_dec("reclaim_runs", kmem::STATS.reclaim_runs.load(Relaxed));
    writer.kv_dec("reclaim_frames", kmem::STATS.reclaim_frames.load(Relaxed));
    // Each zone's frames and watermark state, read without waiting for a
    // lock (`frame_allocator::zone_stats`).
    for (zone, stats) in super::frame_allocator::zone_stats().iter().enumerate() {
        let [present, free, cached, min, pressure] = if zone == super::zone::DMA32 {
            ["dma32_present", "dma32_free", "dma32_cached", "dma32_min", "dma32_pressure"]
        } else {
            ["normal_present", "normal_free", "normal_cached", "normal_min", "normal_pressure"]
        };
        writer.kv_dec(present, stats.present);
        writer.kv_dec(free, stats.free);
        writer.kv_dec(cached, stats.cached);
        writer.kv_dec(min, stats.min);
        writer.kv_dec(pressure, u64::from(stats.pressure));
    }
    if !per_cpu::is_initialized() {
        let _ = writer.close();
        return;
    }
    writer.kv_dec("cpu", kmem::cpu_number() as u64);
    #[cfg(target_arch = "x86_64")]
    let tid = per_cpu::current_thread_id_lock_free();
    #[cfg(target_arch = "aarch64")]
    let tid = per_cpu::current_thread().map(|thread| thread.id);
    if let Some(tid) = tid {
        writer.kv_dec("tid", tid);
    }
    // The matching ELF can use this symbol address to account for relocation.
    writer.kv_hex("anchor", alloc_error_handler as *const () as u64);
    if !writer.close() {
        return;
    }
    // The ARM64 kernel is not built with forced frame pointers, so only x86-64
    // can follow its callers' frame links.
    #[cfg(target_arch = "x86_64")]
    report_oom_frames(writer);
}

#[cfg(target_arch = "x86_64")]
#[cold]
fn report_oom_frames(mut writer: crate::capture::record::Writer) {
    use crate::per_cpu;

    let (mut frame, rsp): (u64, u64);
    unsafe {
        core::arch::asm!(
            "mov {frame}, rbp", "mov {stack}, rsp",
            frame = out(reg) frame, stack = out(reg) rsp,
            options(nomem, nostack, preserves_flags),
        );
    }
    let top = per_cpu::kernel_stack_top();
    if !super::kernel_stack::kernel_stack_contains(top, rsp) {
        return;
    }
    for index in 0..16 {
        // Follow only upward, aligned links within the current mapped stack.
        // The user frame and any unrelated RBP value will end the walk.
        if frame < rsp || frame & 7 != 0 || frame > top.saturating_sub(16) {
            break;
        }
        let (parent, pc) = unsafe {
            let words = frame as *const u64;
            (words.read(), words.add(1).read())
        };
        if !writer.open("OOM_FRAME") {
            break;
        }
        writer.kv_dec("i", index);
        writer.kv_hex("pc", pc);
        if !writer.close() || parent <= frame {
            break;
        }
        frame = parent;
    }
}

/// Handle allocation errors
#[alloc_error_handler]
fn alloc_error_handler(layout: core::alloc::Layout) -> ! {
    use core::sync::atomic::AtomicBool;

    // A secondary OOM must leave the first CPU's allocation record and
    // general panic capture readable.
    static REPORTING: AtomicBool = AtomicBool::new(false);
    if REPORTING.swap(true, Ordering::AcqRel) {
        loop {
            // SAFETY: this CPU stops here for good.
            unsafe { crate::arch_disable_interrupts() };
            #[cfg(target_arch = "x86_64")]
            x86_64::instructions::hlt();
            #[cfg(target_arch = "aarch64")]
            unsafe {
                core::arch::asm!("wfe", options(nomem, nostack));
            }
        }
    }
    crate::arch_without_interrupts(|| report_oom(layout));
    panic!("allocation error: {:?}", layout)
}
