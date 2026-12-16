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


if __name__ == "__main__":
    unittest.main()
