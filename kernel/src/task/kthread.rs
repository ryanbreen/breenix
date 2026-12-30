use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{fence, AtomicBool, AtomicI32, AtomicU64, Ordering};

use spin::Mutex;

use super::scheduler;
use super::thread::Thread;

// Architecture-generic HAL wrappers for interrupt control and halt.
// These delegate to the correct CpuOps implementation for each architecture.
use crate::{arch_enable_interrupts, arch_halt, arch_without_interrupts as without_interrupts};

/// Kernel thread control block
pub struct Kthread {
    /// Thread ID (same as regular thread)
    pub tid: u64,
    /// Stop flag - thread should check this and exit
    should_stop: AtomicBool,
    /// Exit code set by thread
    exit_code: AtomicI32,
    /// Whether thread has exited
    exited: AtomicBool,
    /// Parked flag for sleep/wake
    parked: AtomicBool,
}

#[derive(Clone)]
pub struct KthreadHandle {
    inner: Arc<Kthread>,
}

impl KthreadHandle {
    /// Get the thread ID of this kthread
    pub fn tid(&self) -> u64 {
        self.inner.tid
    }

    /// Failure-snapshot observation only; does not change the park handoff.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn is_parked(&self) -> bool {
        self.inner.parked.load(Ordering::Acquire)
    }
}

#[derive(Debug)]
pub enum KthreadError {
    SpawnFailed,
    AlreadyStopped,
    #[allow(dead_code)] // Part of public API, may be used by future kthread operations
    NotFound,
}

struct KthreadStart {
    func: Option<Box<dyn FnOnce() + Send + 'static>>,
}

/// The running kernel threads, in the order of their thread IDs.
static KTHREAD_REGISTRY: Mutex<Vec<Arc<Kthread>>> = Mutex::new(Vec::new());

/// Create and immediately start a kernel thread
pub fn kthread_run<F>(func: F, name: &str) -> Result<KthreadHandle, KthreadError>
where
    F: FnOnce() + Send + 'static,
{
    kthread_run_with(func, name, scheduler::spawn_admitted)
}

/// The threads `service` started.
static SERVICES: AtomicU64 = AtomicU64::new(0);

/// Create and immediately start a kernel thread that runs until the machine
/// stops, at the first use of what it serves: `FirstUse` calls it, which starts
/// each service once. A suite's memory reading counts its stack as the kernel's,
/// whichever case came first (`service_stack_pages`).
pub fn service<F>(func: F, name: &str) -> Result<KthreadHandle, KthreadError>
where
    F: FnOnce() + Send + 'static,
{
    let started = kthread_run(func, name)?;
    SERVICES.fetch_add(1, Ordering::Release);
    Ok(started)
}

/// The pages of the stacks of the threads `service` started.
pub fn service_stack_pages() -> u64 {
    SERVICES.load(Ordering::Acquire) * crate::memory::kernel_stack::KERNEL_STACK_PAGES
}

/// Create a kernel thread whose per-CPU work requires it to stay on `cpu`.
///
/// Used by CPU-local softirq daemons and their deferral probe.
pub fn kthread_run_on_cpu<F>(func: F, name: &str, cpu: usize) -> Result<KthreadHandle, KthreadError>
where
    F: FnOnce() + Send + 'static,
{
    kthread_run_with(func, name, move |thread, admission| {
        scheduler::spawn_on_cpu_admitted(thread, admission, cpu)
    })
}

/// A kernel thread built but not published, for slice 3e's pin-guard oracle.
///
/// The oracle needs a real `Thread` row -- the migration sites it drives look
/// their subject up in the scheduler's own table -- but it is not built to be
/// dispatched: the context here has no `KthreadStart` argument, so running it
/// would enter `kthread_entry` with a null start block. The oracle publishes
/// it, drives the sites, takes it back out and drops it, all inside 1
/// scheduler-lock acquisition with interrupts masked, which is what keeps 0 of
/// the other CPUs able to select it.
/// claim-lint:ok: 1 of 1 publication and 1 of 1 withdrawal are inside the same
/// `without_interrupts(|| lock_scheduler())` window in
/// `scheduler::emit_pin_guard_oracle`
///
/// It is deliberately NOT registered in `KTHREAD_REGISTRY`: 0 of the registry's
/// operations -- join, park, stop -- have a caller for this tid, and a registry
/// row for a thread with 0 dispatches would outlive the probe.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub(crate) fn build_pin_guard_probe_thread() -> Option<Box<Thread>> {
    Thread::new_kernel("pin-guard-probe".into(), kthread_entry, 0)
        .ok()
        .map(Box::new)
}

#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub(crate) fn kthread_run_on_cpu_for_test<F>(
    func: F,
    name: &str,
    cpu: usize,
) -> Result<KthreadHandle, KthreadError>
where
    F: FnOnce() + Send + 'static,
{
    kthread_run_with(func, name, move |thread, admission: scheduler::Admission| {
        scheduler::spawn_on_cpu_for_test(admission.into_box(thread), cpu)
    })
}

/// Test-only: run a kernel thread published through the production placement
/// path, pinned afterwards to whichever CPU that path selected. The selected
/// CPU is reported through `placed_cpu`.
#[cfg(all(target_arch = "aarch64", feature = "arm_a_609"))]
pub(crate) fn kthread_run_pinned_where_placed_for_test<F>(
    func: F,
    name: &str,
    placed_cpu: &core::sync::atomic::AtomicUsize,
) -> Result<KthreadHandle, KthreadError>
where
    F: FnOnce() + Send + 'static,
{
    kthread_run_with(func, name, move |thread, admission: scheduler::Admission| {
        placed_cpu.store(
            scheduler::spawn_pinned_where_placed_for_test(admission.into_box(thread)),
            Ordering::Release,
        );
    })
}

/// Build a kernel thread running `func` and publish it with `spawn_thread`.
/// The thread, its start block, its registry row and its admission are
/// allocated first (E1-13): a refusal returns `SpawnFailed` before the
/// thread is registered or published.
fn kthread_run_with<F, S>(
    func: F,
    name: &str,
    spawn_thread: S,
) -> Result<KthreadHandle, KthreadError>
where
    F: FnOnce() + Send + 'static,
    S: FnOnce(Thread, scheduler::Admission),
{
    use super::fallible::{try_arc, try_box, try_string};
    let admission = scheduler::reserve_admission(super::thread::ThreadPrivilege::Kernel)
        .map_err(|_| KthreadError::SpawnFailed)?;
    let name = try_string(name).map_err(|_| KthreadError::SpawnFailed)?;
    let mut thread = Thread::new_kernel(name, kthread_entry, 0)
        .map_err(|_| KthreadError::SpawnFailed)?;

    let tid = thread.id;
    let kthread = try_arc(Kthread {
        tid,
        should_stop: AtomicBool::new(false),
        exit_code: AtomicI32::new(0),
        exited: AtomicBool::new(false),
        parked: AtomicBool::new(false),
    })
    .map_err(|_| KthreadError::SpawnFailed)?;

    let func: Box<dyn FnOnce() + Send + 'static> =
        try_box(func).map_err(|_| KthreadError::SpawnFailed)?;
    let start = try_box(KthreadStart { func: Some(func) }).map_err(|_| KthreadError::SpawnFailed)?;

    // Registered before it is spawned: kthread_entry looks itself up. Masked,
    // as every use of the registry is, so that its holder is never preempted.
    without_interrupts(|| {
        let mut registry = KTHREAD_REGISTRY.lock();
        registry.try_reserve(1).map_err(|_| KthreadError::SpawnFailed)?;
        let at = registry.partition_point(|entry| entry.tid < tid);
        registry.insert(at, Arc::clone(&kthread));
        Ok(())
    })?;
    // Pass the KthreadStart pointer as the argument to kthread_entry
    // x86_64: argument passed in RDI register (System V ABI)
    // ARM64: argument passed in X0 register (AAPCS64)
    #[cfg(target_arch = "x86_64")]
    {
        thread.context.rdi = Box::into_raw(start) as u64;
    }
    #[cfg(target_arch = "aarch64")]
    {
        thread.context.x0 = Box::into_raw(start) as u64;
    }

    without_interrupts(|| spawn_thread(thread, admission));

    Ok(KthreadHandle { inner: kthread })
}

/// Signal thread to stop (non-blocking)
pub fn kthread_stop(handle: &KthreadHandle) -> Result<(), KthreadError> {
    if handle.inner.exited.load(Ordering::Acquire) {
        return Err(KthreadError::AlreadyStopped);
    }

    if handle.inner.should_stop.swap(true, Ordering::AcqRel) {
        return Err(KthreadError::AlreadyStopped);
    }

    // Always call unpark to wake the thread. This handles two cases:
    // 1. If parked via kthread_park(), this wakes it immediately
    // 2. If not parked, this is harmless but ensures the thread gets scheduled
    // The kthread should use kthread_park() in its wait loop, not bare HLT,
    // to ensure kthread_stop() can wake it promptly.
    kthread_unpark(handle);

    Ok(())
}

/// Check if current thread should stop (called by kthread function)
pub fn kthread_should_stop() -> bool {
    current_kthread()
        .map(|handle| handle.inner.should_stop.load(Ordering::Acquire))
        .unwrap_or(false)
}

/// Park current thread until unparked (sleep)
/// Use this in kthread wait loops instead of bare HLT to ensure kthread_stop() can wake promptly.
pub fn kthread_park() {
    kthread_park_if(|| true);
}

/// Publish sleep intent before checking the work predicate. An unpark after
/// publication clears the flag; work published earlier makes the predicate false.
/// The predicate must be nonblocking and safe with interrupts enabled.
pub fn kthread_park_if(should_park: impl FnOnce() -> bool) {
    let handle = match current_kthread() {
        Some(h) => h,
        None => return, // Not a kthread, nothing to do
    };

    // Set parked flag first
    handle.inner.parked.store(true, Ordering::Release);
    // The flag must be visible to every CPU before the predicate is read. A
    // store may otherwise wait in this CPU's store buffer while the later loads
    // complete (Intel SDM volume 3, 10.2.3.4): a waker's clear would then come
    // first in memory, and the flag would overwrite it after the predicate had
    // missed the waker's work. With the fence, a predicate that misses the
    // work means that the waker's clear, which follows the work, lands after
    // the flag. A waker needs no fence, so a wake costs what it did.
    fence(Ordering::SeqCst);

    // CRITICAL: Check should_stop AFTER setting parked to handle race with kthread_stop().
    // If kthread_stop() was called before we set parked, we need to return immediately.
    // If kthread_stop() is called after we set parked, it will call kthread_unpark().
    if !should_park() || handle.inner.should_stop.load(Ordering::Acquire) {
        handle.inner.parked.store(false, Ordering::Release);
        return;
    }

    // Wait in a loop until we're actually unparked.
    // For kthreads, we use the simple Blocked state (not BlockedOnSignal which
    // is designed for userspace syscalls and has special signal delivery logic).
    while handle.inner.parked.load(Ordering::Acquire) {
        // CRITICAL: Disable interrupts while updating scheduler state to prevent
        // race where timer interrupt fires between marking blocked and removing from queue
        without_interrupts(|| {
            // Re-check parked under interrupt disable to handle race with unpark
            if !handle.inner.parked.load(Ordering::Acquire) {
                return; // Already unparked, don't block
            }

            // Mark thread as Blocked and remove from ready queue.
            // The publication goes through the inventoried `block_current`
            // primitive so no blocked state is written outside the family, and
            // the departure comes with it: the primitive removes the current
            // thread from every per-CPU ready queue in the same acquisition, so
            // there is no longer a caller-side dequeue to forget.
            scheduler::with_current(|sched| {
                // Serialize the final sleep decision with unpark's flag clear.
                if handle.inner.parked.load(Ordering::Acquire) {
                    sched.block_current();
                }
            });
        });

        // Check again after critical section - unpark might have happened
        if !handle.inner.parked.load(Ordering::Acquire) {
            break;
        }

        // Set resched_wanted so context switch happens
        scheduler::yield_current();

        // HLT/WFI waits for the next interrupt (timer) which will perform the actual context switch
        arch_halt();
    }
}

/// Unpark a parked thread (wake)
pub fn kthread_unpark(handle: &KthreadHandle) {
    // x86_64: under the lock of the CPU that owns the thread, or held for it
    // (`scheduler::unblock_thread`), not the whole scheduler (#1649).
    #[cfg(target_arch = "x86_64")]
    {
        handle.inner.parked.store(false, Ordering::Release);
        let _ = scheduler::unblock_thread(handle.inner.tid);
    }
    #[cfg(not(target_arch = "x86_64"))]
    scheduler::with_scheduler(|sched| {
        handle.inner.parked.store(false, Ordering::Release);
        sched.unblock(handle.inner.tid);
    });
    // CRITICAL: Set resched_wanted to ensure a context switch happens soon.
    // Without this, the unparked thread won't run until the current thread's
    // quantum expires (up to 50ms). This matches spawn()'s behavior of setting
    // resched_wanted after adding a thread to ready_queue.
    scheduler::set_resched_wanted();
}

/// `kthread_unpark` from a caller that may hold a scheduler lock, or that has
/// interrupted one that does. The wake goes through the thread's wake inbox
/// (`scheduler::publish_thread_wake`), which is applied under the scheduler
/// lock that `kthread_park_if` takes for its last look at `parked`: before that
/// look, the thread reads the cleared flag and stays awake; after it, the wake
/// finds the thread blocked.
#[cfg(target_arch = "aarch64")]
pub fn kthread_unpark_lock_free(handle: &KthreadHandle) {
    handle.inner.parked.store(false, Ordering::Release);
    scheduler::publish_thread_wake(handle.inner.tid);
}

/// Test-only, non-blocking probe of whether a kthread has exited.
///
/// Boot-test coordinators (which run synchronously on CPU 0) use this to bound
/// their cross-CPU join waits: they poll this flag with their own capped
/// spin-loop instead of blocking unboundedly in `kthread_join`, so a lost
/// wakeup on a secondary CPU surfaces as an actionable test failure rather than
/// a silent harness hang. This is a pure read; it changes no production
/// behavior and matches the SeqCst ordering `kthread_join` uses.
/// The arch term is load-bearing: every call site is aarch64-gated, and widening
/// it dirties the x86 `boot_tests` build.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub(crate) fn kthread_has_exited_for_test(handle: &KthreadHandle) -> bool {
    handle.inner.exited.load(Ordering::SeqCst)
}

/// Wait for kthread to exit and return its exit code
/// Blocks the calling context until the thread terminates
pub fn kthread_join(handle: &KthreadHandle) -> Result<i32, KthreadError> {
    // Check if already exited - return immediately with exit_code
    // Use SeqCst to match kthread_exit()'s SeqCst store
    if handle.inner.exited.load(Ordering::SeqCst) {
        return Ok(handle.inner.exit_code.load(Ordering::Acquire));
    }

    // Wait for thread to exit using HLT/WFI to allow timer interrupts
    // This lets the scheduler run the kthread to completion
    while !handle.inner.exited.load(Ordering::SeqCst) {
        arch_halt();
    }

    // The SeqCst load above synchronizes with kthread_exit()'s SeqCst store,
    // ensuring we see the exit_code written before the exited flag
    Ok(handle.inner.exit_code.load(Ordering::Acquire))
}

/// Exit the current kthread with a specific exit code.
pub fn kthread_exit(code: i32) -> ! {
    release_held_preemption();
    let handle = current_kthread().expect("kthread_exit called outside kthread");
    #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
    crate::tracing::providers::teardown::record_kthread_exit_stage_for_test(handle.inner.tid);

    // Store exit_code BEFORE setting exited flag with a release fence.
    // This ensures kthread_join() sees the exit_code when it observes exited=true.
    handle.inner.exit_code.store(code, Ordering::Release);
    handle.inner.parked.store(false, Ordering::Release);

    // CRITICAL: Perform all lock-protected cleanup BEFORE setting exited=true.
    // kthread_join() returns as soon as it sees exited=true, and the caller may
    // immediately call kthread_run() which acquires KTHREAD_REGISTRY and SCHEDULER
    // locks with interrupts disabled. If we set exited=true first and then try to
    // acquire these locks with interrupts enabled, we can be preempted while
    // holding them — and the caller's kthread_run (with IRQs disabled) deadlocks.
    //
    // Use without_interrupts to match kthread_run's locking pattern and prevent
    // preemption while holding KTHREAD_REGISTRY lock.
    without_interrupts(|| {
        let mut registry = KTHREAD_REGISTRY.lock();
        if let Ok(at) = registry.binary_search_by_key(&handle.inner.tid, |entry| entry.tid) {
            registry.remove(at);
        }
    });
    #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
    crate::tracing::providers::teardown::record_kthread_exit_stage_for_test(handle.inner.tid);

    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
    scheduler::clear_cpu_affinity_for_test(handle.inner.tid);

    // Keep termination and exit publication interrupt-free: a scheduling pass
    // between them would strand the terminated thread forever, so kthread_join()
    // could never return. Nothing is reordered: exited remains last, after every
    // lock-protected cleanup step, preserving the documented ordering contract
    // with kthread_join() and kthread_run(). This region is only a few stores plus
    // one already-masked scheduler-lock acquisition, so interrupt latency is
    // unaffected.
    without_interrupts(|| {
        scheduler::with_current(|sched| {
            if let Some(thread) = sched.current_thread_mut() {
                thread.set_terminated();
            }
        });
        #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
        crate::tracing::providers::teardown::record_kthread_exit_stage_for_test(handle.inner.tid);
        scheduler::set_resched_wanted();

        // Set exited LAST — after all lock-protected cleanup is done.
        // Use SeqCst to provide a total order with kthread_join()'s acquire load.
        handle.inner.exited.store(true, Ordering::SeqCst);
        #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
        crate::tracing::providers::teardown::record_kthread_exit_stage_for_test(handle.inner.tid);
    });

    loop {
        unsafe {
            arch_enable_interrupts();
        }
        arch_halt();
    }
}

/// A balanced exit holds no PREEMPT level and returns at once. A held one is a
/// leak (E24 ledger 703): exit does not unwind, so its owner cannot release it,
/// and while it is held x86's kernel-mode interrupt return keeps resuming the
/// terminated thread instead of switching (interrupts/context_switch.rs).
/// Post one receipt, then release the level so the rest of the exit runs as a
/// balanced one does. Whatever the leaked level's owner held stays held either
/// way; only the CPU is recovered.
fn release_held_preemption() {
    let count = crate::per_cpu::context_count();
    let held = crate::per_cpu::preemption_depth();
    if held == 0 {
        return;
    }
    static HELD_EXIT: crate::log_notice::Record = crate::log_notice::Record::new();
    super::preempt_fault::post(
        &HELD_EXIT,
        "kthread_exit_released",
        count,
        crate::per_cpu::preempt_underflow_count(),
    );
    for _ in 0..held {
        crate::per_cpu::preemption_release();
    }
}

/// Get handle for current kthread (if running in one)
pub fn current_kthread() -> Option<KthreadHandle> {
    let tid = scheduler::current_thread_id()?;
    // Disable interrupts while holding KTHREAD_REGISTRY to match kthread_run's
    // locking pattern. Without this, a timer interrupt could preempt us while
    // holding the lock, and another thread calling kthread_run (with IRQs disabled)
    // would deadlock trying to acquire the same lock.
    without_interrupts(|| {
        let registry = KTHREAD_REGISTRY.lock();
        let at = registry.binary_search_by_key(&tid, |entry| entry.tid).ok()?;
        Some(KthreadHandle { inner: Arc::clone(&registry[at]) })
    })
}

extern "C" fn kthread_entry(arg: u64) -> ! {
    // NOTE: No logging in kthread_entry - log statements can cause deadlocks
    // when timer interrupts fire while holding the logger lock. Use raw serial
    // output for debugging only. The KTHREAD_CREATE marker in kthread_run() is
    // sufficient for boot stage verification.

    // Breadcrumb 70: CPU 0 reached kthread_entry after ERET dispatch
    #[cfg(target_arch = "aarch64")]
    {
        let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
        if cpu_id == 0 {
            crate::arch_impl::aarch64::timer_interrupt::CPU0_BREADCRUMB_ID
                .store(70, core::sync::atomic::Ordering::Relaxed);
        }
    }

    // CRITICAL: Enable interrupts for kernel threads!
    // Kernel threads are initialized with RFLAGS = 0x002 (IF=0, interrupts disabled)
    // on x86_64, or with DAIF.I=1 (IRQs masked) on ARM64, to prevent preemption
    // during initial setup. Now that we're in the entry point, we need to enable
    // interrupts so timer interrupts can preempt us and the scheduler can switch
    // between threads.
    unsafe {
        arch_enable_interrupts();
    }

    let start = unsafe { Box::from_raw(arg as *mut KthreadStart) };
    let KthreadStart { func } = *start;

    if let Some(func) = func {
        func();
    }

    // If the thread function returns, default to exit_code=0. For custom codes, call kthread_exit(code).
    kthread_exit(0);
}
