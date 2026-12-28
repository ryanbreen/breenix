"""A restore request ends the render thread's wait at once, not at its next look."""
from pathlib import Path
import re
import unittest
from suite_collection_test import run_rust
ROOT = Path(__file__).resolve().parents[1]


def function(source, name):
    start = re.search(rf'(?m)^(?:pub(?:\(super\))? )?fn {name}\(', source).start()
    return source[start:source.index('\n}\n', start) + 3]


class RestoreWake(unittest.TestCase):
    def test_restore_request_ends_the_wait(self):
        # The production queue, wait, and console functions, with a scheduler of one thread:
        # `sleep` runs once, asks for a restore, and drains the wake inbox.
        console = (ROOT / 'kernel/src/gpu/console.rs').read_text()
        task = ROOT / 'kernel/src/task'
        functions = '\n'.join(function(console, name)
                              for name in ('request_restore', 'wake_render_thread', 'wait_for_work'))
        run_rust(self, (r'''
#![allow(dead_code)] // The production files hold more than this wait uses.
extern crate alloc;
/// The one lock the queue takes from the `spin` crate.
mod spin {
    pub struct Mutex<T>(std::sync::Mutex<T>);
    pub type MutexGuard<'a, T> = std::sync::MutexGuard<'a, T>;
    impl<T> Mutex<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> MutexGuard<'_, T> { self.0.lock().unwrap() }
        pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> { self.0.try_lock().ok() }
    }
}
mod event_queue {
@EVENT_QUEUE@}
mod park_core {
@PARK_CORE@}
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU32, Ordering};
use park_core::{Arrival, ParkContext, ParkHooks, SignalEnd, WaitMode, WaitWord};
static WORD: WaitWord = WaitWord::new();
static NOW: AtomicU64 = AtomicU64::new(1);
static BLOCKED: AtomicBool = AtomicBool::new(false);
static INBOX: AtomicBool = AtomicBool::new(false);
static SLEEPS: AtomicU32 = AtomicU32::new(0);
struct One;
impl event_queue::Hooks for One {
    type Irq = ();
    fn mask_irqs(&self) {}
    fn restore_irqs(&self, _: ()) {}
    fn current_tid(&self) -> Option<u64> { Some(7) }
    fn publish_blocked(&self, tid: u64, deadline: Option<u64>, _: usize) -> bool { self.republish(tid, deadline, || false) }
    fn end_wait(&self, _: u64) { BLOCKED.store(false, Ordering::SeqCst); }
    fn wake_task(&self, _: u64) { panic!("a restore request may hold the core's lock"); }
    fn wake_from_interrupt(&self, _: u64) { WORD.arrive_current(Arrival::Woken); INBOX.store(true, Ordering::SeqCst); }
}
impl ParkHooks for One {
    fn context(&self) -> ParkContext { ParkContext::Sleepable }
    fn receipt(&self, _: ParkContext, _: u64) {}
    fn word(&self) -> Option<&WaitWord> { Some(&WORD) }
    fn depth(&self) -> u32 { 0 }
    fn baseline(&self) -> u32 { 0 }
    fn set_baseline(&self, _: u32) {}
    fn raise(&self) {}
    fn lower(&self) {}
    fn irqs_enabled(&self) -> bool { true }
    fn set_irqs(&self, _: bool) {}
    fn now_ns(&self) -> u64 { now_ns() }
    fn pending_signal(&self, _: WaitMode) -> Option<SignalEnd> { None }
    fn republish(&self, _: u64, _: Option<u64>, ended: impl Fn() -> bool) -> bool {
        let blocked = !ended();
        BLOCKED.store(blocked, Ordering::SeqCst);
        blocked
    }
    fn sleep(&self) {
        if SLEEPS.fetch_add(1, Ordering::SeqCst) == 0 {
            request_restore(3);
        } else {
            // Nothing else is coming, so only the deadline ends this sleep.
            NOW.fetch_add(DRAW_INTERVAL_NS, Ordering::SeqCst);
            WORD.arrive_current(Arrival::Timeout);
            INBOX.store(true, Ordering::SeqCst);
        }
        assert!(INBOX.swap(false, Ordering::SeqCst), "the restore request woke nobody");
        BLOCKED.store(false, Ordering::SeqCst);
    }
}
struct WaitQueue(event_queue::EventQueue);
impl WaitQueue {
    fn notify_all_deferred(&self) { self.0.wake_all_deferred(&One); }
}
mod task {
    pub mod park {
        pub use crate::park_core::WaitMode;
        use crate::park_core::{ParkError, WaitEnd};
        pub fn wait(queue: &crate::WaitQueue, done: impl FnMut() -> bool, deadline: Option<u64>, mode: WaitMode,
        ) -> Result<WaitEnd, ParkError> { crate::park_core::wait(&crate::One, 0, &queue.0, done, deadline, mode) }
    }
}
static WORK: WaitQueue = WaitQueue(event_queue::EventQueue::new());
static RESTORE: AtomicBool = AtomicBool::new(false);
static RESTORE_SEQ: AtomicU64 = AtomicU64::new(0);
static HANDOFF: AtomicBool = AtomicBool::new(true);
static NEXT_DRAW: AtomicU64 = AtomicU64::new(DRAW_INTERVAL_NS);
static NEXT_RESTORE: AtomicU64 = AtomicU64::new(0);
const DRAW_INTERVAL_NS: u64 = 250_000_000;
fn now_ns() -> u64 { NOW.load(Ordering::SeqCst) }
@FUNCTIONS@
#[test]
fn a_restore_request_ends_the_wait() {
    assert!(wait_for_work());
    assert_eq!(SLEEPS.load(Ordering::SeqCst), 1, "the render thread slept again with a restore pending");
    assert_eq!(now_ns(), 1);
}
''').replace('@EVENT_QUEUE@', (task / 'event_queue.rs').read_text().replace('use spin::', 'use crate::spin::'))
            .replace('@PARK_CORE@', (task / 'park_core.rs').read_text())
            .replace('@FUNCTIONS@', functions.replace('target_arch = "aarch64"', 'all()').replace('pub(super) ', '')))


if __name__ == '__main__':
    unittest.main()
