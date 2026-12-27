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
        production = [function(usage, name) for name in
                      ("pub struct Tasks {", "impl Tasks {", "pub fn set_active(", "fn past_due(", "pub fn sample(")]
        production += [function(accounting, name) for name in
                       ("pub fn decay(", "pub fn sample_at(", "pub fn samples_due(", "pub fn changed(", "pub fn active_at(")]
        production += [line for line in accounting.splitlines() if line.startswith(
            ("const SAMPLE_PERIOD", "pub const SAMPLES_KEPT", "const SAMPLES_SEEN"))]
        run_probe("""
#![allow(dead_code)]
mod time {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    pub static NOW: AtomicU64 = AtomicU64::new(0);
    // How long the host stops the machine after each reading of a clock.
    pub static STOP: AtomicU64 = AtomicU64::new(0);
    pub fn read() -> u64 { NOW.fetch_add(STOP.load(Relaxed), Relaxed) }
    // Two counts in a nanosecond.
    pub mod tsc {
        pub fn read_tsc() -> u64 { super::read() * 2 }
        pub fn frequency_hz() -> u64 { 2_000_000_000 }
    }
}
mod signal { pub mod types {
    #[derive(Default)]
    pub struct ThreadUsage { pub load: std::sync::atomic::AtomicU64 }
    pub fn monotonic_nanos() -> u64 { crate::time::read() }
} }
mod thread {
    #[derive(Clone, Copy)]
    pub enum ThreadState { Terminated, Running, Ready, BlockedOnIO }
    #[derive(Default)]
    pub struct Signals { pub usage: crate::signal::types::ThreadUsage }
    pub struct Thread { pub state: ThreadState, pub uninterruptible_io: bool, pub signals: Signals }
}
mod scheduler {
    use super::thread::{Signals, Thread, ThreadState};
    pub static THREADS: std::sync::Mutex<Vec<Thread>> = std::sync::Mutex::new(Vec::new());
    pub fn task_counts(mut counts: super::usage::Tasks) -> super::usage::Tasks {
        for thread in THREADS.lock().unwrap().iter() { counts.count(thread); }
        counts
    }
    pub fn admit(active: bool) -> usize {
        let mut threads = THREADS.lock().unwrap();
        threads.push(Thread { state: ThreadState::Ready, uninterruptible_io: false, signals: Signals::default() });
        super::usage::set_active(&threads.last().unwrap().signals.usage, active);
        threads.len() - 1
    }
    pub fn set(thread: usize, active: bool) {
        super::usage::set_active(&THREADS.lock().unwrap()[thread].signals.usage, active);
    }
}
mod usage {
    use std::sync::{Mutex, atomic::{AtomicU64, Ordering::Relaxed}};
    pub const ONE: u64 = 1 << 16;
    struct Due(AtomicU64);
    static DUE: Due = Due(AtomicU64::new(0));
    static LOAD: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    pub fn loads() -> [u64; 3] { *LOAD.lock().unwrap() }
    #[derive(Default)]
""" + "\n".join(production).replace("LOAD.lock()", "LOAD.lock().unwrap()") + """
}
fn main() {
    use {scheduler::{admit, set}, std::sync::atomic::Ordering::Relaxed, usage::{decay, loads, sample_at}};
    let at = |ns| time::NOW.store(ns, Relaxed);
    let mut next = 1;
    // Take the samples due at `now`, each of which was to count so many threads.
    let mut expect = |now: u64, counts: &[u64], what: &str| {
        at(now);
        let want = counts.iter().fold(loads(), |old, &active| decay(old, active));
        let first = next;
        let wait = usage::sample(&mut next);
        assert_eq!((next, wait), (first + counts.len() as u64, sample_at(next)), "{what}");
        assert_eq!(loads(), want, "{what}");
    };
    let ms = 1_000_000;
    let sampler = admit(false);
    expect(sample_at(1) - 1, &[], "not due yet");

    // The host stopped the machine from before the sample was due until 30 ms after it. What
    // slept then and woke with the sampler is no load, whether it was preempted since, or slept
    // and woke again. Neither is a thread that began since.
    let (first, brief, again) = (sample_at(1), admit(false), admit(false));
    at(first + 30 * ms);
    for thread in [sampler, brief, again] { set(thread, true); }
    set(brief, true);
    at(first + 31 * ms);
    set(again, false);
    set(again, true);
    let born = admit(true);
    expect(first + 32 * ms, &[0], "all slept when the sample was due");
    for thread in [sampler, brief, again, born] { set(thread, false); }

    // What computed when the sample was due, or waited for a disk, is a load, whatever it did since.
    let (second, computes, disk) = (sample_at(2), brief, again);
    at(second - 900_000);
    set(computes, true);
    set(disk, true);
    at(second + 5 * ms);
    set(sampler, true);
    set(disk, true); // Its request was done: it is ready, as it was a load before.
    set(disk, false);
    set(computes, false); // It ended, and is not freed yet.
    expect(second + 6 * ms, &[2], "one computed, and one waited for a disk");
    set(sampler, false);

    // The machine stops between two readings of the clock, in the sampler and in each wake.
    let third = sample_at(3);
    at(third + ms);
    time::STOP.store(40 * ms, Relaxed);
    set(sampler, true);
    set(brief, true);
    expect(third + 90 * ms, &[0], "a stop between two readings");
    time::STOP.store(0, Relaxed);
    set(sampler, false);
    set(brief, false);

    // A late pass takes each sample that it missed as of its own moment.
    at(sample_at(4) + ms);
    set(computes, true);
    at(sample_at(6) + ms);
    set(computes, false);
    set(disk, true);
    at(sample_at(7) + ms);
    set(sampler, true);
    expect(sample_at(7) + 2 * ms, &[0, 1, 1, 1], "each missed sample has its own count");
    set(sampler, false);

    // After a stop of an hour, one thread computed all the while.
    set(disk, true);
    at(sample_at(727) + ms);
    set(sampler, true);
    expect(sample_at(727) + 2 * ms, &[1; 720], "a long stop");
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
mod memory { pub mod fault {
    /// A write fault on a page without the mark.
    pub fn cow_unresolved(_: &(), _: u64) -> crate::Lookup { crate::Lookup::Unhandled }
} }
fn permission_fault(far: u64, resolved: bool) -> Lookup {
    let (pid, page_table) = (17u64, &());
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
