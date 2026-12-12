"""E24 520(s): production observations survive failure and stay off success serial."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from ui_idle_capture_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


class PrelatchObservations(unittest.TestCase):
    def test_failure_only_bounded_records_survive_a_killed_case(self):
        source = r'''#![allow(dead_code)]
extern crate self as libbreenix;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[path="CASE_RUN"] mod case_run;
#[path="OUTCOME"] mod outcome;
use outcome::Outcome;
static EMITTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
fn emit(line: &str) { EMITTED.lock().unwrap().push(line.into()); }
fn heap_case(_: u64) -> u64 { 0 }
fn plain(note: &str) -> String { note.into() }
fn with_note(_: Outcome, note: &str) -> Outcome { panic!("unexpected teardown error: {note}") }
struct Case { run: fn() -> Outcome, supervisor: Option<()> }
struct Feed;
struct Screen;
impl Screen {
    fn release_for_session(&mut self) -> Result<(), String> { unreachable!() }
    fn reclaim_after_session(&mut self) -> Result<(), String> { unreachable!() }
}
mod config {
    pub struct Snapshot;
    impl Snapshot {
        pub fn capture() -> Result<Self, String> { Ok(Self) }
        pub fn verify_restore(self) -> Result<(), String> { Ok(()) }
    }
}
fn run_case_body(case: &Case, _: u64, _: &str, _: &str, _: bool, _: &mut Screen, _: &mut Feed) -> Outcome {
    (case.run)()
}
fn run(suite: &str, name: &str, gui: bool, action: fn() -> Outcome) -> Vec<String> {
    EMITTED.lock().unwrap().clear();
    case_run::run_case(&Case { run: action, supervisor: None }, 1, suite, name, gui, &mut Screen, &mut Feed);
    EMITTED.lock().unwrap().iter().filter(|line| line.starts_with("CASE_OBSERVATION ")).cloned().collect()
}
static NOW: AtomicU64 = AtomicU64::new(100);
pub mod time {
    pub struct Stamp(u64);
    impl Stamp { pub fn as_nanos(&self) -> i128 { i128::from(self.0) * 1_000_000 } }
    pub fn now_monotonic() -> Result<Stamp, String> { Ok(Stamp(super::NOW.load(super::Ordering::Relaxed))) }
}
#[path="CONTROL"] mod control;
extern "C" { fn fork()->i32; fn waitpid(p:i32,s:*mut i32,f:i32)->i32;
    fn kill(p:i32,s:i32)->i32; fn getpid()->i32; fn _exit(s:i32)->!; }
fn killed_case() -> Outcome {
    NOW.store(100, Ordering::Relaxed);
    let pid = unsafe { fork() }; assert!(pid >= 0);
    if pid == 0 {
        let span = control::observations::Span::new("configure-fixtures");
        NOW.store(125, Ordering::Relaxed); drop(span);
        for _ in 0..1000 {
            let span = control::observations::Span::new("window-registry");
            NOW.store(130, Ordering::Relaxed); drop(span);
        }
        control::observations::stamp("window-registry-match", 127_000_000);
        let _inflight = control::observations::Span::new("discard-root-delete");
        assert_eq!(unsafe { kill(getpid(), 9) }, 0);
        unsafe { _exit(99) }
    }
    let mut status=0; assert_eq!(unsafe {waitpid(pid,&mut status,0)},pid);
    assert_eq!(status & 0x7f,9);
    Outcome::Fail { ms: 1, msg: "SIGKILL".into() }
}
fn main() {
    assert!(run("ui-testing", "tree/names-values", true, || {
        let _ = killed_case();
        Outcome::Pass { ms: 1 }
    }).is_empty());
    let lines = run("ui-testing", "tree/names-values", true, killed_case);
    assert_eq!(lines.len(),4,"{lines:?}");
    assert!(lines.iter().all(|s|s.len()<320 && s.starts_with("CASE_OBSERVATION ui-testing tree/names-values ")));
    assert!(lines.iter().any(|s|s.contains("op=configure-fixtures started=1 completed=1 total_ns=25000000")),"{lines:?}");
    assert!(lines.iter().any(|s|s.contains("op=window-registry started=1000 completed=1000")),"{lines:?}");
    assert!(lines.iter().any(|s|s.contains("op=discard-root-delete started=1 completed=0")),"{lines:?}");
    assert!(lines.iter().any(|s|s.contains("op=window-registry-match") && s.contains("first_ns=127000000")),"{lines:?}");
    assert!(run("other", "case", true, killed_case).is_empty());

    fn libc_outcome(fail: bool) -> Outcome {
    let wire=b"OBS readdir-setup-done 101\nOBS readdir-opendir-reached 102\nOBS readdir-enumeration-start 103\nOBS readdir-enumeration-end 104\nPASS\n";
    for end in 0..=wire.len() { control::observations::libc_phases(&wire[..end]); }
    if fail { Outcome::Fail { ms: 1, msg: "case error".into() } } else { Outcome::Pass { ms: 1 } }
    }
    assert!(run("libc", "dirent-glob/readdir-many", false, || libc_outcome(false)).is_empty());
    let lines = run("libc", "dirent-glob/readdir-many", false, || libc_outcome(true));
    assert_eq!(lines.len(),4,"{lines:?}");
    assert!(lines.iter().any(|s|s.contains("op=readdir-enumeration-end") && s.contains("first_ns=104")),"{lines:?}");
    assert!(lines.iter().all(|s|s.contains("started=1 completed=1")),"fragment replay must not duplicate stamps: {lines:?}");
}
'''.replace('CONTROL', str(ROOT / 'libs/libbreenix/src/suite_control.rs'))
        source = source.replace('CASE_RUN', str(ROOT / 'libs/libbreenix/src/suite_run_case.rs'))
        source = source.replace('OUTCOME', str(ROOT / 'libs/libbreenix/src/suite_outcome.rs'))
        result = run_rust(source)
        self.assertEqual(result.returncode, 0, result.stderr)
        session = (ROOT / 'libs/libuitest/src/session.rs').read_text()
        supervisor = (ROOT / 'libs/libuitest/src/supervisor_runtime.rs').read_text()
        supervisor += (ROOT / 'libs/libuitest/src/supervisor_collect.rs').read_text()
        for name in ['window-registry', 'window-composites', 'window-registry-match', 'window-timed-composite']:
            self.assertIn('"' + name + '"', session)
        for name in ['configure-parent', 'configure-fixtures', 'configure-verify', 'configure-trace', 'configure-arena',
                     'discard-outputs', 'discard-children', 'discard-devices', 'discard-display',
                     'discard-root-delete', 'discard-remnants', 'discard-reply']:
            self.assertIn('"' + name + '"', supervisor)
        libc = (ROOT / 'userspace/programs/src/suite_libc.rs').read_text()
        self.assertIn('observations::libc_phases(buf)', libc)

    def test_ui_operation_receipts_name_wait_and_preserve_unfinished_call(self):
        source = r'''#![allow(dead_code)]
extern crate self as libbreenix;
use std::sync::atomic::{AtomicU64, Ordering};
static NOW: AtomicU64 = AtomicU64::new(100);
pub mod time {
    pub struct Stamp(u64);
    impl Stamp { pub fn as_nanos(&self) -> i128 { i128::from(self.0) } }
    pub fn now_monotonic() -> Result<Stamp, String> { Ok(Stamp(super::NOW.load(super::Ordering::Relaxed))) }
}
#[path="CONTROL"] mod control;
extern "C" { fn fork() -> i32; fn waitpid(p: i32, status: *mut i32, flags: i32) -> i32; fn _exit(code: i32) -> !; }
fn main() {
    let scope = control::Scope::new().unwrap();
    let pid = unsafe { fork() };
    assert!(pid >= 0);
    if pid == 0 {
        for tick in 100..356 {
            NOW.store(tick, Ordering::Relaxed);
            let span = control::observations::Span::new("arena-create");
            NOW.store(tick + 1, Ordering::Relaxed);
            drop(span);
        }
        NOW.store(400, Ordering::Relaxed);
        let _unfinished = control::observations::Span::new("arena-map-tree");
        unsafe { _exit(0) }
    }
    let mut status = 0;
    assert_eq!(unsafe { waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, 0);
    for (suite, case) in [("ui-testing", "tree/names-values"), ("gui-apps", "desktop/font-everywhere")] {
        assert!(scope.failure_records(suite, case, false).is_empty());
        let rows = scope.failure_records(suite, case, true);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0], format!("CASE_OBSERVATION {suite} {case} op=arena-create started=256 completed=256 total_ns=256 max_ns=1 first_ns=100 last_start_ns=355 last_end_ns=356 may_wait=mount,admission,cache"));
        assert_eq!(rows[1], format!("CASE_OBSERVATION {suite} {case} op=arena-map-tree started=1 completed=0 total_ns=0 max_ns=0 first_ns=400 last_start_ns=400 last_end_ns=0 may_wait=mount,cache"));
    }
    let transcript = concat!(
        "CASE_OBSERVATION runner-fixture fixture/case-timeout op=artifact-file-sync ",
        "started=1 completed=1 total_ns=60 max_ns=60 first_ns=500 last_start_ns=500 last_end_ns=560 ",
        "may_wait=mount,generation,cache\n",
        "CASE_OBSERVATION runner-fixture fixture/unrelated op=arena-open ",
        "started=1 completed=1 total_ns=40 max_ns=40 first_ns=600 last_start_ns=600 last_end_ns=640 ",
        "may_wait=mount,cache\n",
        "CASE_OBSERVATION runner-fixture fixture/case-timeout op=arena-open started=1 completed=invalid\n",
    );
    control::observations::retain_fixture(transcript, "fixture/case-timeout");
    assert!(scope.failure_records("ui-testing", "sessions/case-timeout", false).is_empty());
    let rows = scope.failure_records("ui-testing", "sessions/case-timeout", true);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[2], concat!(
        "CASE_OBSERVATION ui-testing sessions/case-timeout op=artifact-file-sync ",
        "started=1 completed=1 total_ns=60 max_ns=60 first_ns=500 last_start_ns=500 last_end_ns=560 ",
        "may_wait=mount,generation,cache source=runner-fixture",
    ));
}
'''.replace('CONTROL', str(ROOT / 'libs/libbreenix/src/suite_control.rs'))
        result = run_rust(source)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_c_guest_marks_real_readdir_phases_without_changing_result(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # Run the category through its real case table and guest harness.
            libc = ROOT / 'userspace/libc-suite'
            build = subprocess.run(['cc', '-std=c17', '-D_DARWIN_C_SOURCE', '-D_DEFAULT_SOURCE',
                                    '-Wall', '-Wextra', '-Werror',
                                    '-I', str(libc), str(libc / 'dirent_glob.c'),
                                    str(libc / 'harness.c'), '-lm', '-o', str(root / 'probe')],
                                   capture_output=True, text=True)
            self.assertEqual(build.returncode, 0, build.stderr)
            case_dir = root / 'case'
            case_dir.mkdir()
            result = subprocess.run([str(root / 'probe'), 'readdir-many', '1'], cwd=case_dir,
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            lines = result.stdout.splitlines()
            self.assertEqual(lines[-1], 'PASS')
            self.assertEqual([line.split()[1] for line in lines[:-1]], [
                'readdir-setup-done', 'readdir-opendir-reached',
                'readdir-enumeration-start', 'readdir-enumeration-end'])
            self.assertTrue(all(line.startswith('OBS ') and int(line.split()[2]) > 0 for line in lines[:-1]))


if __name__ == '__main__':
    unittest.main()
