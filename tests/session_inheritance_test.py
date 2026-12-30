"""Exercise the proc_pid_stat(5) lookup of a terminal with controlled state."""
import pathlib
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]


def run_fixture(body):
    with tempfile.TemporaryDirectory() as directory:
        source = pathlib.Path(directory) / "fixture.rs"
        source.write_text(body)
        binary = source.with_suffix("")
        subprocess.run(["rustc", "--edition=2021", "-Dwarnings", source, "-o", binary], check=True)
        subprocess.run([binary], check=True)


class Sessions(unittest.TestCase):
    def test_reassigned_terminal(self):
        code = (ROOT / "kernel/src/fs/procfs/mod.rs").read_text()
        # Reassign the terminal as soon as PM releases ownership of the row.
        lookup = code.split("let ctty = process.ctty;", 1)[1].split("stat.comm =", 1)[0]
        before, after = lookup.split("let mut stat = pid_stat::PidStat {", 1)
        read = before.split("let sid = process.sid;", 1)[1] + after.split("\n    };", 1)[1].split("let mut line", 1)[0]
        run_fixture("""
use std::sync::atomic::{AtomicBool, Ordering};
static RELEASED: AtomicBool = AtomicBool::new(false);
struct Guard;
impl Drop for Guard { fn drop(&mut self) { RELEASED.store(true, Ordering::SeqCst); } }
mod tty { pub mod ctty {
    pub struct TtyRef;
    impl TtyRef {
        pub fn resolve(_: u8) -> Option<Self> { Some(Self) }
        pub fn session(&self) -> Option<u64> {
            Some(if crate::RELEASED.load(crate::Ordering::SeqCst) { 8 } else { 7 })
        }
        pub fn fg_pgrp(&self) -> Option<super::super::Pid> { Some(super::super::Pid(42)) }
    }
} }
struct Pid(u64);
/// The numbers a reader of /proc sees.
struct Pids;
impl Pids { fn number(&self, pid: Pid) -> u64 { pid.0 } }
struct Stat { tpgid: i64 }
fn main() {
    let manager_guard = Guard;
    let pids = Pids;
    let ctty = Some(1);
    let sid = 7;
    let mut stat = Stat { tpgid: -1 };
""" + read + """
    assert_eq!(stat.tpgid, 42);
}
""")


if __name__ == "__main__":
    unittest.main()
