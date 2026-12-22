"""Drive the production desktop-suite startup with independent readiness events."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]


class DesktopClock(unittest.TestCase):
    def test_initial_clock_step_precedes_cases_or_launch_is_refused(self):
        source = (ROOT / 'userspace/programs/src/init.rs').read_text()
        services = (ROOT / 'userspace/programs/src/init_services.rs').read_text()
        ssh_reap = item(services, 'pub fn ssh_boot_oracle_reaped(')
        functions = (item(source, 'fn finish_boot_checks(').replace('#[cfg(target_arch = "aarch64")]', '')
                     + item(source, 'fn desktop_suite_ready(') + item(source, 'fn run_desktop_suite('))
        harness = r'''
use ::std::sync::atomic::{AtomicU64, Ordering};
static NOW: AtomicU64 = AtomicU64::new(0);
static CLOCK_AT: AtomicU64 = AtomicU64::new(200);
static ORACLE_AT: AtomicU64 = AtomicU64::new(0);
static SSH_AT: AtomicU64 = AtomicU64::new(0);
static COUNTER_AT: AtomicU64 = AtomicU64::new(0);
static SPAWN_AT: AtomicU64 = AtomicU64::new(0);
static AMBIENT_APPS: AtomicU64 = AtomicU64::new(0);
fn publish_log_boot_id(_: bool) { panic!("standalone log identity already prepared") }
fn run_boot_checks() {}
fn reconcile_machine_state() {}
mod init_network { pub fn apply_saved_settings() -> bool { true } }
fn run_boot_script() -> Option<i32> { Some(8) }
// Public so the fake process boundary is also valid when startup no longer calls it.
pub fn start_bounce() { AMBIENT_APPS.fetch_add(1, Ordering::Relaxed); }
fn run_bssh_autorun_if_enabled() {}
fn run_init_group_refusal_probe(stage: &str) { assert_eq!(stage, "quiesce"); }
pub fn reap_forever() -> ! { panic!("teardown failed") }
pub mod std {
 pub use ::std::env;
 pub mod time {
  pub struct Instant(u64);
  impl Instant {
   pub fn now() -> Self { Self(crate::NOW.load(crate::Ordering::Relaxed)) }
   pub fn elapsed(&self) -> ::std::time::Duration {
    ::std::time::Duration::from_millis(crate::NOW.load(crate::Ordering::Relaxed) - self.0)
   }
  }
 }
 pub mod fs {
  use ::std::io::{Error, ErrorKind};
  pub fn read_to_string(path: impl AsRef<::std::path::Path>) -> Result<String, Error> {
   let path = path.as_ref().to_str().unwrap();
   let now = crate::NOW.load(crate::Ordering::Relaxed);
   match path {
    "/run/breenix/ntp-state" if now >= crate::CLOCK_AT.load(crate::Ordering::Relaxed) =>
     Ok("1 200 200 site\n".into()),
    "/run/breenix/ntp-state" | "/proc/12/stat" => Err(ErrorKind::NotFound.into()),
    "/proc/7/status" => Ok("Name:\tsshd\nChildren:\t11 12\n".into()),
    "/proc/11/stat" if now >= crate::SSH_AT.load(crate::Ordering::Relaxed) =>
     Ok("11 (sshd) Z 7\n".into()),
    "/proc/11/stat" => Ok("11 (sshd) S 7\n".into()),
    _ => panic!("unexpected read {path}"),
   }
  }
 }
 pub mod process {
  pub struct Command;
  pub struct Child;
  impl Command {
   pub fn new(_: &str) -> Self { Self }
   pub fn args(&mut self, _: Vec<String>) -> &mut Self { self }
   pub fn env(&mut self, _: &str, _: &str) -> &mut Self { panic!("standalone member") }
   pub fn spawn(&mut self) -> Result<Child, String> {
    assert_eq!(crate::AMBIENT_APPS.load(crate::Ordering::Relaxed), 0,
     "suite startup launched an ambient Bounce; title lookup can attach to it while waiting for the session child's exit");
    crate::SPAWN_AT.store(crate::NOW.load(crate::Ordering::Relaxed), crate::Ordering::Relaxed);
    Ok(Child)
   }
  }
  impl Child { pub fn id(&self) -> u32 { 9 } }
 }
}
pub mod breenix_suite { pub use crate::libbreenix::suite; }
pub mod libbreenix {
 pub mod suite { pub mod sequence {
  pub fn read(_: &str) -> Option<(Vec<String>, usize)> { None }
  pub fn prepare_owner(_: &[String], _: usize) { panic!("standalone owner") }
  pub fn activate_desktop_shares() -> Result<(), String> { panic!("standalone shares") }
  pub fn finish() { panic!("standalone handoff") }
 } }
 pub mod time { pub fn sleep_ms(_: u64) -> Result<(), ()> { Ok(()) } }
 pub mod process {
  pub fn wifexited(_: i32) -> bool { true }
  pub fn wtermsig(status: i32) -> i32 { status }
  pub fn wexitstatus(status: i32) -> i32 { status >> 8 }
 }
}
pub mod init_services {
 use crate::std;
 use ::std::io::ErrorKind;
 pub enum Scope { Daemons }
 struct Entry { def: Definition, pid: i32 }
 struct Definition { name: &'static str }
 pub struct Supervisor { entries: [Entry; 1] }
 impl Supervisor {
  pub fn load(_: Scope, _: bool) -> Self {
   Self { entries: [Entry { def: Definition { name: "sshd" }, pid: 7 }] }
  }
  pub fn tick(&mut self) { crate::NOW.fetch_add(50, crate::Ordering::Relaxed); }
  pub fn service_state(&self, name: &str) -> Option<&str> {
   match name {
    "shares" => Some("done"),
    "ntp" => Some("running"),
    "bssh-oracle" if crate::NOW.load(crate::Ordering::Relaxed)
        >= crate::ORACLE_AT.load(crate::Ordering::Relaxed) => Some("done"),
    "bssh-oracle" => Some("running"),
    _ => panic!("unknown service"),
   }
  }
  // SSH REAP
  pub fn tick_child(&mut self, child: Option<i32>) -> Option<i32> {
   if child == Some(9) { return Some(0); }
   self.tick();
   (child == Some(8) && crate::NOW.load(crate::Ordering::Relaxed)
      >= crate::COUNTER_AT.load(crate::Ordering::Relaxed)).then_some(0)
  }
  pub fn stop_for_sequence(&mut self) -> Result<(), String> { panic!("standalone stop") }
  pub fn poweroff(&mut self) {}
  pub fn run(self) -> ! { panic!("end of init loop") }
 }
}
// FUNCTIONS
fn main() {
 for (clock_at, oracle_at, ssh_at, counter_at) in [
  (200, 350, 450, 550),
  (200, 350, 450, 0),
  (200, 350, 350, 0),
  (200, u64::MAX, u64::MAX, 0),
  (200, 350, u64::MAX, 0),
  (200, 350, 450, u64::MAX),
  (u64::MAX, 0, 0, 0),
 ] {
  NOW.store(0, Ordering::Relaxed);
  SPAWN_AT.store(0, Ordering::Relaxed);
  AMBIENT_APPS.store(0, Ordering::Relaxed);
  CLOCK_AT.store(clock_at, Ordering::Relaxed);
  ORACLE_AT.store(oracle_at, Ordering::Relaxed);
  SSH_AT.store(ssh_at, Ordering::Relaxed);
  COUNTER_AT.store(counter_at, Ordering::Relaxed);
  let ready = clock_at.max(oracle_at).max(ssh_at).max(counter_at);
  let _ = ::std::panic::catch_unwind(|| run_desktop_suite(1, "/sbin/suite-gui-apps", vec![]));
  let spawned = SPAWN_AT.load(Ordering::Relaxed);
  if ready == u64::MAX {
   assert_eq!(spawned, 0, "cases launched with a boot prerequisite still outstanding");
   assert!(NOW.load(Ordering::Relaxed) >= 30_000);
  } else {
   assert!(spawned >= ready,
    "cases started at {spawned} before boot prerequisites cleared at {ready}");
  }
 }
}
'''.replace('// FUNCTIONS', functions).replace('// SSH REAP', ssh_reap)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / 'clock.rs').write_text(harness)
            subprocess.run(['taskpolicy', '-b', 'rustc', '--edition=2021', '-Dwarnings',
                            str(path / 'clock.rs'), '-o', str(path / 'clock')], check=True)
            result = subprocess.run([str(path / 'clock')], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == '__main__':
    unittest.main()
