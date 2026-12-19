"""Exercise the SSH login child and proc_pid_stat(5) lookup with controlled state."""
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
    def test_ssh_login(self):
        source = (ROOT / "userland/bsshd/src/bsshd.rs").read_text()
        reset = source[source.index("fn reset_login_signals()"):].split("\n}", 1)[0] + "\n}"
        child = source.split("// Fork a child for the shell", 1)[1]
        setup = child.split("let _ = io::close(output_write);", 1)[1].split("}", 1)[1]
        setup = setup.split("// A PTY login owns", 1)[0]
        command = source.split("fn run_piped_program(", 1)[1]
        piped = command.split("let environment = match enter_account", 1)[0].rsplit("            }\n\n", 1)[1]
        # Execute the child setup with a fresh inherited SIG_IGN for each mode.
        run_fixture("""
pub mod signal {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub const SIGHUP: i32 = 1;
    pub static HUP: AtomicU64 = AtomicU64::new(1);
    pub struct Sigaction(u64);
    impl Sigaction { pub fn default_action() -> Self { Self(0) } }
    pub fn sigaction(sig: i32, act: Option<&Sigaction>, _: Option<&mut Sigaction>) -> Result<(), i32> {
        assert_eq!(sig, SIGHUP);
        HUP.store(act.unwrap().0, Ordering::SeqCst);
        Ok(())
    }
}
use std::{process, sync::atomic::Ordering};
""" + reset + """
fn main() {
    for pty_requested in [true, false] {
        signal::HUP.store(1, Ordering::SeqCst);
""" + setup + """
        }
        assert_eq!(signal::HUP.load(Ordering::SeqCst), 0, "pty={pty_requested}");
    }
    signal::HUP.store(1, Ordering::SeqCst);
""" + piped + """
    assert_eq!(signal::HUP.load(Ordering::SeqCst), 0, "piped command");
}
""")

    def test_reassigned_terminal(self):
        code = (ROOT / "kernel/src/fs/procfs/mod.rs").read_text()
        # Reassign the terminal as soon as PM releases ownership of the row.
        lookup = code.split("let ctty = process.ctty;", 1)[1].split("stat.comm =", 1)[0]
        before, after = lookup.split("let mut stat = pid_stat::PidStat {", 1)
        read = before.split("let sid = process.sid;", 1)[1] + after.split("};", 1)[1]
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
impl Pid { fn as_u64(&self) -> u64 { self.0 } }
struct Stat { tpgid: i64 }
fn main() {
    let manager_guard = Guard;
    let ctty = Some(1);
    let sid = 7;
    let mut stat = Stat { tpgid: -1 };
""" + read + """
    assert_eq!(stat.tpgid, 42);
}
""")


if __name__ == "__main__":
    unittest.main()
