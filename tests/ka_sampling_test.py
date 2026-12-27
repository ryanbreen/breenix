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
}
mod thread {
    use std::sync::atomic::AtomicU64;
    #[derive(Clone, Copy)]
    pub enum ThreadState { Terminated, Running, Ready, BlockedOnIO, BlockedOnTimer }
    pub struct Usage { pub timer_woken: AtomicU64 }
    pub struct Signals { pub usage: Usage }
    pub struct Thread { pub state: ThreadState, pub uninterruptible_io: bool, pub signals: Signals }
    impl Thread {
        pub const fn new(state: ThreadState, uninterruptible_io: bool, woken: u64) -> Self {
            Self { state, uninterruptible_io, signals: Signals { usage: Usage { timer_woken: AtomicU64::new(woken) } } }
        }
    }
    // The last interrupt of the sampler's CPU, which woke the sampler.
    pub const WOKEN: u64 = 3_600_000_000_000;
    pub static SAMPLER: Thread = Thread::new(ThreadState::Running, false, WOKEN);
    pub fn current_thread_signals() -> Option<&'static Signals> { Some(&SAMPLER.signals) }
}
mod scheduler {
    use super::thread::{Thread, SAMPLER};
    pub static OTHERS: std::sync::Mutex<Vec<Thread>> = std::sync::Mutex::new(Vec::new());
    pub fn task_counts(mut counts: super::usage::Tasks) -> super::usage::Tasks {
        counts.count(&SAMPLER);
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
    use thread::{Thread, ThreadState::*, WOKEN};
    let at = |ns| *time::NOW.lock().unwrap() = ns;
    let (mut next, first) = (1, usage::sample_at(1));
    at(first - 1);
    assert_eq!(usage::sample(&mut next), first, "not due yet");
    // What the sampler's own interrupt woke, a sleeper, and a waiting kernel thread are no load.
    *scheduler::OTHERS.lock().unwrap() = vec![Thread::new(Ready, false, WOKEN), Thread::new(BlockedOnTimer, false, 5),
        Thread::new(BlockedOnIO, false, 6)];
    at(first);
    assert_eq!(usage::sample(&mut next), usage::sample_at(2));
    assert_eq!(usage::loads(), [0; 3]);
    // One woke on another CPU 800 microseconds before and computes, one never slept, and one waits for a disk.
    scheduler::OTHERS.lock().unwrap().extend([Thread::new(Running, false, WOKEN - 800_000), Thread::new(Ready, false, 0),
        Thread::new(BlockedOnIO, true, 9)]);
    at(usage::sample_at(3));
    assert_eq!(usage::sample(&mut next), usage::sample_at(4));
    assert_eq!(usage::loads(), usage::decay(usage::decay([0; 3], 3), 3), "a late pass takes the samples it missed");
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
