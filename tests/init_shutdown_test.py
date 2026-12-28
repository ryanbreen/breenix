"""Shutdown reaches reboot(2) when a process outlives SIGKILL, and names what it left."""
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
mod libbreenix {
 #[derive(Debug)] pub enum Errno { ECHILD }
 pub mod error { #[derive(Debug)] pub enum Error { Os(super::Errno) } }
}
mod process {
 pub const WNOHANG: i32 = 1;
 pub fn waitpid(_: i32, _: &mut i32, _: i32) -> Result<i32, super::libbreenix::error::Error> {
  if super::STUCK.load(super::Ordering::Relaxed) { Ok(0) }
  else { Err(super::libbreenix::error::Error::Os(super::libbreenix::Errno::ECHILD)) }
 }
}
mod signal {
 pub const SIGTERM: i32 = 15; pub const SIGKILL: i32 = 9;
 pub fn kill(pid: i32, sig: i32) -> Result<(), String> { super::event(&format!("kill {pid} {sig}")); Ok(()) }
}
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
fn thaw_logs() { event("thaw"); }
#[derive(Clone, Copy, PartialEq)] enum State { Running, Stopping, Stopped }
#[derive(Clone, Copy)] enum AfterStop { Stay }
enum Need { Service(String) }
struct Service { name: String, needs: Vec<Need>, stop_timeout_ms: u64 }
struct Entry { def: Service, state: State, pid: i32, stop_deadline_ms: u64, killed: bool, left_behind: bool,
 after_stop: AfterStop, outputs: Vec<()> }
impl Entry { fn set(&mut self, state: State, _: u64) { self.state = state; }
 SURVIVED }
struct Notices;
impl Notices {
 fn say(&mut self, text: &str) { event(text); }
 fn alert(&mut self, text: &str) { event(text); }
}
struct Supervisor { entries: Vec<Entry>, notices: Notices, shutdown: Option<(u64, u8, u64)>, changed: bool,
 shutdown_record: bool, level: u8 }
CONSTANT
impl Supervisor {
 fn drain_logs(&mut self) {}
 fn write_state(&mut self) {}
 fn resume_after_refusal(&mut self, _: u64) { event("resumed"); self.shutdown = None; }
 FUNCTIONS
}
fn service(name: &str, pid: i32) -> Entry {
 Entry { def: Service { name: name.into(), needs: vec![], stop_timeout_ms: 5_000 }, state: State::Running, pid,
  stop_deadline_ms: 0, killed: false, left_behind: false, after_stop: AfterStop::Stay, outputs: vec![] }
}
/// Tick until the shutdown is over. With `stuck`, no signal ends process 7.
fn run(stuck: bool) -> (Vec<String>, u64) {
 STUCK.store(stuck, Ordering::Relaxed);
 LINES.with(|lines| lines.borrow_mut().clear());
 let mut disk = service("disk", 7);
 disk.outputs.push(());
 let mut init = Supervisor { entries: vec![service("web", 8), disk], notices: Notices,
  shutdown: Some((0x4321fedc, 0, 0)), changed: false, shutdown_record: false, level: b'3' };
 let mut now = 0;
 while init.shutdown.is_some() && now < 120_000 {
  for entry in &mut init.entries {
   if entry.state == State::Stopping && (entry.pid == 8 || !stuck) { entry.state = State::Stopped; entry.outputs.clear(); }
  }
  init.enforce_stops(now);
  init.shutdown_tick(now);
  now += 50;
 }
 (LINES.with(|lines| lines.borrow().clone()), now)
}
fn main() {
 let (lines, ended) = run(false);
 assert_eq!(lines, ["[shutdown] stopping disk", "kill 7 15", "[shutdown] stopping web", "kill 8 15", "kill -1 15", "kill -1 9",
  "thaw", "[shutdown] services stopped and processes reaped", "reboot 4321fedc", "[shutdown] kernel refused transition: -16", "resumed"]);
 assert!(ended < 3_000, "{ended}");
 let (lines, ended) = run(true);
 // The service has its 5 s before SIGKILL, and 10 s after it; the last sweep has 2 s and 10 s.
 assert_eq!(lines, ["[shutdown] stopping disk", "kill 7 15",
  "[init] disk did not stop within 5 s of SIGTERM; sending SIGKILL", "kill 7 9",
  "[shutdown] disk process 7 did not exit after SIGKILL; going on without it",
  "[shutdown] stopping web", "kill 8 15", "kill -1 15", "kill -1 9",
  "thaw", "[shutdown] did not exit after SIGKILL and left behind: disk process 7",
  "reboot 4321fedc", "[shutdown] kernel refused transition: -16", "resumed"]);
 assert!((27_000..28_000).contains(&ended), "{ended}");
}
'''


class InitShutdown(unittest.TestCase):
    def test_a_service_that_outlives_sigkill_is_left_behind_by_name(self):
        source = (ROOT / 'userspace/programs/src/init_services.rs').read_text()
        functions = ''.join(item(source, name) for name in (
            'fn next_shutdown_service(', 'fn shutdown_tick(', 'fn enforce_stops(', 'fn stop('))
        constant = next(line for line in source.splitlines() if line.startswith('const KILL_WAIT_MS'))
        survived = item(source, 'fn survived_kill(')
        harness = (HARNESS.replace('FUNCTIONS', functions).replace('SURVIVED', survived)
                   .replace('CONSTANT', constant))
        with tempfile.TemporaryDirectory(prefix='init-shutdown-') as tmp:
            path, binary = Path(tmp) / 'shutdown.rs', Path(tmp) / 'shutdown'
            path.write_text(harness)
            subprocess.run(['rustc', '--edition=2021', path, '-o', binary], check=True)
            subprocess.run([binary], check=True)


if __name__ == '__main__':
    unittest.main()
