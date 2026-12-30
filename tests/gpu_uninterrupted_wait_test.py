#!/usr/bin/env python3
"""A GPU wait that no caught signal ends sleeps through one; it does not spin (DEV-141).

The review of 9593f4c20 (PR #3433): `window_targets::wait_freed` waits with
`wait_for(None, false, ..)`, so a caught signal does not end it. But each pass of
`wait_for_traced` sleeps through `wait_event`, whose prepared wait
(`syscall::blocking_io::wait_prepared`) returns at once, before it releases the
system call's preemption level, whenever a caught signal is pending. The loop
then polls again and sleeps again: it spins with preemption held. On a single
CPU, `kgpu` never runs to send a queued unref or reset the device, so the wait
cannot end. `compose.rs`'s wait after an interrupted composite is the same shape.

This test compiles the production wait (`wait_for`, `wait_for_traced`,
`wait_event` and its prepared publication from kernel/src/gpu/mod.rs, and the
prepared sleep from kernel/src/syscall/blocking_io.rs) for ARM64 (x86_64-only
lines stripped) against a one-CPU model: the system call holds one preemption
level, and `kgpu`, which answers the device and wakes the waiter, runs only
when the waiter releases it and gives up the CPU. Cases:
  - a caught signal pending through a non-interruptible wait: it must return
    once `kgpu` answers, and must not spin;
  - a kill arriving while it sleeps on a device that never answers ends it;
  - an interruptible wait still ends at once on a caught signal, and goes on after a stop.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    """The item that starts at `marker`, through its closing brace."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


def arm64(source):
    """The ARM64 build of `source`: x86_64-only items go, the others stay."""
    return (source.replace('#[cfg(target_arch = "x86_64")]', "#[cfg(any())]")
                  .replace('#[cfg(not(target_arch = "x86_64"))]', "#[cfg(all())]"))


gpu_rs = (ROOT / "kernel/src/gpu/mod.rs").read_text()
blocking_rs = (ROOT / "kernel/src/syscall/blocking_io.rs").read_text()

gpu_items = [block(gpu_rs, "enum Stop {"), block(gpu_rs, "fn wait_for<T>("), block(gpu_rs, "fn wait_for_traced<T>(")]
gpu_items += [block(gpu_rs, "fn " + name + "(") for name in
              ["wait_event", "wait_event_killable", "wait_event_prepared", "publish_event_wait"]
              if "fn " + name + "(" in gpu_rs]
blocking_items = [block(blocking_rs, "fn " + name + "(") for name in
                  ["wait_prepared", "wait_prepared_killable"]
                  if "fn " + name + "(" in blocking_rs]

harness = r'''
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unexpected_cfgs, unused_parens, unreachable_code)]
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// The one CPU's state.
static PREEMPT_HELD: AtomicBool = AtomicBool::new(true);
static BLOCKED: AtomicBool = AtomicBool::new(false);
static CAUGHT: AtomicBool = AtomicBool::new(false);
static KILLED: AtomicBool = AtomicBool::new(false);
/// A job-control stop reaches the waiter after it looked at its signals and before it sleeps.
static STOP_ON_PASS: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);
/// The device's answer, which only `kgpu` takes.
static ANSWERED: AtomicBool = AtomicBool::new(false);
/// The device never answers (a wedged device).
static SILENT: AtomicBool = AtomicBool::new(false);
/// A kill arrives the first time the waiter gives up the CPU.
static KILL_ON_SLEEP: AtomicBool = AtomicBool::new(false);
static KGPU_RAN: AtomicUsize = AtomicUsize::new(0);
static PASSES: AtomicUsize = AtomicUsize::new(0);
static CLOCK: AtomicU64 = AtomicU64::new(0);
const SPIN_LIMIT: usize = 100_000;

fn reset() {
    PREEMPT_HELD.store(true, Ordering::SeqCst);
    for flag in [&BLOCKED, &CAUGHT, &KILLED, &ANSWERED, &SILENT, &KILL_ON_SLEEP, &STOP_ON_PASS, &STOPPED] {
        flag.store(false, Ordering::SeqCst);
    }
    KGPU_RAN.store(0, Ordering::SeqCst);
    PASSES.store(0, Ordering::SeqCst);
}

/// The waiter gives up the CPU. With the system call's level still held it cannot switch, and
/// nothing else runs; released, `kgpu` runs: it answers the device and wakes the waiter.
fn give_up_cpu() {
    if PREEMPT_HELD.load(Ordering::SeqCst) {
        return;
    }
    KGPU_RAN.fetch_add(1, Ordering::SeqCst);
    if KILL_ON_SLEEP.swap(false, Ordering::SeqCst) {
        KILLED.store(true, Ordering::SeqCst);
    } else if !SILENT.load(Ordering::SeqCst) {
        ANSWERED.store(true, Ordering::SeqCst);
    }
    EVENTS.fetch_add(1, Ordering::SeqCst);
    BLOCKED.store(false, Ordering::SeqCst);
}
fn arch_halt_while_blocked() { give_up_cpu(); }

mod task {
    pub mod park {
        use std::sync::atomic::Ordering;
        pub struct Braked;
        /// A system call's waiter already holds its braked level.
        pub fn braked_for_prepared_wait() -> Option<Braked> { None }
        pub fn release_for_sleep() -> bool { crate::PREEMPT_HELD.swap(false, Ordering::SeqCst) }
        pub fn retake_after_sleep(released: bool) {
            if released { crate::PREEMPT_HELD.store(true, Ordering::SeqCst); }
        }
        /// A system call: one braked level at baseline.
        pub fn sleepable_braked() -> bool { true }
    }
    pub mod thread {
        #[derive(PartialEq)]
        pub enum ThreadState { Ready, BlockedOnIO }
    }
    pub mod scheduler {
        use std::sync::atomic::Ordering;
        use super::thread::ThreadState;
        pub struct Thread { pub state: ThreadState }
        pub struct Sched { t: Thread }
        impl Sched {
            pub fn current_thread_mut(&mut self) -> Option<&mut Thread> { Some(&mut self.t) }
            /// As production: a thread a SIGKILL is pending for is not published blocked.
            pub fn block_current_for_io_with_timeout(&mut self, _wake: Option<u64>) -> bool {
                if crate::KILLED.load(Ordering::SeqCst) { return false; }
                crate::BLOCKED.store(true, Ordering::SeqCst);
                if crate::STOP_ON_PASS.swap(false, Ordering::SeqCst) { crate::STOPPED.store(true, Ordering::SeqCst); }
                true
            }
        }
        fn sched() -> Sched {
            let blocked = crate::BLOCKED.load(Ordering::SeqCst);
            Sched { t: Thread { state: if blocked { ThreadState::BlockedOnIO } else { ThreadState::Ready } } }
        }
        pub fn with_scheduler<R>(f: impl FnOnce(&mut Sched) -> R) -> Option<R> { Some(f(&mut sched())) }
        pub fn with_current<R>(f: impl FnOnce(&mut Sched) -> R) -> Option<R> { Some(f(&mut sched())) }
        pub fn current_thread_id() -> Option<u64> { Some(1) }
        pub fn yield_current() { crate::give_up_cpu(); }
    }
    pub mod waitqueue {
        pub use crate::{PrepareOutcome, WaitQueue};
        /// As production `sleep_while_blocked`: release the level, switch away while blocked,
        /// take the level back.
        pub fn schedule_current_wait() {
            let released = super::park::release_for_sleep();
            while crate::BLOCKED.load(std::sync::atomic::Ordering::SeqCst) {
                crate::give_up_cpu();
            }
            super::park::retake_after_sleep(released);
        }
    }
}
mod memory { pub mod oom { pub fn before_another_look(error: i32) -> Result<(), i32> { Err(error) } } }
mod time { pub mod wakeup { pub fn arm(_at: u64) -> bool { true } } }
mod syscall {
    use std::sync::atomic::Ordering;
    pub mod errno {
        pub const ESRCH: i32 = 3;
        pub const EINTR: i32 = 4;
        pub const ENOMEM: i32 = 12;
        pub const RESTART_CALL: i32 = 9999;
    }
    pub fn fatal_signal_pending() -> bool { crate::KILLED.load(Ordering::SeqCst) }
    pub fn check_signals_for_wait() -> Option<i32> {
        // As production: a stop is held here until SIGCONT, and does not end the wait.
        crate::STOPPED.store(false, Ordering::SeqCst);
        (crate::KILLED.load(Ordering::SeqCst) || crate::CAUGHT.load(Ordering::SeqCst)).then_some(errno::EINTR)
    }
    pub fn check_signals_for_restartable_wait() -> Option<i32> {
        if crate::KILLED.load(Ordering::SeqCst) { return Some(errno::EINTR); }
        (crate::CAUGHT.load(Ordering::SeqCst) || crate::STOPPED.load(Ordering::SeqCst)).then_some(errno::RESTART_CALL)
    }
    pub mod blocking_io {
        use super::errno;
        use crate::task::thread::ThreadState;
        use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
        @@BLOCKING@@
    }
}

pub enum PrepareOutcome { Mismatch, PublishFailed, OutOfMemory, Queued }
pub struct WaitQueue;
impl WaitQueue {
    pub fn add_waiter(&self, _tid: u64) -> bool { true }
    pub fn leave(&self) {}
    pub fn leave_for(&self, _tid: u64) {}
    pub fn take_waiter(&self, _tid: u64) -> bool { true }
}
static WAITERS: WaitQueue = WaitQueue;
static EVENTS: AtomicU64 = AtomicU64::new(0);
static SENT: AtomicU64 = AtomicU64::new(0);
static REAPER: AtomicU64 = AtomicU64::new(0);
const SPIN_POLL_NS: u64 = 1_000_000;
const SPIN_POLL_PAUSE: u32 = 64;
const EXAMINE_NS: u64 = 250_000_000;
fn now_ns() -> u64 { CLOCK.fetch_add(1_000, Ordering::SeqCst) }
/// Called between the look at the signals and the sleep.
fn wake_reaper() {}
mod abi { pub mod backend { pub const VIRGL: u32 = 1; pub const SVGA3D_DX: u32 = 2; pub const GK208: u32 = 3; } }
mod dev { pub fn backend() -> u32 { super::abi::backend::VIRGL } }
pub struct Device;
impl Device { fn outstanding(&self) -> u32 { 0 } }
/// A VirGL core: its completions come from `kgpu`'s reap, not from the waiter's poll.
pub struct Core { backlog: Vec<()>, stalled: bool, dev: Option<Device> }
impl Core {
    fn poll_traced(&mut self) {}
}
fn with_core<R>(f: impl FnOnce(&mut Core) -> R) -> Option<R> {
    let passes = PASSES.fetch_add(1, Ordering::SeqCst) + 1;
    if passes > SPIN_LIMIT {
        panic!("the wait made {SPIN_LIMIT} passes holding the system call's preemption level; kgpu ran {} times",
            KGPU_RAN.load(Ordering::SeqCst));
    }
    Some(f(&mut Core { backlog: Vec::new(), stalled: false, dev: None }))
}

@@GPU@@

#[test]
fn a_caught_signal_does_not_spin_a_non_interruptible_wait() {
    reset();
    CAUGHT.store(true, Ordering::SeqCst);
    let ended = wait_for(None, false, |_| ANSWERED.load(Ordering::SeqCst).then_some(()));
    assert!(ended.is_ok(), "the wait ended without the device's answer");
    assert!(KGPU_RAN.load(Ordering::SeqCst) > 0, "kgpu never ran");
    assert!(PREEMPT_HELD.load(Ordering::SeqCst), "the wait returned without its preemption level");
    assert!(CAUGHT.load(Ordering::SeqCst), "the caught signal is left for the system call's return");
}

#[test]
fn a_kill_ends_a_non_interruptible_wait() {
    reset();
    SILENT.store(true, Ordering::SeqCst);
    KILL_ON_SLEEP.store(true, Ordering::SeqCst);
    // As `wait_freed`: the answer, else a kill.
    let ended = wait_for(None, false, |_| {
        if ANSWERED.load(Ordering::SeqCst) { Some(Ok(())) }
        else if crate::syscall::fatal_signal_pending() { Some(Err(4)) }
        else { None }
    });
    assert!(matches!(ended, Ok(Err(4))), "a kill did not end the wait");
}

#[test]
fn an_interruptible_wait_still_ends_on_a_caught_signal() {
    reset();
    CAUGHT.store(true, Ordering::SeqCst);
    let ended = wait_for(None, true, |_| ANSWERED.load(Ordering::SeqCst).then_some(()));
    assert!(matches!(ended, Err(Stop::Interrupted)), "an interruptible wait did not end on a caught signal");
}

/// SIGSTOP and SIGCONT are no signal that a handler takes: the wait goes on after them (#4601).
#[test]
fn a_stop_does_not_end_an_interruptible_wait() {
    reset();
    STOP_ON_PASS.store(true, Ordering::SeqCst);
    let ended = wait_for(None, true, |_| ANSWERED.load(Ordering::SeqCst).then_some(()));
    assert!(ended.is_ok(), "a stop ended the wait as a caught signal does");
}
'''

harness = (harness.replace("@@GPU@@", arm64("\n\n".join(gpu_items)))
           .replace("@@BLOCKING@@", arm64("\n\n".join("pub " + item for item in blocking_items))))

with tempfile.TemporaryDirectory(prefix="breenix-gpu-wait-") as tmp:
    test = Path(tmp) / "gpu_wait.rs"
    test.write_text(harness)
    binary = Path(tmp) / "gpu_wait"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
