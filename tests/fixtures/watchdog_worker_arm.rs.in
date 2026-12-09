// Exercise the production watchdog policy at the scheduler and VFS seams.
extern crate alloc;
extern crate self as spin;

#[allow(dead_code)]
#[path = "@ROOT@/kernel/src/task/event_queue.rs"]
mod event_queue;
#[allow(dead_code)]
#[path = "@ROOT@/kernel/src/task/park_core.rs"]
mod park_core;
#[allow(dead_code)]
#[path = "@ROOT@/kernel/src/drivers/watchdog_round.rs"]
mod policy;

pub type MutexGuard<'a, T> = std::sync::MutexGuard<'a, T>;
pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
    pub fn lock(&self) -> MutexGuard<'_, T> { self.0.lock().unwrap() }
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> { self.0.try_lock().ok() }
}

use std::cell::Cell;
thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static BASELINE: Cell<u32> = const { Cell::new(0) };
    static BLOCKED: Cell<bool> = const { Cell::new(false) };
    static SWITCHES: Cell<u32> = const { Cell::new(0) };
}

pub mod per_cpu_aarch64 {
    pub fn preempt_disable() { super::DEPTH.with(|v| v.set(v.get() + 1)); }
    pub fn preempt_enable() { super::DEPTH.with(|v| v.set(v.get() - 1)); }
}
pub mod time { pub fn get_monotonic_time_ns() -> (u64, u64) { (0, 0) } }
pub mod task {
    pub mod park {
        pub struct Braked;
        impl Braked {
            pub fn new() -> Self {
                crate::per_cpu_aarch64::preempt_disable();
                crate::BASELINE.with(|base| base.set(base.get() + 1));
                Self
            }
        }
        impl Drop for Braked {
            fn drop(&mut self) {
                crate::BASELINE.with(|base| base.set(base.get() - 1));
                crate::per_cpu_aarch64::preempt_enable();
            }
        }
    }
    pub mod thread { pub enum ThreadState { BlockedOnTimer, Ready } }
    pub mod scheduler {
        use super::thread::ThreadState;
        pub struct Scheduler;
        impl Scheduler {
            pub fn block_current_for_timer(&mut self, until: u64) {
                assert_eq!(until, 20_000_000_000);
                crate::BLOCKED.set(true);
            }
        }
        pub fn current_thread_id() -> Option<u64> { Some(1) }
        pub fn with_current(f: impl FnOnce(&mut Scheduler)) { f(&mut Scheduler); }
        pub fn yield_current() {}
        pub fn check_and_clear_need_resched() -> bool { true }
        pub fn schedule() {
            crate::SWITCHES.set(crate::SWITCHES.get() + 1);
            crate::BLOCKED.set(false);
        }
        pub fn thread_state(_: u64) -> Option<ThreadState> {
            Some(if crate::BLOCKED.get() { ThreadState::BlockedOnTimer } else { ThreadState::Ready })
        }
    }
}
pub fn arch_halt_with_interrupts() { task::scheduler::schedule(); }
pub mod fs { pub mod vfs {
    pub struct Fs;
    pub fn root_filesystem() -> Result<Fs, &'static str> { Ok(Fs) }
    impl Fs {
        pub fn check_live(&self) -> Result<(), &'static str> {
            use crate::park_core::{classify, ContextInputs, ParkContext};
            let context = ContextInputs {
                dispatching: true,
                has_thread: true,
                depth: crate::DEPTH.get(),
                baseline: crate::BASELINE.get(),
                ..ContextInputs::default()
            };
            assert_eq!(classify(context), ParkContext::Sleepable, "watchdog I/O admission");
            Ok(())
        }
    }
} }

fn main() {
    policy::wait(20_000).unwrap();
    assert_eq!(SWITCHES.get(), 1);
    policy::health().unwrap();
    assert_eq!((DEPTH.get(), BASELINE.get()), (0, 0));
}
