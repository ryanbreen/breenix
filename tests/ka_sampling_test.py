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
        sample = function((ROOT / "task/usage.rs").read_text(), "pub fn sample(")
        accounting = (ROOT / "task/accounting.rs").read_text()
        run_probe("""
mod time { pub fn get_monotonic_time_ns() -> (u64,) { (3600,) } }
fn arch_without_interrupts(f: impl FnOnce()) { f() }
mod scheduler {
    pub struct Tasks { pub running: u64, pub blocked: u64 }
    pub fn task_counts() -> Tasks {
        Tasks { running: 1 + super::EXTRA.load(std::sync::atomic::Ordering::Relaxed), blocked: 0 }
    }
}
static EXTRA: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
mod usage {
    pub const ONE: u64 = 1 << 16;
    use std::sync::Mutex;
    static LOAD: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    pub fn loads() -> [u64; 3] { *LOAD.lock().unwrap() }
""" + function(accounting, "pub fn decay(")
        + sample.replace("LOAD.lock()", "LOAD.lock().unwrap()") + """
}
fn main() {
    usage::sample(&mut 5);
    assert_eq!(usage::loads(), [0; 3]);
    EXTRA.store(2, std::sync::atomic::Ordering::Relaxed);
    usage::sample(&mut 3600);
    assert_eq!(usage::loads(), usage::decay([0; 3], 2));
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
