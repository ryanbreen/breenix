"""Shutdown reaches reboot(2) when a process outlives SIGKILL, and names what it left.

What a frozen file system refuses init is written after the thaw: logout records and the services' lines."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r'''
#![allow(dead_code)]
use std::{cell::RefCell, sync::atomic::{AtomicBool, Ordering}};
thread_local! { static LINES: RefCell<Vec<String>> = RefCell::default(); }
fn event(text: &str) { LINES.with(|lines| lines.borrow_mut().push(text.into())); }
static STUCK: AtomicBool = AtomicBool::new(false);
/// The login records are on a frozen file system.
static FROZEN: AtomicBool = AtomicBool::new(false);
mod signal {
 pub const SIGTERM: i32 = 15; pub const SIGKILL: i32 = 9;
 pub fn kill(pid: i32, sig: i32) -> Result<(), String> { super::event(&format!("kill {pid} {sig}")); Ok(()) }
}
fn session_processes(_: i32) -> Result<Vec<i32>, String> { Ok(vec![]) }
struct Ended { told: Vec<i32>, look_ms: u64 }
mod bu_initctl {
 pub struct Records;
 impl Records {
  pub fn level(&self, _: u8, _: u8) -> Result<(), String> { Ok(()) }
  pub fn shutdown(&self) -> Result<(), String> { Ok(()) }
 }
 pub fn records() -> Records { Records }
}
fn reboot(command: u64) -> i64 { event(&format!("reboot {command:x}")); -16 }
fn remaining_processes() -> String { "disk process 7".into() }
fn thaw_logs() { event("thaw"); FROZEN.store(false, Ordering::Relaxed); }
fn sweep_logins() -> bool {
 if !FROZEN.load(Ordering::Relaxed) { event("logout recorded"); }
 FROZEN.load(Ordering::Relaxed)
}
#[derive(Clone, Copy, PartialEq)] enum State { Running, Stopping, Stopped }
#[derive(Clone, Copy)] enum AfterStop { Stay }
#[derive(Clone)] enum Need { Service(String) }
#[derive(Clone)] struct Service { name: String, needs: Vec<Need>, stop_timeout_ms: u64 }
struct Entry { def: Service, ran: Service, state: State, pid: i32, session: i32, ended: Option<Ended>, stop_deadline_ms: u64, killed: bool, left_behind: bool,
 after_stop: AfterStop, outputs: Vec<()> }
impl Entry { fn set(&mut self, state: State, _: u64) { self.state = state; }
 SURVIVED }
struct Notices;
impl Notices {
 fn say(&mut self, text: &str) { event(text); }
 fn alert(&mut self, text: &str) { event(text); }
}
struct Supervisor { entries: Vec<Entry>, notices: Notices, shutdown: Option<(u64, u8, u64)>, changed: bool,
 shutdown_record: bool, level: u8, sweep_pending: bool }
CONSTANT
impl Supervisor {
 fn drain_logs(&mut self) {}
 fn publish_state(&mut self, _: u64) {}
 fn reap_children(&mut self, _: Option<i32>) -> (Option<i32>, Result<bool, ()>) {
  (None, Ok(!STUCK.load(Ordering::Relaxed)))
 }
 fn resume_after_refusal(&mut self, _: u64) { event("resumed"); self.shutdown = None; }
 FUNCTIONS
}
fn service(name: &str, pid: i32) -> Entry {
 let def = Service { name: name.into(), needs: vec![], stop_timeout_ms: 5_000 };
 Entry { ran: def.clone(), def, state: State::Running, pid, session: 0, ended: None,
  stop_deadline_ms: 0, killed: false, left_behind: false, after_stop: AfterStop::Stay, outputs: vec![] }
}
/// Tick until the shutdown is over. With `stuck`, no signal ends process 7. With
/// `frozen`, a login has ended whose record the file system refused. Without it, one
/// can have ended after the last look, of which `sweep_pending` knows nothing.
fn run(stuck: bool, frozen: bool) -> (Vec<String>, u64) {
 STUCK.store(stuck, Ordering::Relaxed);
 FROZEN.store(frozen, Ordering::Relaxed);
 LINES.with(|lines| lines.borrow_mut().clear());
 let mut disk = service("disk", 7);
 disk.outputs.push(());
 let mut init = Supervisor { entries: vec![service("web", 8), disk], notices: Notices,
  shutdown: Some((0x4321fedc, 0, 0)), changed: false, shutdown_record: false, level: b'3',
  sweep_pending: frozen };
 let mut now = 0;
 while init.shutdown.is_some() && now < 120_000 {
  for entry in &mut init.entries {
   if entry.state == State::Stopping && (entry.pid == 8 || !stuck) { entry.state = State::Stopped; entry.outputs.clear(); }
  }
  // As reap does it in each pass.
  if init.sweep_pending { init.sweep_pending = sweep_logins(); }
  init.enforce_stops(now);
  init.shutdown_tick(now);
  now += 50;
 }
 (LINES.with(|lines| lines.borrow().clone()), now)
}
/// The definitions of two tables make a circle: each one stops, and the kernel is asked.
fn circle() {
 LINES.with(|lines| lines.borrow_mut().clear());
 let mut entries = vec![service("a", 7), service("b", 8), service("blogd", 9)];
 entries[0].ran.needs = vec![Need::Service("b".into())];
 entries[1].ran.needs = vec![Need::Service("a".into())];
 let mut init = Supervisor { entries, notices: Notices, shutdown: Some((0x4321fedc, 0, 0)), changed: false,
  shutdown_record: false, level: b'3', sweep_pending: false };
 let mut now = 0;
 while init.shutdown.is_some() && now < 120_000 {
  for entry in &mut init.entries { if entry.state == State::Stopping { entry.state = State::Stopped; } }
  init.shutdown_tick(now);
  now += 50;
 }
 let lines = LINES.with(|lines| lines.borrow().clone());
 assert_eq!(lines[..7], ["[shutdown] the needs of the running services go in a circle; b stops first", "[shutdown] stopping b", "kill 8 15",
  "[shutdown] stopping a", "kill 7 15", "[shutdown] stopping blogd", "kill 9 15"]);
 assert!(lines.iter().any(|line| line == "reboot 4321fedc"), "{lines:?}");
}
fn main() {
 STUCK.store(false, Ordering::Relaxed);
 circle();
 let (lines, ended) = run(false, false);
 assert_eq!(lines, ["[shutdown] stopping disk", "kill 7 15", "[shutdown] stopping web", "kill 8 15", "kill -1 15", "kill -1 9",
  "thaw", "logout recorded", "[shutdown] services stopped and processes reaped", "reboot 4321fedc", "[shutdown] kernel refused transition: -16", "resumed"]);
 assert!(ended < 3_000, "{ended}");
 let (lines, ended) = run(false, true);
 assert_eq!(lines[6..9], ["thaw", "logout recorded", "[shutdown] services stopped and processes reaped"]);
 assert!(ended < 3_000, "{ended}");
 let (lines, ended) = run(true, false);
 // The service has its 5 s before SIGKILL, and 10 s after it; the last sweep has 2 s and 10 s.
 assert_eq!(lines, ["[shutdown] stopping disk", "kill 7 15",
  "[init] disk did not stop within 5 s of SIGTERM; sending SIGKILL", "kill 7 9",
  "[shutdown] disk process 7 did not exit after SIGKILL; going on without it",
  "[shutdown] stopping web", "kill 8 15", "kill -1 15", "kill -1 9",
  "thaw", "logout recorded", "[shutdown] did not exit after SIGKILL and left behind: disk process 7",
  "reboot 4321fedc", "[shutdown] kernel refused transition: -16", "resumed"]);
 assert!((27_000..28_000).contains(&ended), "{ended}");
}
'''


# The production log on real files. fchown stands in for a file system that refuses init's changes.
DRAIN = r'''
#![allow(dead_code)]
use std::{cell::Cell, path::Path};
use io::{Cursor, ErrorKind, Read};
/// What libbreenix has beside the standard library's: a wait that this program has no use for.
mod io {
 pub use std::io::*;
 pub mod poll_events { pub const POLLIN: i16 = 1; }
 pub struct PollFd { pub fd: i32, pub events: i16, pub revents: i16 }
 pub fn poll_ns(_: &mut [PollFd], _: Option<u64>) -> Result<usize> { unreachable!() }
}
mod fs { pub const O_NONBLOCK: u32 = 4; }
#[path = "LOGS"] mod service_logs;
use service_logs::{Lines, Log};
thread_local! { static FROZEN: Cell<bool> = const { Cell::new(true) }; }
#[no_mangle] extern "C" fn fchown(_: i32, _: u32, _: u32) -> i32 {
 // A read of the empty PIPE fails with EWOULDBLOCK in errno.
 if FROZEN.get() { extern "C" { fn read(fd: i32, to: *mut u8, size: usize) -> isize; }
  return unsafe { read(PIPE.get(), &mut 0, 1) } as i32; }
 0
}
thread_local! { static PIPE: Cell<i32> = const { Cell::new(-1) }; }
struct Definition { name: String }
struct Output { reader: Cursor<Vec<u8>>, lines: Lines, stream: &'static str, ended: bool }
struct Entry { def: Definition, log: Option<Log>, outputs: Vec<Output> }
fn desktop_log_receipt(_: &[u8]) -> bool { false }
fn to_serial(_: &str) {}
DESKTOP
struct Supervisor { entries: Vec<Entry>, changed: bool }
impl Supervisor {
 FUNCTIONS
}
fn main() -> io::Result<()> {
 use std::os::{fd::AsRawFd, unix::net::UnixStream};
 let (empty, _open) = UnixStream::pair()?;
 empty.set_nonblocking(true)?;
 PIPE.set(empty.as_raw_fd());
 let directory = std::env::args().nth(1).unwrap();
 let directory = Path::new(&directory);
 // Short lines, which the names of the streams make several times as long.
 let written = |byte: char| (0..8192).map(|_| format!("{byte}\n")).collect::<String>().into_bytes();
 let output = |stream, byte| Output { reader: Cursor::new(written(byte)), lines: Lines::new(), stream, ended: false };
 let mut init = Supervisor { changed: false, entries: vec![Entry { def: Definition { name: "web".into() },
  log: Some(Log::deferred(directory, "web", "boot")), outputs: vec![output("stdout", 'x'), output("stderr", 'y')] }] };
 for _ in 0..5 { init.drain_logs(); }
 assert!(init.entries[0].log.as_ref().unwrap().is_held());
 assert_eq!(init.entries[0].outputs.len(), 2);
 FROZEN.set(false);
 for _ in 0..5 { init.drain_logs(); }
 assert!(init.entries[0].outputs.is_empty() && init.changed);
 let text = std::fs::read_to_string(directory.join("web.log"))?;
 let count = |line: &str| text.lines().filter(|&l| l == line).count();
 assert_eq!((count("[stdout] x"), count("[stderr] y"), text.contains("lost")), (8192, 8192, false));
 Ok(())
}
'''


class InitShutdown(unittest.TestCase):
    def test_a_freeze_loses_no_line_of_a_service(self):
        source = (ROOT / 'userspace/programs/src/init_services.rs').read_text()
        desktop = next(line for line in source.splitlines() if line.startswith('const DESKTOP: &str = '))
        harness = (DRAIN.replace('FUNCTIONS', item(source, 'fn drain_logs(')).replace('DESKTOP', desktop, 1)
                   .replace('LOGS', str(ROOT / 'libs/libbreenix/src/service_logs.rs')))
        with tempfile.TemporaryDirectory(prefix='init-drain-') as tmp:
            path, binary = Path(tmp) / 'drain.rs', Path(tmp) / 'drain'
            path.write_text(harness)
            subprocess.run(['rustc', '--edition=2021', path, '-o', binary], check=True)
            subprocess.run([binary, Path(tmp) / 'logs'], check=True)

    def test_a_service_that_outlives_sigkill_is_left_behind_by_name(self):
        source = (ROOT / 'userspace/programs/src/init_services.rs').read_text()
        functions = ''.join(item(source, name) for name in (
            'fn next_shutdown_service(', 'fn shutdown_tick(', 'fn enforce_stops(', 'fn stop('))
        constant = next(line for line in source.splitlines() if line.startswith('const KILL_WAIT_MS'))
        survived = item(source, 'fn survived_kill(') + item(source, 'fn shown_pid(')
        harness = (HARNESS.replace('FUNCTIONS', functions).replace('SURVIVED', survived)
                   .replace('CONSTANT', constant))
        with tempfile.TemporaryDirectory(prefix='init-shutdown-') as tmp:
            path, binary = Path(tmp) / 'shutdown.rs', Path(tmp) / 'shutdown'
            path.write_text(harness)
            subprocess.run(['rustc', '--edition=2021', path, '-o', binary], check=True)
            subprocess.run([binary], check=True)


if __name__ == '__main__':
    unittest.main()
