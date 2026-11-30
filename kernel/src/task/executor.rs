use super::{Task, TaskId};
use alloc::{collections::BTreeMap, sync::Arc, task::Wake};
use core::task::{Context, Poll, Waker};
use crossbeam_queue::ArrayQueue;
use crate::input::host::diagnostics::{Count, PROGRESS};
#[cfg(target_arch = "x86_64")]
use x86_64::instructions::interrupts;

/// The kthread running the x86 console executor, set once by `run`. Its
/// wakers unpark it.
#[cfg(target_arch = "x86_64")]
static PARKING_EXECUTOR: spin::Once<super::kthread::KthreadHandle> = spin::Once::new();
#[cfg(target_arch = "x86_64")]
static INPUT_TASK_QUEUE: spin::Once<Arc<ArrayQueue<TaskId>>> = spin::Once::new();

/// Failure-only reads of the real queue and park flag; no lock or allocation.
#[cfg(target_arch = "x86_64")]
pub(crate) fn input_snapshot() -> (u64, usize, Option<bool>) {
    let handle = PARKING_EXECUTOR.get();
    (handle.map_or(0, |h| h.tid()),
        INPUT_TASK_QUEUE.get().map_or(usize::MAX, |q| q.len()),
        handle.map(|h| h.is_parked()))
}

#[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
pub struct Executor {
    tasks: BTreeMap<TaskId, Task>,
    task_queue: Arc<ArrayQueue<TaskId>>,
    waker_cache: BTreeMap<TaskId, Waker>,
}

impl Executor {
    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    pub fn new() -> Self {
        Executor {
            tasks: BTreeMap::new(),
            // Built at boot for the console kthread: a refusal stops the boot (plan 7.4).
            task_queue: Arc::try_new(ArrayQueue::new(100)).expect("boot: executor queue"),
            waker_cache: BTreeMap::new(),
        }
    }

    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    pub fn spawn(&mut self, task: Task) {
        let task_id = task.id;
        if self.tasks.insert(task.id, task).is_some() {
            panic!("task with same ID already in tasks");
        }
        self.task_queue.push(task_id).expect("queue full");
    }

    /// Poll every currently-queued task once.
    ///
    /// Private (#673 review, mi2): the priming caller this doc used to
    /// describe -- x86 production init driving one pass manually before
    /// handing off to `run()` -- was replaced by B1's dedicated console
    /// kthread, which owns its own `Executor` and only ever calls `run()`.
    /// Nothing outside this impl calls this method anymore; `run()`'s own
    /// loop below is the only caller.
    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    fn run_ready_tasks(&mut self) {
        // destructure `self` to avoid borrow checker errors
        let Self {
            tasks,
            task_queue,
            waker_cache,
        } = self;

        while let Some(task_id) = task_queue.pop() {
            let task = match tasks.get_mut(&task_id) {
                Some(task) => task,
                None => continue, // task no longer exists
            };
            let waker = waker_cache
                .entry(task_id)
                .or_insert_with(|| TaskWaker::new(task_id, task_queue.clone()));
            let mut context = Context::from_waker(waker);
            PROGRESS.note(Count::TaskPoll);
            let result = task.poll(&mut context);
            PROGRESS.note(Count::TaskReturn);
            match result {
                Poll::Ready(()) => {
                    // task done -> remove it and its cached waker
                    tasks.remove(&task_id);
                    waker_cache.remove(&task_id);
                }
                Poll::Pending => {}
            }
        }
    }

    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    #[cfg(target_arch = "x86_64")]
    fn sleep_if_idle(&self) {
        // #1055: an executor with its own kthread parks Blocked, so the
        // scheduler does not dispatch it again until a waker unparks it.
        // Halting while Running kept it on the run queue, and each time it
        // was picked it kept the CPU until the next reschedule request or the
        // end of its 50 ms slice. A woken disk waiter queued behind it waited
        // that long, which on x86 stretched the files-io sync cases past their
        // 10 s deadline. The boot thread that drives the executor on the
        // non-production profiles is the idle thread and must not block, so
        // it keeps the halt below.
        if PARKING_EXECUTOR.get().is_some() {
            super::kthread::kthread_park_if(|| self.task_queue.is_empty());
            return;
        }
        interrupts::disable();
        if self.task_queue.is_empty() {
            // #673 review, mi3: enable_and_hlt() atomically re-enables and
            // halts, closing the tiny window a separate enable()+hlt() left
            // open (a wake landing in between costs up to one timer tick of
            // latency here, bounded but needless). idle_loop()
            // (interrupts/context_switch.rs) already gets this right; this
            // loop is the shipped x86 production console's own servicing
            // loop as of #673 (B1), so it is worth the same care.
            //
            // #772: this loop parks on a raw `enable_and_hlt` rather than on
            // `crate::arch_halt_with_interrupts`, so the park count the
            // revisit oracle reads is bumped here by hand -- the same call,
            // in the same position immediately before the halt, that the
            // shared primitive makes. `per_cpu::note_wait_loop_park` states
            // what that call costs.
            crate::per_cpu::note_wait_loop_park();
            interrupts::enable_and_hlt();
        } else {
            interrupts::enable();
        }
    }

    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    #[cfg(target_arch = "aarch64")]
    fn sleep_if_idle(&self) {
        if self.task_queue.is_empty() {
            // WFI (Wait For Interrupt) - ARM64 equivalent of x86 HLT
            // This puts the CPU in low-power mode until an interrupt occurs
            //
            // #772: same hand-placed park bump as the x86 arm above, so the
            // two arches do not drift.
            crate::per_cpu::note_wait_loop_park();
            unsafe {
                core::arch::asm!("wfi", options(nomem, nostack));
            }
        }
    }

    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn sleep_if_idle(&self) {
        if self.task_queue.is_empty() {
            core::hint::spin_loop();
        }
    }

    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    pub fn run(&mut self) -> ! {
        #[cfg(target_arch = "x86_64")]
        INPUT_TASK_QUEUE.call_once(|| self.task_queue.clone());
        #[cfg(target_arch = "x86_64")]
        if let Some(handle) = super::kthread::current_kthread() {
            PARKING_EXECUTOR.call_once(|| handle);
        }
        loop {
            self.run_ready_tasks();
            self.sleep_if_idle();
        }
    }
}

#[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
struct TaskWaker {
    task_id: TaskId,
    task_queue: Arc<ArrayQueue<TaskId>>,
}

impl TaskWaker {
    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    fn new(task_id: TaskId, task_queue: Arc<ArrayQueue<TaskId>>) -> Waker {
        // Once per task, at its first poll; the executor's tasks are spawned at
        // boot, so a refusal stops the boot (plan 7.4).
        Waker::from(Arc::try_new(TaskWaker {
            task_id,
            task_queue,
        }).expect("boot: task waker"))
    }

    #[allow(dead_code)] // Used in kernel_main_continue (conditionally compiled)
    fn wake_task(&self) {
        self.task_queue.push(self.task_id).expect("task_queue full");
        PROGRESS.note(Count::Enqueue);
        // Publish the task before unparking: a park that has already checked
        // the queue is woken, and one that has not yet checked sees the task.
        #[cfg(target_arch = "x86_64")]
        if let Some(handle) = PARKING_EXECUTOR.get() {
            PROGRESS.note(Count::Unpark);
            super::kthread::kthread_unpark(handle);
            PROGRESS.note(Count::UnparkReturn);
        }
    }
}

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_task();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.wake_task();
    }
}
