"""Run the production canvas wait with a deterministic presentation wake."""

import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


HARNESS = r"""
#![allow(dead_code)] // The descriptor paths share the production wait module.
extern crate alloc;
extern crate self as spin;
pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
}
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

static PRESENTING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static WAITING: Cell<bool> = const { Cell::new(false) };
    static PARK_COUNT: Cell<Option<u32>> = const { Cell::new(None) };
}

fn arch_halt_while_blocked() {
    PARK_COUNT.with(|count| assert!(count.replace(Some(per_cpu::context_count())).is_none()));
    PRESENTING.store(false, Ordering::SeqCst);
    WAITING.with(|waiting| waiting.set(false));
}

mod per_cpu {
    thread_local! { static COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
    pub fn context_count() -> u32 { COUNT.get() }
    pub fn preemption_hold() { COUNT.set(COUNT.get() + 1); }
    pub fn preemption_release() { COUNT.set(COUNT.get().checked_sub(1).expect("preemption underflow")); }
}

mod task {
    pub mod park {
        pub fn sleepable_braked() -> bool { unreachable!() }
        fn depth() -> u32 { crate::per_cpu::context_count() }
        #[path = "@ROOT@/kernel/src/task/park_sleep_release.rs"]
        mod sleep_release;
        pub(crate) use sleep_release::{release_for_sleep, retake_after_sleep};
    }
    pub mod thread {
        #[derive(PartialEq)]
        pub enum ThreadState { Ready, BlockedOnIO }
    }
    pub mod scheduler {
        use super::thread::ThreadState;

        pub fn current_thread_id() -> Option<u64> { Some(26) }
        pub struct Thread { pub state: ThreadState }
        impl Thread {
            pub fn current_thread_mut(&mut self) -> Option<&mut Self> { Some(self) }
        }
        pub fn with_current<R>(f: impl FnOnce(&mut Thread) -> R) -> Option<R> {
            let state = if crate::WAITING.with(std::cell::Cell::get) {
                ThreadState::BlockedOnIO
            } else { ThreadState::Ready };
            Some(f(&mut Thread { state }))
        }
        pub fn yield_current() {}
    }
    pub mod waitqueue {
        use super::thread::ThreadState;

        #[derive(PartialEq)]
        #[allow(dead_code)]
        pub enum PrepareOutcome { Mismatch, PublishFailed, OutOfMemory, Queued }
        pub fn schedule_current_wait() { unreachable!() }
        pub struct WaitQueue;
        impl WaitQueue {
            pub fn begin_wait_if(
                &self, _: ThreadState, _: Option<u64>, condition: impl FnOnce() -> bool,
            ) -> PrepareOutcome {
                if !condition() { return PrepareOutcome::Mismatch; }
                crate::WAITING.with(|waiting| assert!(!waiting.replace(true)));
                PrepareOutcome::Queued
            }
            pub fn leave(&self) {}
            pub fn take_waiter(&self, tid: u64) { assert_eq!(tid, 26); }
            pub fn leave_for(&self, tid: u64) { assert_eq!(tid, 26); }
        }
    }
}

mod memory { pub mod oom { pub fn before_another_look(error: i32) -> Result<(), i32> { Err(error) } } }
mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) { (0, 0) }
}
mod ipc {
    pub mod pipe {
        use std::sync::Arc;
        use crate::task::waitqueue::WaitQueue;
        pub const PIPE_BUF: usize = 4096;
        pub struct PipeBuffer { pub write_waiters: Arc<WaitQueue> }
        pub enum WriteAttempt { BrokenPipe, WouldBlock }
        impl PipeBuffer {
            pub fn try_write(&mut self, _: &[u8], _: bool) -> Result<usize, WriteAttempt> { unreachable!() }
            pub fn has_data_or_eof(&self) -> bool { unreachable!() }
            pub fn available(&self) -> usize { unreachable!() }
            pub fn space(&self) -> usize { unreachable!() }
            pub fn data_waiters(&mut self) -> Result<Arc<WaitQueue>, i32> { unreachable!() }
            pub fn has_readers(&self) -> bool { unreachable!() }
            pub fn has_write_space(&self, _: usize) -> bool { unreachable!() }
        }
    }
    pub mod stdin {
        use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
        pub static INPUT_READERS: WaitQueue = WaitQueue;
        pub struct VtInput { pub readers: WaitQueue }
        pub fn vt_input(_: usize) -> Option<VtInput> { unreachable!() }
        pub fn read_or_prepare(_: &mut [u8], _: bool, _: &dyn Fn() -> bool, _: &dyn Fn() -> bool, _: &mut Option<()>)
            -> Result<usize, PrepareOutcome> { unreachable!() }
        impl VtInput {
            pub fn read_or_prepare(&self, _: &mut [u8], _: bool, _: &dyn Fn() -> bool, _: &dyn Fn() -> bool, _: &mut Option<()>)
                -> Result<usize, PrepareOutcome> { unreachable!() }
        }
    }
}
mod fs {
    pub mod devfs {
        pub struct DeviceType;
        impl DeviceType {
            pub fn terminal(&self) -> Option<usize> { unreachable!() }
        }
    }
}
mod process {
    #[derive(Clone, Copy, PartialEq)]
    pub struct ProcessId;
}
mod tty {
    pub struct Vt;
    pub fn console() -> Option<Vt> { unreachable!() }
    pub mod driver { pub fn vt(_: usize) -> Option<super::Vt> { unreachable!() } }
    pub mod ctty {
        pub enum TtyRef { Vt(super::Vt) }
        impl TtyRef {
            pub fn fg_pgrp(&self) -> Option<crate::process::ProcessId> { unreachable!() }
        }
    }
    pub mod jobctl {
        pub enum JobOp { Read }
        pub fn check(_: &super::ctty::TtyRef, _: JobOp) -> Result<Option<crate::process::ProcessId>, i32> { unreachable!() }
    }
}
mod display {
    pub fn wait_until_idle() {}
}

static PASS_ENDED: task::waitqueue::WaitQueue = task::waitqueue::WaitQueue;
mod syscall {
    mod errno {
        pub const ESRCH: i32 = 3;
        pub const EINTR: i32 = 4;
        pub const ENXIO: i32 = 6;
        pub const EAGAIN: i32 = 11;
        pub const ENOMEM: i32 = 12;
        pub const EPIPE: i32 = 32;
    }
    pub enum SyscallResult { Ok(u64), Err(u64) }
    pub mod signal { pub fn raise_sigpipe() { unreachable!() } }
    pub mod userptr { pub fn read_user_bytes(_: *mut u8, _: u64, _: usize) -> Result<(), u64> { unreachable!() } }
    pub fn fatal_signal_pending() -> bool { unreachable!() }
    pub fn check_signals_for_restartable_wait() -> Option<i32> { None }
    #[path = "@ROOT@/kernel/src/syscall/blocking_io.rs"]
    pub mod blocking_io;
}

#[path = "@ROOT@/kernel/src/console/canvas_wait.rs"]
mod canvas;
use canvas::wait_until_not_presenting;

fn busy_wait(entry_count: u32) {
    PRESENTING.store(true, Ordering::SeqCst);
    wait_until_not_presenting();
    let observed = per_cpu::context_count();
    assert_eq!(observed, entry_count, "canvas wait must preserve the caller's preempt count");
    assert_eq!(PARK_COUNT.with(Cell::take), Some(entry_count.saturating_sub(1)));
}

fn main() {
    wait_until_not_presenting();
    assert_eq!(per_cpu::context_count(), 0);
    assert_eq!(PARK_COUNT.with(Cell::get), None);

    per_cpu::preemption_hold();
    busy_wait(1);
    per_cpu::preemption_hold();
    busy_wait(2);
    per_cpu::preemption_release();
    per_cpu::preemption_release();

    busy_wait(0);
}
"""


class CanvasWait(unittest.TestCase):
    def test_busy_wait_preserves_preemption(self):
        source = HARNESS.replace("@ROOT@", str(ROOT))
        with tempfile.TemporaryDirectory() as directory:
            fixture = Path(directory) / "canvas_wait.rs"
            fixture.write_text(source)
            probe = fixture.with_suffix("")
            subprocess.run(
                ["rustc", "--edition=2021", "-C", "debug-assertions=no", str(fixture), "-o", str(probe)],
                check=True,
                timeout=20,
            )
            result = subprocess.run([probe], capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
