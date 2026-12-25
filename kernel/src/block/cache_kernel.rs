//! System cache ownership and scheduler waits (breenfs design section 1.2).
use super::cache::{bound_for_memory, BufferCache, PressureWait, Release, Wait};
use crate::task::waitqueue::WaitQueue;
use core::sync::atomic::{compiler_fence, AtomicU64, AtomicUsize, Ordering};
use spin::Once;

pub struct KernelWait {
    generation: AtomicU64,
    queue: WaitQueue,
}

impl Wait for KernelWait {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn wait(&self, observed: u64) {
        self.wait_once(observed, None);
    }

    fn wait_for_pressure(&self, observed: u64) -> PressureWait {
        const PRESSURE_WAIT_NS: u64 = 10_000_000;
        let now_ns = || {
            let (seconds, nanos) = crate::time::get_monotonic_time_ns();
            (seconds as u64).saturating_mul(1_000_000_000).saturating_add(nanos as u64)
        };
        let deadline = now_ns().saturating_add(PRESSURE_WAIT_NS);
        self.wait_once(observed, Some(deadline));
        if self.generation() != observed {
            PressureWait::Progress
        } else if now_ns() >= deadline {
            PressureWait::TimedOut
        } else {
            PressureWait::Unavailable
        }
    }

    fn wake_all(&self) {
        self.generation.fetch_add(1, Ordering::Release);
        self.queue.notify_all();
    }
}

impl KernelWait {
    /// Sleep until the generation moves past `observed` or `deadline`. The
    /// callers recheck the generation, so each end returns to them. A
    /// context that may not park gets a receipt (`task::park`) and returns at
    /// once. Since E2.4 the boot continuation reads no storage, so it has no
    /// sleep of its own here.
    fn wait_once(&self, observed: u64, deadline: Option<u64>) {
        use crate::task::park::{self, WaitEnd, WaitMode};
        assert_io_context();
        if self.generation() != observed {
            return;
        }
        if crate::task::scheduler::current_thread_id().is_none() {
            return;
        }
        // No kill ends this wait, so a pending one must not keep it awake.
        let _custody = crate::task::thread::KillCustody::try_enter();
        let end = park::wait(
            &self.queue,
            || self.generation() != observed,
            deadline,
            WaitMode::Uninterruptible,
        );
        if matches!(end, Ok(WaitEnd::NoMemory | WaitEnd::Killed)) && deadline.is_none() {
            park_for_wait_retry();
        }
    }

}

/// Back off if no waiter could be published. Use the next interrupt instead
/// of allocating a scheduler timer entry, and allow the owner to run here.
/// The queue guard is gone; `task::park::retry_pause` releases the caller's
/// level for the halt if it holds one.
pub(crate) fn park_for_wait_retry() {
    crate::task::park::retry_pause();
}
pub type SystemCache = BufferCache<KernelWait>;
static CACHE: Once<SystemCache> = Once::new();
static RESIDENT_BYTES: AtomicUsize = AtomicUsize::new(0);

/// The bytes the buffers of every cache hold, [in slab objects, in frames].
pub fn held_bytes() -> [usize; 2] {
    let [slab, frames] = &super::cache::HELD;
    [slab.load(Ordering::Relaxed), frames.load(Ordering::Relaxed)]
}

fn shrinker_count() -> usize {
    CACHE.get().map_or(0, SystemCache::reclaimable_frames)
}

/// The frames the system block cache could give back, at most (its
/// charged bytes): the most a run of waiting passes can free from it.
pub fn reclaimable_frames() -> usize {
    shrinker_count()
}

/// The block cache's part of one pass of the frame allocator's waiting step
/// (E3 plan 12.4, DEV-280): the cache's walk for `frames` frames from
/// blocks in the zones `limit` lets the request use, so a DMA32 request
/// does not evict NORMAL's entries. Returns the frames given back.
pub fn reclaim_for_allocation(frames: usize, limit: crate::memory::zone::Want) -> usize {
    CACHE.get().map_or(0, |cache| {
        cache.reclaim_for_allocation(frames, |pfn| crate::memory::frame_allocator::usable_by(limit, pfn))
    })
}

fn shrinker_scan(target: usize, _ctx: crate::memory::kmem::ReclaimCtx) -> usize {
    CACHE.get().map_or(0, |cache| cache.shrink(target))
}

/// Give back the system cache's clean, unpinned entries (`release_clean`),
/// and say what it dropped and kept: 0 and 0 before the cache exists.
pub fn release_clean() -> Release {
    CACHE.get().map_or(Release::default(), SystemCache::release_clean)
}

/// The block cache's reclaim hook, after the slab and span shrinkers E1-6 and
/// E1-7 add (E1 plan, 7.3).
static SHRINKER: crate::memory::kmem::Shrinker =
    crate::memory::kmem::Shrinker::new("block-cache", 30, shrinker_count, shrinker_scan);

pub fn system_cache() -> &'static SystemCache {
    crate::arch_without_interrupts(|| {
        CACHE.call_once(|| {
            crate::memory::kmem::register_shrinker(&SHRINKER);
            let memory = crate::memory::frame_allocator::memory_stats().total_bytes;
            SystemCache::with_static_resident(
                KernelWait {
                    generation: AtomicU64::new(0),
                    queue: WaitQueue::new(),
                },
                bound_for_memory(usize::try_from(memory).unwrap_or(usize::MAX)),
                &RESIDENT_BYTES,
            )
        })
    })
}

/// Mount I/O and waits enter with the process-manager guard released.
/// Pass the incoming return address before a Rust prologue can change the stack or LR.
#[unsafe(naked)]
pub extern "C" fn assert_io_context() {
    #[cfg(target_arch = "x86_64")]
    core::arch::naked_asm!("mov rdi, [rsp]", "jmp {}", sym assert_io_context_at);
    #[cfg(target_arch = "aarch64")]
    core::arch::naked_asm!("mov x0, x30", "b {}", sym assert_io_context_at);
}

extern "C" fn assert_io_context_at(caller: usize) {
    use crate::process;

    // A preemptible worker could otherwise sample a remote holder, resume on
    // its CPU after the release, and mistake the old hold for its own.
    let held = crate::arch_without_interrupts(|| {
        compiler_fence(Ordering::SeqCst);
        let held = process::process_manager_owner_snapshot().and_then(|(owner_cpu, owner_tid)| {
            let current_cpu = process::current_process_manager_cpu();
            (owner_cpu == current_cpu).then(|| {
                (
                    owner_cpu,
                    owner_tid,
                    current_cpu,
                    process::current_process_manager_tid(),
                    crate::per_cpu::context_count(),
                )
            })
        });
        compiler_fence(Ordering::SeqCst);
        held
    });
    if let Some((owner_cpu, owner_tid, current_cpu, current_tid, preempt)) = held {
        io_context_failure(caller, owner_cpu, owner_tid, current_cpu, current_tid, preempt);
    }
}

#[cold]
#[inline(never)]
fn io_context_failure(
    caller: usize,
    owner_cpu: u64,
    owner_tid: u64,
    current_cpu: u64,
    current_tid: u64,
    preempt: u32,
) -> ! {
    use core::fmt::{self, Write};
    #[cfg(target_arch = "aarch64")]
    use crate::serial_aarch64::write_failure_byte;
    #[cfg(target_arch = "x86_64")]
    use crate::tracing::output::raw_serial_char as write_failure_byte;

    struct Receipt;
    impl Write for Receipt {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            for byte in text.bytes() {
                if !write_failure_byte(byte) {
                    return Err(fmt::Error);
                }
            }
            Ok(())
        }
    }

    let _ = write!(
        Receipt,
        "\r\n[PM_IO_ASSERT caller={caller:#x} owner_cpu={owner_cpu} owner_tid={owner_tid} \
         current_cpu={current_cpu} current_tid={current_tid} preempt={preempt}]\r\n"
    );
    panic!("block cache entered while holding the process manager");
}
