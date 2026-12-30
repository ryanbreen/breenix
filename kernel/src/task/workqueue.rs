//! Linux-style work queues for deferred execution.
//!
//! Work queues allow kernel code to schedule work to run in process context
//! (i.e., in a kernel thread that can sleep), rather than interrupt context.
//!
//! # Architecture
//!
//! - `Work`: A unit of deferred work containing a closure
//! - `Workqueue`: Manages a queue of work items and a worker thread
//! - System workqueue: A global default workqueue for general use
//!
//! # Example
//!
//! ```rust,ignore
//! use kernel::task::workqueue::{schedule_work, Work};
//!
//! // Schedule work on the system workqueue
//! let work = Work::try_new(|| {
//!     log::info!("Deferred work executing!");
//! }, "example_work")?;
//!
//! // Optionally wait for completion
//! if schedule_work(work.clone()) {
//!     work.wait();
//! }
//! ```

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use spin::Mutex;

use super::first_use::FirstUse;
use super::kthread::{
    kthread_join, kthread_park_if, kthread_should_stop, kthread_stop, kthread_unpark, service,
    KthreadError, KthreadHandle,
};

// Architecture-generic HAL wrappers for interrupt control and halt.
use crate::{arch_enable_interrupts, arch_halt};

/// Work states
const WORK_IDLE: u8 = 0;
const WORK_PENDING: u8 = 1;
#[allow(dead_code)] // Used by Work::execute() which is part of the workqueue API
const WORK_RUNNING: u8 = 2;

/// A unit of deferred work.
///
/// Work items are created with a closure that will be executed by a worker thread.
/// The work can be queued to a workqueue and waited on for completion.
pub struct Work {
    /// The function to execute (wrapped in Option for take() semantics)
    #[allow(dead_code)] // Read by Work::execute() which is part of the workqueue API
    func: UnsafeCell<Option<Box<dyn FnOnce() + Send + 'static>>>,
    /// Current state: Idle -> Pending -> Running -> Idle
    state: AtomicU8,
    /// Set to true after func returns
    completed: AtomicBool,
    /// Debug name for this work item
    name: &'static str,
}

// SAFETY: Work is Send because:
// - func is only accessed by the worker thread (via take())
// - All other fields are atomic or immutable
unsafe impl Send for Work {}
// SAFETY: Work is Sync because:
// - func access is serialized (queued once, executed once)
// - All other fields are atomic or immutable
unsafe impl Sync for Work {}

impl Work {
    /// A new work item, refused when it cannot be allocated (E1-13). The
    /// caller still on `new` is the AHCI overdue scan in drivers/ahci, whose
    /// conversion is E1-18's.
    pub fn try_new<F>(func: F, name: &'static str) -> Result<Arc<Work>, crate::task::fallible::NoMemory>
    where
        F: FnOnce() + Send + 'static,
    {
        use crate::task::fallible::{try_arc, try_box};
        let func: Box<dyn FnOnce() + Send + 'static> = try_box(func)?;
        try_arc(Work {
            func: UnsafeCell::new(Some(func)),
            state: AtomicU8::new(WORK_IDLE),
            completed: AtomicBool::new(false),
            name,
        })
    }

    /// Create a new work item with the given function and debug name.
    pub fn new<F>(func: F, name: &'static str) -> Arc<Work>
    where
        F: FnOnce() + Send + 'static,
    {
        Arc::new(Work {
            func: UnsafeCell::new(Some(Box::new(func))),
            state: AtomicU8::new(WORK_IDLE),
            completed: AtomicBool::new(false),
            name,
        })
    }

    /// Check if this work item has completed execution.
    #[allow(dead_code)] // Part of public API for callers to poll completion status
    pub fn is_completed(&self) -> bool {
        self.completed.load(Ordering::Acquire)
    }

    /// Wait for this work item to complete.
    ///
    /// If the work is already complete, returns immediately.
    /// Otherwise, halts in a loop to allow the worker thread to run.
    ///
    /// This uses plain hlt()/wfi() matching kthread_join():
    /// - Check completion flag with SeqCst ordering
    /// - HLT/WFI waits for timer interrupt (with interrupts enabled)
    /// - Timer decrements quantum; when it expires, sets resched_wanted
    /// - Context switch to worker thread
    /// - Repeat until complete
    ///
    /// CRITICAL: Do NOT use yield_current() here! Unlike kthread_park() which is
    /// called by sleeping kthreads, wait() is called by the main thread waiting
    /// for a just-spawned worker. In TCG (software emulation), yield_current()
    /// causes pathological ping-pong switching that prevents the worker from
    /// getting enough cycles. Plain hlt()/wfi() lets the timer's natural quantum
    /// management decide when to switch, matching kthread_join() which works.
    pub fn wait(&self) {
        // Fast path: already completed
        // Use SeqCst to match kthread_join() pattern
        if self.completed.load(Ordering::SeqCst) {
            return;
        }

        // Plain HLT/WFI loop, exactly like kthread_join()
        // 1. HLT/WFI waits for timer interrupt (with interrupts enabled)
        // 2. Timer decrements quantum; when it expires, sets resched_wanted
        // 3. Context switch to worker thread
        // 4. Worker executes our work and sets completed=true
        // 5. Eventually we get scheduled again and see completed=true
        while !self.completed.load(Ordering::SeqCst) {
            arch_halt();
        }
    }

    /// Get the debug name of this work item.
    #[allow(dead_code)] // Part of public API for debugging and logging
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Transition from Idle to Pending. Returns false if not Idle.
    fn try_set_pending(&self) -> bool {
        self.state
            .compare_exchange(WORK_IDLE, WORK_PENDING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Execute this work item (called by worker thread).
    #[allow(dead_code)] // Called by worker_thread_fn which is part of the workqueue API
    fn execute(&self) {
        // Transition to Running
        self.state.store(WORK_RUNNING, Ordering::Release);

        // Take and execute the function
        // SAFETY: Only the worker thread calls execute(), and only once
        let func = unsafe { (*self.func.get()).take() };
        if let Some(func) = func {
            func();
        }

        // Mark complete and transition back to Idle
        // Use SeqCst for completed to match wait()'s SeqCst load,
        // providing a total order like kthread's exited flag pattern
        self.state.store(WORK_IDLE, Ordering::Release);
        self.completed.store(true, Ordering::SeqCst);
    }
}

/// Flags for workqueue creation (reserved for future use).
#[derive(Default)]
pub struct WorkqueueFlags {
    // Future: max_workers, priority, cpu_affinity, etc.
}

/// A workqueue manages a queue of work items and a worker thread.
pub struct Workqueue {
    /// Queue of pending work items
    queue: Mutex<VecDeque<Arc<Work>>>,
    /// The worker thread, started by the first work.
    worker: FirstUse<KthreadHandle>,
    /// Shutdown flag - signals worker to exit
    shutdown: AtomicBool,
    /// Debug name for this workqueue
    #[allow(dead_code)]
    // Used by Workqueue::queue() and ensure_worker() which are part of the workqueue API
    name: &'static str,
}

impl Workqueue {
    /// Create a new workqueue with the given name.
    /// Workqueues are created at boot (`init_workqueue`) and by the self-tests:
    /// a refusal stops the kernel (plan 7.4).
    pub fn new(name: &'static str, _flags: WorkqueueFlags) -> Arc<Workqueue> {
        Arc::try_new(Workqueue {
            queue: Mutex::new(VecDeque::new()),
            worker: FirstUse::new(),
            shutdown: AtomicBool::new(false),
            name,
        })
        .expect("boot: workqueue")
    }

    /// Queue work for execution. Returns false if work is already pending, and
    /// without a worker: the caller can then try again.
    ///
    /// The work item must be in the Idle state to be queued.
    #[allow(dead_code)] // Part of public workqueue API surface
    pub fn queue(self: &Arc<Self>, work: Arc<Work>) -> bool {
        // Reject if already pending
        if !work.try_set_pending() {
            log::warn!(
                "workqueue({}): work '{}' already pending, rejecting",
                self.name,
                work.name
            );
            return false;
        }

        // Refused, the work is left idle and unqueued, and the caller sees it was
        // not queued (E1-13). It may have interrupts masked, so it does not wait
        // for another that starts the worker.
        let Some(worker) = self.ensure_worker() else {
            work.state.store(WORK_IDLE, Ordering::Release);
            return false;
        };
        {
            let mut queue = self.queue.lock();
            if queue.try_reserve(1).is_err() {
                work.state.store(WORK_IDLE, Ordering::Release);
                return false;
            }
            crate::memory::kmem::push_back_reserved(&mut queue, work);
        }

        kthread_unpark(worker);
        true
    }

    /// Wait for all pending work to complete (flush the queue).
    pub fn flush(&self) {
        // Only flush if we have a worker to process the sentinel
        // (avoid blocking forever if worker is already stopped)
        let Some(worker) = self.worker.get().filter(|_| !self.shutdown.load(Ordering::Acquire)) else {
            return;
        };

        // Create a sentinel work item. Only the self-tests flush: a refusal
        // stops the kernel.
        let sentinel = Work::try_new(|| {}, "flush_sentinel").expect("test: flush sentinel");

        // Queue and wait for sentinel - all work before it will be complete
        if sentinel.try_set_pending() {
            let mut queue = self.queue.lock();
            queue.try_reserve(1).expect("test: flush sentinel queue room");
            crate::memory::kmem::push_back_reserved(&mut queue, Arc::clone(&sentinel));
            drop(queue);
            kthread_unpark(worker);
            sentinel.wait();
        }
    }

    /// Destroy this workqueue, stopping the worker thread.
    ///
    /// All pending work will be completed before destruction.
    pub fn destroy(&self) {
        self.flush();

        // Only the first call finds the queue open.
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(worker) = self.worker.get() {
            // Wake worker so it sees shutdown flag and exits
            kthread_unpark(worker);
            // Signal stop
            let _ = kthread_stop(worker);
            // Wait for worker thread to actually exit
            let _ = kthread_join(worker);
        }
    }

    /// The worker thread, which the first work starts. None when it cannot be made,
    /// while another caller starts it, and once the queue is destroyed.
    #[allow(dead_code)] // Called by Workqueue::queue() which is part of the workqueue API
    fn ensure_worker(self: &Arc<Self>) -> Option<&KthreadHandle> {
        if self.shutdown.load(Ordering::Acquire) {
            return None;
        }
        let started = self.worker.try_start(|| {
            let wq = Arc::clone(self);
            let started = service(move || worker_thread_fn(wq), self.name)?;
            log::info!("KWORKER_SPAWN: {} started", self.name);
            Ok::<_, KthreadError>(started)
        });
        match started? {
            Ok(worker) => Some(worker),
            Err(e) => {
                log::error!("workqueue({}): failed to create worker: {:?}", self.name, e);
                None
            }
        }
    }
}

impl Drop for Workqueue {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Worker thread main function.
#[allow(dead_code)] // Called by Workqueue::ensure_worker() which is part of the workqueue API
fn worker_thread_fn(wq: Arc<Workqueue>) {
    // Enable interrupts for preemption
    unsafe {
        arch_enable_interrupts();
    }

    // NOTE: No logging here - log statements in kernel threads can cause deadlocks
    // when timer interrupts fire while holding the logger lock. The KWORKER_SPAWN
    // marker in create_workqueue_worker() is sufficient for boot stage verification.

    while !wq.shutdown.load(Ordering::Acquire) && !kthread_should_stop() {
        // Try to get work from queue
        let work = wq.queue.lock().pop_front();

        match work {
            Some(work) => {
                // Execute work without logging (avoid deadlock on timer interrupt)
                work.execute();
            }
            None => {
                // No work was queued when we looked, but a queue() or flush()
                // may push and unpark before this thread publishes its park
                // intent; that unpark finds it running and does nothing. Park
                // only if the queue is still empty after the intent is
                // published, so work queued at any point is either seen here
                // or wakes the park.
                kthread_park_if(|| {
                    wq.queue.lock().is_empty() && !wq.shutdown.load(Ordering::Acquire)
                });
            }
        }
    }

    // NOTE: No logging on exit path either - same deadlock risk
}

// =============================================================================
// System Workqueue (Global Default)
// =============================================================================

/// Global system workqueue for general use.
static SYSTEM_WQ: Mutex<Option<Arc<Workqueue>>> = Mutex::new(None);

/// Initialize the workqueue subsystem.
///
/// Creates the system workqueue. Must be called during boot after kthread
/// infrastructure is ready.
pub fn init_workqueue() {
    let wq = Workqueue::new("kworker/0", WorkqueueFlags::default());
    *SYSTEM_WQ.lock() = Some(wq);
    log::info!("WORKQUEUE_INIT: workqueue system initialized");
}

/// Schedule work on the system workqueue.
///
/// Returns true if work was queued, and false if it was not (`Workqueue::queue`).
#[allow(dead_code)] // Part of public workqueue API surface
pub fn schedule_work(work: Arc<Work>) -> bool {
    if let Some(ref wq) = *SYSTEM_WQ.lock() {
        wq.queue(work)
    } else {
        log::error!("schedule_work: system workqueue not initialized");
        false
    }
}

/// Flush the system workqueue, waiting for all pending work to complete.
#[allow(dead_code)] // Part of public workqueue API surface
pub fn flush_system_workqueue() {
    if let Some(ref wq) = *SYSTEM_WQ.lock() {
        wq.flush();
    }
}
