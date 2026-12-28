"""A kernel thread that parks does not miss a wake (#1988).

`kthread_park_if` and `kthread_unpark` are the kernel's own text. The atomics
under them are a model of an x86-64 CPU with a store buffer: a plain store
waits there, the CPU's own loads see it, another CPU does not until it drains,
and a locked instruction or a fence drains it (Intel SDM volume 3, 10.2). Every
place where the buffer can drain and where the waker can run is tried.
"""

import subprocess
import tempfile
import unittest
from pathlib import Path

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r"""
use std::cell::{Cell, RefCell};
use model::{fence, AtomicBool, Ordering};

mod model {
    use super::*;
    #[derive(Clone, Copy, PartialEq)]
    #[allow(dead_code)]
    pub enum Ordering { Acquire, Release, SeqCst }

    /// One flag in memory, with the store that waits in the parker's buffer.
    pub struct AtomicBool { memory: Cell<bool>, buffered: Cell<Option<bool>> }
    impl AtomicBool {
        pub fn new(value: bool) -> Self { Self { memory: Cell::new(value), buffered: Cell::new(None) } }
        pub fn drain(&self) {
            if let Some(value) = self.buffered.take() { self.memory.set(value); }
        }
        pub fn store(&self, value: bool, order: Ordering) {
            if WAKING.get() { return self.memory.set(value); }
            step();
            self.buffered.set(Some(value));
            if order == Ordering::SeqCst { self.drain(); }
        }
        pub fn load(&self, _: Ordering) -> bool {
            if WAKING.get() { return self.memory.get(); }
            step();
            self.buffered.get().unwrap_or(self.memory.get())
        }
    }
    pub fn fence(order: Ordering) {
        assert!(order == Ordering::SeqCst, "a weaker fence drains no store buffer");
        drain();
    }
}

pub struct Kthread { tid: u64, should_stop: AtomicBool, parked: AtomicBool }
#[derive(Clone)]
pub struct KthreadHandle { inner: std::rc::Rc<Kthread> }

thread_local! {
    static HANDLE: RefCell<Option<KthreadHandle>> = const { RefCell::new(None) };
    static WAKING: Cell<bool> = const { Cell::new(false) };
    static WOKEN: Cell<bool> = const { Cell::new(false) };
    static WORK: Cell<bool> = const { Cell::new(false) };
    static BLOCKED: Cell<bool> = const { Cell::new(false) };
    static LOST: Cell<bool> = const { Cell::new(false) };
    static SCRIPT: RefCell<(Vec<u8>, usize)> = const { RefCell::new((Vec::new(), 0)) };
}

fn current_kthread() -> Option<KthreadHandle> { HANDLE.with_borrow(|handle| handle.clone()) }
fn drain() { current_kthread().unwrap().inner.parked.drain(); }

/// The other CPU: it publishes work, then wakes the thread.
fn wake() {
    if WOKEN.replace(true) { return; }
    WAKING.set(true);
    WORK.set(true);
    kthread_unpark(&current_kthread().unwrap());
    WAKING.set(false);
}

/// What happens before the parker's next step: nothing, a drain, or a wake.
fn step() {
    let choice = SCRIPT.with_borrow_mut(|(script, at)| {
        if *at == script.len() { script.push(0); }
        *at += 1;
        script[*at - 1]
    });
    match choice { 0 => {}, 1 => drain(), _ => wake() }
}

fn without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() }
fn arch_halt() {
    if !BLOCKED.get() { return; }
    // It sleeps until it is woken, and the waker comes once.
    drain();
    wake();
    if BLOCKED.replace(false) {
        LOST.set(true);
        current_kthread().unwrap().inner.parked.store(false, Ordering::SeqCst);
        drain();
    }
}

mod scheduler {
    use super::*;
    pub struct Scheduler;
    impl Scheduler {
        pub fn block_current(&mut self) { BLOCKED.set(true); }
        #[allow(dead_code)]
        pub fn unblock(&mut self, _: u64) { BLOCKED.set(false); }
    }
    /// The scheduler's lock is taken with a locked instruction.
    pub fn with_current(f: impl FnOnce(&mut Scheduler)) { step(); drain(); f(&mut Scheduler); }
    #[allow(dead_code)]
    pub fn with_scheduler(f: impl FnOnce(&mut Scheduler)) { f(&mut Scheduler); }
    #[allow(dead_code)]
    pub fn unblock_thread(_: u64) -> bool { BLOCKED.set(false); true }
    pub fn yield_current() {}
    pub fn set_resched_wanted() {}
}

@PARK@

@UNPARK@

fn main() {
    let (mut runs, mut lost) = (0, 0);
    let mut script: Vec<u8> = Vec::new();
    loop {
        HANDLE.set(Some(KthreadHandle { inner: std::rc::Rc::new(Kthread {
            tid: 7, should_stop: AtomicBool::new(false), parked: AtomicBool::new(false),
        }) }));
        for flag in [&WAKING, &WOKEN, &WORK, &BLOCKED, &LOST] { flag.set(false); }
        SCRIPT.set((script, 0));
        kthread_park_if(|| { step(); !WORK.get() });
        runs += 1;
        lost += LOST.get() as u32;
        // The next script: count up in base three over the steps this one took.
        let taken;
        (script, taken) = SCRIPT.take();
        script.truncate(taken);
        while script.last() == Some(&2) { script.pop(); }
        match script.last_mut() { Some(last) => *last += 1, None => break }
    }
    assert!(runs > 100, "only {runs} orders were tried");
    assert_eq!(lost, 0, "the wake was lost in {lost} of {runs} orders");
}
"""


class ParkOrder(unittest.TestCase):
    def test_no_order_of_the_store_buffer_and_the_waker_loses_the_wake(self):
        source = (ROOT / "kernel/src/task/kthread.rs").read_text()
        program = HARNESS.replace("@PARK@", item(source, "pub fn kthread_park_if("))
        program = program.replace("@UNPARK@", item(source, "pub fn kthread_unpark("))
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "park.rs"
            path.write_text(program)
            subprocess.run(["rustc", "--edition=2021", "-O", "-o", folder + "/park", path], check=True)
            run = subprocess.run([folder + "/park"], capture_output=True, text=True)
        self.assertEqual(run.returncode, 0, run.stderr)


if __name__ == "__main__":
    unittest.main()
