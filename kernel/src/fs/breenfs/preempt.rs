//! Cooperative CPU boundaries for the commit path (E24 ledger 488).
//!
//! Call only outside spin guards and device request ownership. Sleeping mount
//! exclusion may remain held: contenders park. Keep the single entry brake
//! for the drivers, releasing it only while the scheduler saves this thread.

#[inline]
pub(super) fn preemption_point() {
    #[cfg(test)]
    context::point();
    #[cfg(any(target_os = "none", target_os = "breenix", test))]
    if context::resched_wanted() && context::can_yield() {
        context::preemption_release();
        context::schedule();
        context::preemption_hold();
    }
}

#[cfg(all(any(target_os = "none", target_os = "breenix"), not(test)))]
mod context {
    #[cfg(target_arch = "x86_64")]
    use crate::per_cpu as cpu;
    #[cfg(target_arch = "aarch64")]
    use crate::per_cpu_aarch64 as cpu;

    pub fn can_yield() -> bool {
        // A braked context that may park (a syscall, or a `park::Braked`
        // worker such as the commit worker) releases its brake here so the
        // scheduler can run. Nested brakes, interrupt context and the boot
        // continuation (idle) may not park (`task::park::context`). Foreground
        // x86 syscalls mask IRQs and keep their CPU here.
        crate::arch_interrupts_enabled() && crate::task::park::sleepable_braked()
    }
    pub fn resched_wanted() -> bool { cpu::resched_wanted() }
    pub fn preemption_release() { cpu::preemption_release(); }
    pub fn preemption_hold() { cpu::preemption_hold(); }
    pub fn schedule() {
        #[cfg(target_arch = "aarch64")]
        crate::arch_impl::aarch64::context_switch::schedule_from_kernel();
        #[cfg(target_arch = "x86_64")]
        // SAFETY: this is the existing reschedule gate used by blocking I/O.
        // It saves/restores the running continuation. scheduler::schedule on
        // x86 alone updates bookkeeping without switching the thread.
        unsafe {
            core::arch::asm!("int {vector}", vector = const crate::interrupts::RESCHEDULE_VECTOR);
        }
    }
}

// Model just the CPU context; the point and its callers are production code.
#[cfg(test)]
pub mod context {
    extern crate std;
    use core::cell::{Cell, RefCell};
    use alloc::boxed::Box;
    std::thread_local! {
        static COUNT: Cell<u32> = const { Cell::new(0) };
        static NEED: Cell<bool> = const { Cell::new(false) };
        static YIELDS: Cell<u32> = const { Cell::new(0) };
        static POINTS: Cell<u32> = const { Cell::new(0) };
        static FIRST_YIELD: Cell<u32> = const { Cell::new(0) };
    }
    // Test-only scheduler/ownership observations for E24 coordinator 597(x11a).
    // Taking the callback out prevents observer reads from recursively observing.
    // Touch: touch() has read the open generation and not yet recorded its
    // stamp (x11c M4). FrontDeclined: a create's front step handed the
    // operation to the tree path. Peek: peek() has read the frozen sample and
    // not yet the slots.
    #[derive(Clone, Copy)]
    pub enum Event {
        Acquire(usize), Release(usize), Access(usize), Point, Yield, Touch, MappingsStaged,
        CommitWait { signal: usize, epoch: u64 },
        Phase { op: &'static str, phase: &'static str, begin: bool },
        MountAttempt(usize), GenerationPin, DeferredSealed, BeforeOpenPin, ReadDirectoryCookie,
        CheckpointDataCopy(usize), FrontDeclined, Peek,
    }
    type Observer = Box<dyn FnMut(Event)>;
    std::thread_local! {
        static OBSERVER: RefCell<Option<Observer>> = const { RefCell::new(None) };
        static SKIP_HOT: Cell<bool> = const { Cell::new(false) };
    }
    /// An observer on this thread that has no use for the per-access and
    /// per-point events (`Access`, `Point`) skips their dispatch
    /// (tools/breenfs-sim times the code natively).
    pub fn skip_hot(skip: bool) { SKIP_HOT.with(|s| s.set(skip)); }
    pub fn observe(event: Event) {
        if matches!(event, Event::Access(_) | Event::Point) && SKIP_HOT.with(Cell::get) {
            return;
        }
        let callback = OBSERVER.with(|o| o.borrow_mut().take());
        if let Some(mut callback) = callback {
            callback(event);
            OBSERVER.with(|o| *o.borrow_mut() = Some(callback));
        }
    }
    pub fn observer(callback: Option<Observer>) { OBSERVER.with(|o| *o.borrow_mut() = callback); }
    pub fn request_reschedule() { NEED.with(|n| n.set(true)); }
    pub fn point() {
        POINTS.with(|n| n.set(n.get() + 1));
        observe(Event::Point);
    }
    pub fn first_yield() -> u32 { FIRST_YIELD.with(Cell::get) }
    pub fn can_yield() -> bool { COUNT.with(|n| n.get() == 1) }
    pub fn resched_wanted() -> bool { NEED.with(Cell::get) }
    pub fn preemption_release() { COUNT.with(|n| n.set(n.get() - 1)); }
    pub fn preemption_hold() { COUNT.with(|n| n.set(n.get() + 1)); }
    pub fn schedule() {
        assert_eq!(count(), 0, "scheduler entered with the I/O brake held");
        observe(Event::Yield);
        FIRST_YIELD.with(|first| if first.get() == 0 { first.set(POINTS.with(Cell::get)); });
        NEED.with(|n| n.set(false));
        YIELDS.with(|n| n.set(n.get() + 1));
    }
    pub fn count() -> u32 { COUNT.with(Cell::get) }
    pub fn yields() -> u32 { YIELDS.with(Cell::get) }
    pub fn request() {
        COUNT.with(|n| n.set(1));
        NEED.with(|n| n.set(true));
        YIELDS.with(|n| n.set(0));
        POINTS.with(|n| n.set(0));
        FIRST_YIELD.with(|n| n.set(0));
    }
}
