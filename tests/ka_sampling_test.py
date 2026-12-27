"""Exercise accounting at the production call sites without booting a guest."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1] / "kernel/src"


def function(source, signature):
    start = source.index(signature)
    return source[start:source.index("\n}", start) + 2]


def run_probe(code):
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "probe.rs"
        path.write_text(code)
        exe = path.with_suffix("")
        subprocess.run(["rustc", "--edition=2021", "-Dwarnings", path, "-o", exe], check=True)
        subprocess.run([exe], check=True)


class Sampling(unittest.TestCase):
    def test_idle_and_busy(self):
        usage = (ROOT / "task/usage.rs").read_text()
        accounting = (ROOT / "task/accounting.rs").read_text()
        production = [function(usage, name) for name in ("pub struct Tasks {", "impl Tasks {", "pub fn sample(")]
        production += [function(accounting, name) for name in ("pub fn decay(", "pub fn sample_at(")]
        run_probe("""
#![allow(dead_code)]
mod time {
    pub static NOW: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
    pub fn get_monotonic_time_ns() -> (u64, u64) { let now = *NOW.lock().unwrap(); (now / 1_000_000_000, now % 1_000_000_000) }
    // Two counts in a nanosecond.
    pub mod tsc {
        pub fn read_tsc() -> u64 { *super::NOW.lock().unwrap() * 2 }
        pub fn frequency_hz() -> u64 { 2_000_000_000 }
    }
}
mod thread {
    use std::sync::atomic::AtomicU64;
    #[derive(Clone, Copy)]
    pub enum ThreadState { Terminated, Running, Ready, BlockedOnIO, BlockedOnTimer }
    pub struct Usage { pub stopped: AtomicU64, pub woken: AtomicU64 }
    pub struct Signals { pub usage: Usage }
    pub struct Thread { pub state: ThreadState, pub uninterruptible_io: bool, pub signals: Signals }
    impl Thread {
        /// A thread that stopped running and was woken at these nanoseconds.
        pub const fn new(state: ThreadState, uninterruptible_io: bool, stopped: u64, woken: u64) -> Self {
            let usage = Usage { stopped: AtomicU64::new(stopped * 2), woken: AtomicU64::new(woken * 2) };
            Self { state, uninterruptible_io, signals: Signals { usage } }
        }
    }
}
mod scheduler {
    use super::thread::Thread;
    pub static OTHERS: std::sync::Mutex<Vec<Thread>> = std::sync::Mutex::new(Vec::new());
    pub fn task_counts(mut counts: super::usage::Tasks) -> super::usage::Tasks {
        for thread in OTHERS.lock().unwrap().iter() { counts.count(thread); }
        counts
    }
}
mod usage {
    use std::sync::{Mutex, atomic::Ordering::Relaxed};
    pub const ONE: u64 = 1 << 16;
    static LOAD: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    pub fn loads() -> [u64; 3] { *LOAD.lock().unwrap() }
    #[derive(Default)]
""" + "\n".join(production).replace("LOAD.lock()", "LOAD.lock().unwrap()") + """
}
fn main() {
    use thread::{Thread, ThreadState::*};
    let at = |ns| *time::NOW.lock().unwrap() = ns;
    let (mut next, first) = (1, usage::sample_at(1));
    at(first - 1);
    assert_eq!(usage::sample(&mut next), first, "not due yet");
    // The host stopped the machine from 40 ms before the sample was due until 30 ms after it.
    // What slept then and woke with the sampler, by the same interrupt or by a packet, is no
    // load, and neither are a sleeper and a waiting kernel thread.
    let (before, back) = (first - 40_000_000, first + 30_000_000);
    *scheduler::OTHERS.lock().unwrap() = vec![
        Thread::new(Running, false, before - 9_000_000, back), // the sampler
        Thread::new(Ready, false, before - 500_000, back),
        Thread::new(Ready, false, before - 7_000_000, back + 90_000),
        Thread::new(BlockedOnTimer, false, 5, 4),
        Thread::new(BlockedOnIO, false, 6, 4),
    ];
    at(back + 100_000);
    assert_eq!(usage::sample(&mut next), usage::sample_at(2));
    assert_eq!(usage::loads(), [0; 3]);
    // One computes since before the sample was due, one never slept, one waits for a disk, and
    // one of two threads that pass work back and forth slept only after it was due.
    let due = usage::sample_at(3);
    *scheduler::OTHERS.lock().unwrap() = vec![
        Thread::new(Running, false, due - 900_000, due - 800_000),
        Thread::new(Ready, false, 0, 0),
        Thread::new(BlockedOnIO, true, 9, 8),
        Thread::new(Running, false, due + 10_000, due + 14_000),
    ];
    at(due + 20_000);
    assert_eq!(usage::sample(&mut next), usage::sample_at(4));
    assert_eq!(usage::loads(), usage::decay(usage::decay([0; 3], 4), 4), "a late pass takes the samples it missed");
}
""")

    def test_arm_cow_faults(self):
        arm = (ROOT / "arch_impl/aarch64/exception.rs").read_text()
        handler = function(arm, "fn handle_cow_fault_arm64(")
        tables = (ROOT / "memory/process_memory.rs").read_text()
        provider = (ROOT / "tracing/providers/process.rs").read_text()
        trace = function(provider, "pub fn trace_cow_fault(")
        decision = handler[handler.index("if resolved {"):handler.index("\n    });", handler.index("if resolved {"))]
        entry, confirmed = [next(line for line in source.splitlines() if "::trace_cow_fault(" in line)
                            for source in (handler, tables)]
        run_probe("""
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
static MINOR: AtomicU64 = AtomicU64::new(0);
mod task { pub mod usage {
    pub fn fault(major: bool) {
        assert!(!major);
        crate::MINOR.fetch_add(1, crate::Relaxed);
    }
} }
mod tracing {
    pub fn is_enabled() -> bool { false }
    pub fn record_event_2(_: (), _: u16, _: u16) {}
    pub mod providers { pub mod process {
        struct Counter;
        impl Counter {
            fn increment(&self) {}
            fn is_enabled(&self) -> bool { false }
        }
        const COW_FAULT_TOTAL: Counter = Counter;
        const PROCESS_PROVIDER: Counter = Counter;
        const COW_FAULT: () = ();
""" + trace + """
    } }
}
enum Lookup { Resolved, Unhandled }
fn permission_fault(far: u64, resolved: bool) -> Lookup {
    let pid = 17u64;
""" + entry + "\nif resolved {\n" + confirmed + "\n}\n" + decision + """
}
fn main() {
    for page in 0..64 { permission_fault(page << 12, true); }
    assert_eq!(MINOR.load(Relaxed), 64);
    permission_fault(0, false);
    assert_eq!(MINOR.load(Relaxed), 64);
}
""")


if __name__ == "__main__":
    unittest.main()
