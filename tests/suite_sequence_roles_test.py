"""Execute the production sequence with controlled process/syscall boundaries."""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]

STUBS = r'''
// Compile the full production module; these tests exercise only the role entry points.
#![allow(dead_code)]
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
static PID: AtomicU64 = AtomicU64::new(40);
static EXECS: AtomicUsize = AtomicUsize::new(0);
static CALLS: std::sync::Mutex<Vec<(String, Vec<String>)>> = std::sync::Mutex::new(Vec::new());
static ARMS: AtomicUsize = AtomicUsize::new(0);
static OUTPUT: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
static SWEEPS: AtomicUsize = AtomicUsize::new(0);
static BOOT_WORK: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());
mod layout { pub const TABLE: &str = ""; }
mod etc_reconcile {
    // Init's boot work (`etc_reconcile::prepare`): record which root it was asked to prepare.
    pub fn prepare(root: &std::path::Path, _: &str) -> Result<Vec<String>, String> {
        crate::BOOT_WORK.lock().unwrap().push(root.to_path_buf()); Ok(Vec::new())
    }
}
mod types { #[derive(Clone, Copy)] pub struct Fd; impl Fd {
    pub const STDOUT: Self = Self;
    pub fn from_raw(_: u64) -> Self { Self }
} }
mod io {
    pub fn write(_: crate::types::Fd, b: &[u8]) -> Result<usize, ()> { crate::OUTPUT.lock().unwrap().extend_from_slice(b); Ok(b.len()) }
    pub fn close(_: crate::types::Fd) -> Result<(), ()> { Ok(()) }
}
mod process {
    pub const WNOHANG: u32 = 1;
    pub struct Pid(u64); impl Pid { pub fn raw(&self) -> u64 { self.0 } }
    pub fn getpid() -> Result<Pid, ()> { Ok(Pid(crate::PID.load(crate::Ordering::Relaxed))) }
    pub fn waitpid(_: i32, _: &mut i32, _: u32) -> Result<Pid, ()> { Err(()) }
    pub fn yield_now() -> Result<(), ()> { Ok(()) }
    pub fn execv(path: &[u8], argv: *const *const u8) -> Result<(), ()> {
        crate::EXECS.fetch_add(1, crate::Ordering::Relaxed);
        let path = std::ffi::CStr::from_bytes_with_nul(path).unwrap().to_str().unwrap().to_owned();
        let mut args = Vec::new();
        unsafe { let mut p = argv; while !(*p).is_null() {
            args.push(std::ffi::CStr::from_ptr(*p as *const i8).to_str().unwrap().to_owned()); p = p.add(1);
        } }
        crate::CALLS.lock().unwrap().push((path, args)); Err(())
    }
    pub fn exit(code: i32) -> ! { use std::io::Write; std::io::stdout().write_all(&crate::OUTPUT.lock().unwrap()).unwrap(); std::process::exit(code) }
}
mod signal {
    pub const ITIMER_REAL: i32 = 0;
    pub const SIGALRM: i32 = 14;
    pub const SIGKILL: i32 = 9;
    pub const SIGSTOP: i32 = 19;
    pub const SIG_SETMASK: i32 = 2;
    pub struct Timeval { pub tv_sec: i64, pub tv_usec: i64 }
    pub struct Itimerval { pub it_interval: Timeval, pub it_value: Timeval }
    #[derive(Default)] pub struct Sigaction;
    impl Sigaction { pub fn new(_: extern "C" fn(i32)) -> Self { Self } }
    pub fn sigaction(_: i32, _: Option<&Sigaction>, _: Option<&mut Sigaction>) -> Result<(), ()> { Ok(()) }
    pub fn sigprocmask(_: i32, _: Option<&u64>, _: Option<&mut u64>) -> Result<(), ()> { Ok(()) }
    pub fn kill(pid: i32, _: i32) -> Result<(), ()> {
        assert_ne!(pid, -1, "scoped sequence would kill non-descendants"); Ok(())
    }
    pub fn setitimer(_: i32, t: &Itimerval, _: Option<&mut Itimerval>) -> Result<(), ()> {
        crate::ARMS.fetch_add(1, crate::Ordering::Relaxed);
        let _ = t.it_interval.tv_sec + t.it_interval.tv_usec + t.it_value.tv_sec + t.it_value.tv_usec; Ok(())
    }
}
mod time {
    pub struct Ts; impl Ts { pub fn as_nanos(&self) -> i128 { 1 } }
    pub fn now_monotonic() -> Result<Ts, ()> { Ok(Ts) }
    pub fn sleep_ms(_: u64) -> Result<(), ()> { Ok(()) }
}
mod harness {
    pub fn hostkey_method() -> Option<&'static str> { if std::env::var_os("TEST_HOSTKEYS").is_some() { Some("fixture") } else { None } }
    // The runner's record write (`suite::write_record`), into the captured output.
    pub fn write_record(fd: crate::types::Fd, b: &[u8]) { let _ = crate::io::write(fd, b); }
    pub mod descendants {
        pub fn sweep_descendants() -> Option<&'static str> {
            crate::SWEEPS.fetch_add(1, crate::Ordering::Relaxed); None
        }
    }
    pub mod sequence {
'''
CHECKS = r'''
        #[test] fn handoff_routes() {
            let root = std::path::PathBuf::from(std::env::var_os("TEST_SEQUENCE_DIR").unwrap());
            std::env::set_var("BREENIX_SUITE_SEQUENCE_DIR", &root);
            let ids = vec!["console".into(), "gui-apps".into(), "files-io".into()];
            configure(&ids, 0);
            hand_off();
            let suite = |id: &str| root.join(format!("suite-{id}")).to_str().unwrap().to_owned();
            let mut gui = vec![suite("gui-apps")];
            let mut files = vec![suite("files-io")];
            let desktop = std::env::var_os("TEST_DESKTOP").is_some();
            let gui_path = if desktop {
                gui = vec!["/sbin/init".into(), "sequence".into(), suite("gui-apps")];
                "/sbin/init".to_owned()
            } else { suite("gui-apps") };
            if std::env::var_os("TEST_HOSTKEYS").is_some() {
                gui.extend(["--hostkeys".into(), "fixture".into()]);
                files.extend(["--hostkeys".into(), "fixture".into()]);
            }
            assert_eq!(*crate::CALLS.lock().unwrap(), vec![(gui_path, gui), (suite("files-io"), files)]);
        }
        #[test] fn member_prepare_and_finish() {
            std::env::set_var("BREENIX_SUITE_SEQUENCE_MEMBER", "1");
            std::env::set_var("BREENIX_SUITE_SEQUENCE_DIR", std::env::temp_dir().join("missing-sequence-role"));
            let ids = vec!["before".into(), "gui-apps".into(), "after".into()];
            prepare(&ids, 1, 7);
            assert!(crate::ARMS.load(crate::Ordering::Relaxed) > 0, "member watchdog was not armed");
            assert!(crate::OUTPUT.lock().unwrap().is_empty(), "member attempted owner reset");
        }
        #[test] fn member_finish() {
            std::env::set_var("BREENIX_SUITE_SEQUENCE_MEMBER", "1");
            std::env::set_var("BREENIX_SUITE_SEQUENCE_DIR", std::env::temp_dir().join("missing-sequence-role"));
            let ids = vec!["before".into(), "gui-apps".into(), "after".into()];
            prepare(&ids, 1, 7);
            finish();
            assert_eq!(crate::EXECS.load(crate::Ordering::Relaxed), 0, "member tried to exec the next suite");
        }
        #[test] fn member_alarm_exits() {
            std::env::set_var("BREENIX_SUITE_SEQUENCE_MEMBER", "1");
            std::env::set_var("BREENIX_SUITE_SEQUENCE_DIR", std::env::temp_dir().join("missing-sequence-role"));
            let ids = vec!["before".into(), "gui-apps".into(), "after".into()];
            prepare(&ids, 1, 7);
            STALL_AT_NS.store(0, Ordering::Relaxed);
            on_alarm(14);
            panic!("member ignored its alarm");
        }
        #[test] fn private_list_and_baseline() {
            let root = std::env::temp_dir().join(format!("sequence-role-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            std::env::set_var("BREENIX_SUITE_SEQUENCE_DIR", &root);
            std::fs::write(root.join("suite-sequence"), "runner-fixture,sequence-sentinel\n").unwrap();
            assert_eq!(read("runner-fixture"), Some((vec!["runner-fixture".into(), "sequence-sentinel".into()], 0)));
            assert!(skipped(root.join("suite-baseline").to_str().unwrap()));
            std::fs::write(root.join("suite-baseline"), "f 644 0 0 4 123 /test\n").unwrap();
            assert_eq!(load_baseline().unwrap().len(), 1);
            std::env::remove_var("BREENIX_SUITE_SEQUENCE_DIR");
            std::fs::remove_dir_all(root).unwrap();
        }
        #[test] fn pid_one_ignores_the_private_directory() {
            crate::PID.store(1, crate::Ordering::Relaxed);
            std::env::set_var("BREENIX_SUITE_SEQUENCE_DIR", "/private-sequence-must-not-be-read");
            assert!(skipped(BASELINE));
            assert!(!skipped("/private-sequence-must-not-be-read/suite-baseline"));
        }
        #[test] fn sequence_reap_uses_the_descendant_sweep() {
            assert!(reap_all());
            assert_eq!(crate::SWEEPS.load(crate::Ordering::Relaxed), 1);
        }
    }
}
'''

class SequenceRoles(unittest.TestCase):
    def test_long_case_gets_its_declared_watchdog_window(self):
        sequence = (ROOT / 'libs/libbreenix/src/suite_sequence.rs').read_text()
        sequence = '\n'.join(line for line in sequence.splitlines() if not line.startswith('//!'))
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        case_body = runner.split('\nfn run_case_body(', 1)[1].split('\nfn ', 1)[0]
        call = re.search(r'(?m)^    sequence::case_started\([^\n]+\);$', case_body)
        start_case = call[0].replace('sequence::', '', 1) if call else ''
        sweep_ms = re.search(r'(?m)^const SWEEP_MS: u64 = [0-9_]+;$', runner)[0]
        checks = r'''
        fn start_case(limit_ms: u64) {
            let _ = limit_ms;
            START_CASE
        }

        #[test] fn case_watchdog_window() {
            std::env::set_var("BREENIX_SUITE_SEQUENCE_MEMBER", "1");
            prepare(&["d1".into()], 0, 7);
            let deadline_ms = || (STALL_AT_NS.load(Ordering::Relaxed) - monotonic_ns()) / 1_000_000;
            assert_eq!(deadline_ms(), 90_000);
            start_case(60_000);
            assert_eq!(deadline_ms(), 90_000, "ordinary cases keep the stall bound");
            progress_after(5);
            start_case(610_000);
            assert_eq!(deadline_ms(), 612_000, "sequence watchdog interrupted bcc before its case deadline");
            progress_after(6);
            assert_eq!(deadline_ms(), 90_000, "case completion restores the stall bound");
        }
    }
}
'''.replace('START_CASE', start_case)
        with tempfile.TemporaryDirectory() as scratch:
            source, binary = Path(scratch) / 'watchdog.rs', Path(scratch) / 'watchdog'
            source.write_text(STUBS + sequence + '\n' + sweep_ms + checks)
            subprocess.run(['taskpolicy', '-b', 'rustc', '--edition=2021', '-Dwarnings', '--test',
                            str(source), '-o', str(binary)], check=True)
            result = subprocess.run([str(binary)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_d1_mounts_after_sequence_reset(self):
        suite = (ROOT / 'userspace/programs/src/suite_d1.rs').read_text()
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        sequence_reset = runner.index('sequence::prepare(ids, *index, total);')
        initial_observer = runner.index('observe(0, total, "");')
        first_case = runner.index('let mut outcome = run_case(')
        self.assertLess(sequence_reset, initial_observer)
        self.assertLess(initial_observer, first_case)

        # Run D1's entry point against the runner's reset/observe order. A mock
        # mount records exactly when its filesystem would become visible.
        main = re.search(r'(?ms)^fn main\(\) \{.*?^\}', suite)[0]
        observer = re.search(r'\.with_case_observer\((\w+)\)', suite)
        callback = (re.search(rf'(?ms)^fn {observer[1]}\(.*?^\}}', suite)[0]
                    if observer else '')
        call = f'{observer[1]}(0, 7, "");' if observer else ''
        harness = r'''
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
static RUN: OnceLock<Result<PathBuf, String>> = OnceLock::new();
struct Suite;
static SUITE: Suite = Suite;
impl Suite {
    fn run(&self) {
        EVENTS.lock().unwrap().push("reset");
        START_OBSERVER
        assert_eq!(*EVENTS.lock().unwrap(), ["reset", "mount"]);
        assert!(RUN.get().is_some_and(Result::is_ok));
    }
}
fn mount_fixture() -> Result<PathBuf, String> {
    EVENTS.lock().unwrap().push("mount");
    Ok("/src/run".into())
}
'''.replace('START_OBSERVER', call)
        with tempfile.TemporaryDirectory() as scratch:
            source, binary = Path(scratch) / 'd1.rs', Path(scratch) / 'd1'
            source.write_text(harness + callback + '\n' + main)
            subprocess.run(['taskpolicy', '-b', 'rustc', '--edition=2021', '-Dwarnings',
                            str(source), '-o', str(binary)], check=True)
            result = subprocess.run([str(binary)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_scoped_completion_and_standard_transcript(self):
        from suite_runner_roles_test import item
        source = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        run = item(source, 'pub fn run_with_finalizer(')
        self.assertIn('self.finish_run(suite_start, scoped, place.is_some(), counts.failed, reclaimed, finalize,', run)
        finish = (ROOT / 'libs/libbreenix/src/suite_finish.rs').read_text()
        completion = item(finish, 'if scoped {\n')
        setup = item(source, 'fn start_scoped_runner(')
        harness = r'''#![allow(dead_code, unused_variables)]
use std::sync::{Mutex, atomic::{AtomicI32, Ordering}};
static TRANSCRIPT_FD: AtomicI32 = AtomicI32::new(1);
static FLAGS: AtomicI32 = AtomicI32::new(1);
static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
#[derive(Clone,Copy)] struct Fd(u64); impl Fd { fn from_raw(n:u64)->Self {Self(n)} }
mod io {
    use super::*;
    pub mod fcntl_cmd { pub const F_GETFD: i32=1; pub const F_SETFD: i32=2; }
    pub mod fd_flags { pub const FD_CLOEXEC: i32=1; }
    pub fn fcntl(fd:Fd, cmd:i32, flags:i64)->Result<i64,String> {
        assert_eq!(fd.0, std::env::var("BREENIX_SUITE_TRANSCRIPT_FD").unwrap().parse::<u64>().unwrap());
        if cmd == fcntl_cmd::F_SETFD { FLAGS.store(flags as i32,Ordering::Relaxed); }
        Ok(i64::from(FLAGS.load(Ordering::Relaxed)))
    }
}
mod process {
    pub fn set_child_subreaper(value:bool)->Result<(),String> {assert!(value);Ok(())}
    pub fn exit(code:i32)->! {panic!("exit:{code}")}
}
mod sequence { pub fn finish() { super::EVENTS.lock().unwrap().push("finish".into()); } pub fn is_member() -> bool { std::env::var_os("BREENIX_SUITE_SEQUENCE_MEMBER").is_some() } }
fn emit(line:&str) {EVENTS.lock().unwrap().push(line.into());}
struct Counts { failed:usize }
struct Suite { id:&'static str }
impl Suite { fn complete(&self) {
    let scoped=true; let failed=0; let reclaimed=true; let sequenced=true;
    let finalize=|| EVENTS.lock().unwrap().push("finalize".into());
finalize();
''' + completion + r'''
} }
''' + setup + r'''
#[test] fn completion_reaches_the_real_sequence_entry() {
    let result=std::panic::catch_unwind(|| Suite{id:"runner-fixture"}.complete());
    assert!(result.is_err());
    assert_eq!(*EVENTS.lock().unwrap(), ["finalize","SUITE_SEQUENCE READY runner-fixture","finish"]);
}
#[test] fn member_completion_has_no_ready_or_handoff() {
    EVENTS.lock().unwrap().clear();
    std::env::set_var("BREENIX_SUITE_SEQUENCE_MEMBER", "1");
    let result=std::panic::catch_unwind(|| Suite{id:"gui-apps"}.complete());
    std::env::remove_var("BREENIX_SUITE_SEQUENCE_MEMBER");
    assert!(result.is_err());
    assert_eq!(*EVENTS.lock().unwrap(), ["finalize"]);
}
#[test] fn stdout_survives_exec_private_transcript_does_not() {
    std::env::set_var("BREENIX_SUITE_TRANSCRIPT_FD","1");
    start_scoped_runner().unwrap(); assert_eq!(FLAGS.load(Ordering::Relaxed)&1,0);
    std::env::set_var("BREENIX_SUITE_TRANSCRIPT_FD","3");
    start_scoped_runner().unwrap(); assert_eq!(FLAGS.load(Ordering::Relaxed)&1,1);
}
'''
        with tempfile.TemporaryDirectory() as scratch:
            path, binary = Path(scratch) / 'test.rs', Path(scratch) / 'test'
            path.write_text(harness)
            result = subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '--test', str(path), '-o', str(binary)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            result = subprocess.run([str(binary), '--test-threads=1'], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_desktop_share_table_is_scoped_to_its_entry(self):
        source = (ROOT / 'libs/libbreenix/src/suite_sequence.rs').read_text()
        source = '\n'.join(line for line in source.splitlines() if not line.startswith('//!'))
        # Redirect only the root walk; paths and reset are the production implementation.
        source = source.replace('record_baseline("/")', 'record_baseline(std::env::var("TEST_SEQUENCE_DIR").unwrap().as_str())')
        if 'pub fn activate_desktop_shares(' not in source:
            source += '\npub fn activate_desktop_shares() -> Result<(), String> { Err("activation absent".into()) }\n'
        checks = r'''
        #[test] fn desktop_table_lifetime() {
            use std::os::unix::fs::PermissionsExt;
            let root = std::path::PathBuf::from(std::env::var_os("TEST_SEQUENCE_DIR").unwrap());
            std::env::set_var("BREENIX_SUITE_SEQUENCE_DIR", &root);
            let table = root.join("shares");
            let contents = b"//fixture/rw /mnt/gui smb fixture\n";
            std::fs::write(&table, contents).unwrap();
            std::fs::set_permissions(&table, std::fs::Permissions::from_mode(0o640)).unwrap();
            std::fs::write(root.join("desktop-suite"), "gui-apps\n").unwrap();
            prepare_owner(&["network-shares".into(), "gui-apps".into(), "window-manager".into()], 0);
            assert!(!table.exists(), "desktop configuration collides with network suite's create_new table");
            // Network-shares can own the normal path exclusively before GUI startup.
            let owned = std::fs::OpenOptions::new().write(true).create_new(true).open(&table).unwrap();
            drop(owned);
            std::fs::remove_file(&table).unwrap();
            activate_desktop_shares().unwrap();
            assert_eq!(std::fs::read(&table).unwrap(), contents);
            assert_eq!(std::fs::metadata(&table).unwrap().mode() & 0o777, 0o640);
            let result = reset(root.to_str().unwrap()).unwrap();
            assert!(result.changed.is_empty(), "{:?}", result.changed);
            assert!(!table.exists(), "active GUI configuration survived RESET");
            // A later desktop entry can activate the identical parked table again.
            activate_desktop_shares().unwrap();
            assert_eq!(std::fs::read(&table).unwrap(), contents);
        }
    }
}
'''
        with tempfile.TemporaryDirectory() as scratch:
            path, binary = Path(scratch) / 'table.rs', Path(scratch) / 'table'
            path.write_text(STUBS + source + checks)
            subprocess.run(['taskpolicy', '-b', 'rustc', '--edition=2021', '-Dwarnings', '--test', str(path), '-o', str(binary)], check=True)
            import os
            result = subprocess.run([str(binary), '--exact', 'harness::sequence::desktop_table_lifetime'], env=dict(os.environ, TEST_SEQUENCE_DIR=scratch), capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_init_owner_preserves_hostkey_arguments(self):
        source = (ROOT / 'libs/libbreenix/src/suite_sequence.rs').read_text()
        source = '\n'.join(line for line in source.splitlines() if not line.startswith('//!'))
        checks = r'''
        pub fn owner_handoff() {
            let root = std::path::PathBuf::from(std::env::var_os("TEST_SEQUENCE_DIR").unwrap());
            std::env::set_var("BREENIX_SUITE_SEQUENCE_DIR", &root);
            assert!(super::hostkey_method().is_none(), "init has not run the suite parser");
            configure(&["gui-apps".into(), "console".into()], 0);
            hand_off();
            let calls = crate::CALLS.lock().unwrap();
            assert_eq!(&calls[0].1[1..], ["--hostkeys", "fixture"]);
        }
    }
}
fn main() { harness::sequence::owner_handoff(); }
'''
        with tempfile.TemporaryDirectory() as scratch:
            path, binary = Path(scratch) / 'owner.rs', Path(scratch) / 'owner'
            path.write_text(STUBS + source + checks)
            subprocess.run(['taskpolicy', '-b', 'rustc', '--edition=2021', '-Dwarnings', str(path), '-o', str(binary)], check=True)
            import os
            env = dict(os.environ, TEST_SEQUENCE_DIR=scratch)
            env.pop('TEST_HOSTKEYS', None)
            result = subprocess.run([str(binary), 'suite', '/sbin/suite-gui-apps', '--hostkeys', 'fixture'], env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_first_owner_does_init_boot_work_before_baseline(self):
        # A users suite later in a boot whose PID 1 was another suite found the image's
        # /run and /tmp fixtures, which init clears in users' own boot (R240 boot
        # 20261210T174046Z: processes,threads,time,users; layout/run-cleared FAIL).
        source = (ROOT / 'libs/libbreenix/src/suite_sequence.rs').read_text()
        owner = source.split('\npub fn prepare_owner(', 1)[1].split('\n}\n', 1)[0]
        first = owner.split('    } else {', 1)[0]
        self.assertIn('boot_work(ids, Path::new("/"))', first)
        self.assertLess(first.index('boot_work('), first.index('record_baseline('))
        source = '\n'.join(line for line in source.splitlines() if not line.startswith('//!'))
        checks = r'''
        #[test] fn boot_work_routes() {
            let ids = |list: &[&str]| list.iter().map(|id| String::from(*id)).collect::<Vec<String>>();
            let root = std::path::Path::new("/sequence-root");
            RUNNER_PID.store(1, Ordering::Relaxed);
            for list in [&["processes", "threads"][..], &["users", "processes"], &["users"], &["console", "gui-apps"]] {
                boot_work(&ids(list), root).unwrap();
            }
            assert!(crate::BOOT_WORK.lock().unwrap().is_empty(), "boot work without a later users suite");
            boot_work(&ids(&["processes", "threads", "users"]), root).unwrap();
            assert_eq!(*crate::BOOT_WORK.lock().unwrap(), vec![root.to_path_buf()]);
            // A scoped runner (its own PID), and init's desktop owner, which never set it.
            for runner in [40, 0] {
                RUNNER_PID.store(runner, Ordering::Relaxed);
                boot_work(&ids(&["processes", "users"]), root).unwrap();
            }
            assert_eq!(crate::BOOT_WORK.lock().unwrap().len(), 1, "boot work outside a PID 1 runner");
        }
    }
}
'''
        with tempfile.TemporaryDirectory() as scratch:
            source_path, binary = Path(scratch) / 'boot_work.rs', Path(scratch) / 'boot_work'
            source_path.write_text(STUBS + source + checks)
            result = subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '--test', str(source_path),
                                     '-o', str(binary)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            result = subprocess.run([str(binary), '--exact', 'harness::sequence::boot_work_routes'],
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_production_sequence_roles(self):
        source = (ROOT / 'libs/libbreenix/src/suite_sequence.rs').read_text()
        # Comments use inner module docs; the actual implementation is unmodified.
        source = '\n'.join(line for line in source.splitlines() if not line.startswith('//!'))
        with tempfile.TemporaryDirectory() as scratch:
            source_path = Path(scratch) / 'test.rs'
            source_path.write_text(STUBS + source + CHECKS)
            binary = Path(scratch) / 'test'
            result = subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '--test', str(source_path), '-o', str(binary)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            # The host invokes read/load and reap entry points, without calling prepare or walking /.
            for name in ['private_list_and_baseline', 'pid_one_ignores_the_private_directory',
                         'sequence_reap_uses_the_descendant_sweep', 'member_prepare_and_finish', 'member_finish']:
                result = subprocess.run([str(binary), '--exact', f'harness::sequence::{name}'], capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

            import os
            for desktop in (False, True):
                for hostkeys in (False, True):
                    directory = Path(scratch) / f"route-{desktop}-{hostkeys}"
                    directory.mkdir()
                    if desktop:
                        (directory / 'desktop-suite').write_text('gui-apps\n')
                    env = os.environ.copy()
                    env['TEST_SEQUENCE_DIR'] = str(directory)
                    if desktop: env['TEST_DESKTOP'] = '1'
                    if hostkeys: env['TEST_HOSTKEYS'] = '1'
                    result = subprocess.run([str(binary), '--exact', 'harness::sequence::handoff_routes'], capture_output=True, text=True, env=env)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

            result = subprocess.run([str(binary), '--exact', 'harness::sequence::member_alarm_exits'], capture_output=True, text=True)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn('SUITE_SEQUENCE STALLED gui-apps cases=0/7', result.stdout)

if __name__ == '__main__':
    unittest.main()
