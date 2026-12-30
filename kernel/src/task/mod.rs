use alloc::boxed::Box;
use core::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicU64, Ordering},
    task::{Context, Poll},
};

// Core task/thread modules - shared across architectures
pub mod accounting;
pub mod completion;
#[cfg(target_arch = "x86_64")]
pub(crate) mod cpu_progress;
pub(crate) mod cpu_time;
#[cfg(target_arch = "x86_64")]
pub(crate) mod dispatch_strand_census;
pub mod usage;
#[cfg(target_arch = "x86_64")]
pub fn report_dispatch_strand_census_heartbeat() {
    dispatch_strand_census::report_heartbeat_if_due();
}
#[cfg(target_arch = "x86_64")]
pub fn start_dispatch_strand_census_kthread() {
    dispatch_strand_census::start_census_kthread();
}
/// Op 6 (RELEASE_CACHES): give back the room that a peak of threads and processes left in their
/// tables, so a suite's memory readings count those there are, not the most a case made at
/// once. Each table keeps what it owes to admissions and exits that reserved it. False when
/// a smaller allocation is refused: the release is incomplete, and op 6 answers EAGAIN.
pub fn release_spare() -> bool {
    scheduler::release_thread_spare()
        && process_task::release_reclaim_spare()
        && crate::process::with_process_manager(|manager| manager.release_spare()).unwrap_or(true)
}
pub mod event_queue;
pub mod executor;
pub mod exit_tally;
pub mod fallible;
pub mod first_use;
#[cfg(target_arch = "aarch64")]
pub(crate) mod idle_tick;
pub mod nice_quantum;
pub mod nudge;
pub mod park;
pub mod park_core;
pub(crate) mod preempt_fault;
pub mod thread;
pub mod user_dispatch;
pub mod userspace_completion;
pub mod waitqueue;
pub(crate) mod wake_inbox;

// Architecture-specific context switching
// Note: context.rs contains x86_64 assembly - ARM64 uses separate implementation
#[cfg(target_arch = "x86_64")]
pub mod context;

// Scheduler and preemption - works on both x86_64 and aarch64
// (requires architecture-specific interrupt control, provided by arch_impl)
#[cfg(target_arch = "aarch64")]
pub(crate) mod lockup;
pub mod scheduler;
// Registered unconditionally: the in-path recorders it exposes are called from
// the aarch64 dispatch path in every profile, and compile to empty inline
// no-ops without `percpu_stack_custody_oracle`.
pub mod percpu_stack_oracle;
/// S1 fix 3's interleaving test: an interrupt injected inside a
/// preempt-count window, through the production IRQ path. Boot-tests only.
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub mod preempt_window_oracle;
/// Which saved switch the oracle above counts as its injection's (#3568).
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub mod preempt_window_witness;
/// Ruling S26's busy-machine reclamation leg. Boot-tests only: it pins a
/// CPU-bound thread to each online CPU its caller does not hold and lets only
/// the reclaim daemon drain.
#[cfg(feature = "boot_tests")]
pub mod reclaim_busy_oracle;
#[cfg(feature = "boot_tests")]
pub mod ret_zero_pc_oracle;
/// Whether the slab window oracle's drain ran on the interrupt it injected.
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub mod slab_drain_entry;
/// Plan section 24.7(2): the slab magazine hit's interleaving test through
/// the production IRQ path, on a private fixture cache. Boot-tests only.
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub mod slab_window_oracle;
/// The order the oracle above reads from T's saved ELR.
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub mod slab_window_witness;
#[cfg(feature = "boot_tests")]
pub mod strand_oracle;
/// #766's wake-to-dispatch latency leg. Boot-tests only: it makes 8 threads
/// CPU-bound on purpose, which is not something a shipped kernel should do.
#[cfg(feature = "boot_tests")]
pub mod timer_wake_oracle;

// Kernel threads and workqueues - work on both x86_64 and aarch64
// Uses architecture-independent types and conditional interrupt control
pub mod deferred_work;
pub mod kthread;
#[cfg(feature = "testing")]
pub mod kthread_tests;
#[cfg(any(feature = "testing", feature = "boot_tests"))]
pub mod softirq_tests;
pub mod workqueue;
#[cfg(feature = "testing")]
pub mod workqueue_tests;

// Process-related modules
// Note: process_context is available for both architectures as SavedRegisters
// is architecture-specific but needed for signal delivery on both
pub mod process_context;
// process_task uses architecture-independent types (ProcessId, scheduler, Thread)
pub mod process_task;
// What each deferred-reclaim receipt waits on, for /proc/breenix/frames
pub(crate) mod receipt_census;
// The retirement fence's epoch arithmetic on a set of CPUs (exit-time retirement)
#[cfg(target_arch = "aarch64")]
pub(crate) mod retire_fence;

// Re-export kthread public API for kernel-wide use
// These are intentionally available but may not be called yet
#[allow(unused_imports)]
pub use kthread::{
    kthread_exit, kthread_join, kthread_park, kthread_run, kthread_should_stop, kthread_stop,
    kthread_unpark, KthreadError, KthreadHandle,
};

// Re-export workqueue public API for kernel-wide use
#[allow(unused_imports)]
pub use workqueue::{
    flush_system_workqueue, init_workqueue, schedule_work, Work, Workqueue, WorkqueueFlags,
};

// Re-export deferred_work public API for kernel-wide use
#[allow(unused_imports)]
pub use deferred_work::{
    init_deferred_work, post_deferred, set_deferred_handler, DeferredHandler, DeferredKind,
};

#[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TaskId(u64);

impl TaskId {
    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        TaskId(NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
pub struct Task {
    id: TaskId,
    future: Pin<Box<dyn Future<Output = ()>>>,
}

impl Task {
    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    pub fn new(future: impl Future<Output = ()> + 'static) -> Task {
        Task {
            id: TaskId::new(),
            // Executor tasks are spawned at boot: a refusal stops the boot (plan 7.4).
            future: Box::into_pin(Box::try_new(future).expect("boot: executor task")),
        }
    }

    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    fn poll(&mut self, context: &mut Context) -> Poll<()> {
        self.future.as_mut().poll(context)
    }
}

#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub(crate) mod window_pin;
