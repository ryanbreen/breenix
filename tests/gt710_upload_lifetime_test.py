"""Exercise suite entry points and disk staging across the one-use evidence upload."""
import hashlib
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tests'))
from gt710_gr_live_unwind_test import item
from metal_disk_test import DiskTest
import metal_disk
import metal_root

API = runpy.run_path(str(ROOT / 'scripts/metal/gt710-suite'))
CORE = runpy.run_path(str(ROOT / 'tests/gt710_core_report_test.py'))


class UploadLifetime(unittest.TestCase):
    def test_suite_entry_points_capture_startup_before_the_one_use_upload(self):
        harness = r'''
use std::sync::Mutex;
#[cfg(console_fixture)]
use std::sync::OnceLock;
static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
#[cfg(console_fixture)]
static LOGIN_CREDENTIALS: OnceLock<()> = OnceLock::new();
#[cfg(console_fixture)]
fn login_credentials() {}
#[cfg(console_fixture)]
fn read_console_check(_: &str) -> std::io::Result<String> { Ok(String::new()) }
pub mod libbreenix { pub mod gpu {
    pub mod abi { pub mod backend { pub const GK208: u32 = 6; } }
    pub struct Caps { pub backend: u32 }
    pub fn caps() -> (i64, Caps) {
        let mut events = super::super::EVENTS.lock().unwrap();
        if !events.contains(&"startup-row") {
            events.push("startup-row");
        }
        (0, Caps { backend: abi::backend::GK208 })
    }
} }
#[cfg(console_fixture)]
pub mod gt710_wait_probe {
    pub fn run() {
        let mut events = super::EVENTS.lock().unwrap();
        assert!(!events.contains(&"startup-row"), "CE checks need their original owner");
        events.push("CE-checks");
    }
}
#[cfg(not(console_fixture))]
pub mod gt710_heap {
    pub fn prepare(_: usize) -> Result<(), &'static str> { Ok(()) }
    pub fn encode() -> Result<[u8; 0], &'static str> { Ok([]) }
}
pub mod gt710_artifacts {
    use super::libbreenix::gpu::Caps;

    #[cfg(console_fixture)]
    pub fn upload_slot(caps: Option<&Caps>, final_slot: bool) -> Result<(), &'static str> {
        if final_slot {
            assert!(caps.is_none());
            return finish();
        }
        assert!(caps.is_some());
        upload()
    }
    #[cfg(not(console_fixture))]
    pub fn upload_slot_with(caps: Option<&Caps>, final_slot: bool, _: &[u8]) -> Result<(), &'static str> {
        assert!(caps.is_some() && final_slot);
        finish()
    }
    fn finish() -> Result<(), &'static str> {
        let mut events = super::EVENTS.lock().unwrap();
        assert_eq!(events.last(), Some(&"cases-and-memory"));
        assert!(!events.contains(&"final-upload"));
        events.push("final-upload");
        Ok(())
    }
    pub fn upload() -> Result<(), &'static str> {
        let mut events = super::EVENTS.lock().unwrap();
        assert!(events.contains(&"startup-row"), "one-use upload missed first-CAPS startup");
        assert!(!events.contains(&"upload"), "upload route already consumed");
        events.push("upload"); Ok(())
    }
}
#[cfg(not(console_fixture))]
struct Category { cases: &'static [()] }
struct Suite {
    id: &'static str,
    #[cfg(not(console_fixture))]
    categories: &'static [Category],
    finalizer: Option<fn()>,
}
static SUITE: Suite = Suite {
    id: "fixture",
    #[cfg(not(console_fixture))]
    categories: &[Category { cases: &[()] }],
    finalizer: Some(FINALIZER),
};
impl Suite {
    // SUITE METHODS
    fn run_with_finalizer(&self, finalize: impl FnOnce()) -> ! {
        {
            let mut events = EVENTS.lock().unwrap();
            assert!(events.ends_with(&["startup-row", "upload"]), "suite starts without retained startup evidence: {events:?}");
            events.push("cases-and-memory");
        }
        finalize();
        assert_eq!(EVENTS.lock().unwrap().last(), Some(&"final-upload"));
        std::process::exit(0);
    }
}
// ENTRY POINT
'''
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        methods = '\n'.join(item(runner, marker) for marker in ('pub fn setup(', 'pub fn run(&self) -> !'))
        harness = harness.replace('// SUITE METHODS', methods)
        for name in ['console', 'gpu']:
            with self.subTest(suite=name), tempfile.TemporaryDirectory() as tmp:
                source = (ROOT / f'userspace/programs/src/suite_{name}.rs').read_text()
                suite_declaration = source.split('static SUITE: Suite = ', 1)[1].split(';\n', 1)[0]
                finalizer = suite_declaration.split('.with_finalizer(', 1)[1].split(')', 1)[0]
                prepare = item(source, 'fn prepare()').replace('std::fs::read_to_string', 'read_console_check')
                entry = '\n'.join((prepare, item(source, f'fn {finalizer}()'), item(source, 'fn main()')))
                # Exercise the native entry on either host architecture.
                entry = entry.replace('#[cfg(target_arch="x86_64")]', '')
                fixture = harness.replace('FINALIZER', finalizer).replace('// ENTRY POINT', entry)
                cfg = ['--cfg', 'console_fixture'] if name == 'console' else []
                path = Path(tmp)
                (path / 'entry.rs').write_text(fixture)
                subprocess.run(priority + ['rustc', '--edition=2021', '-Dwarnings', *cfg, str(path / 'entry.rs'),
                                           '-o', str(path / 'entry')], check=True)
                subprocess.run([str(path / 'entry')], check=True)

    def test_disk_stages_upload_for_named_and_combined_native_suites(self):
        fixture = DiskTest()
        fixture.setUp()
        try:
            original = (fixture.inputs / 'ext2.img').read_bytes()
            for mode, suite, wanted in [('probe', None, True), ('suite', 'console', True),
                                        ('suite', 'gpu', True), ('suite', 'console,gpu', True),
                                        ('suite', 'smoke,gpu', True), ('suite', 'smoke', False),
                                        ('console', None, False)]:
                with self.subTest(mode=mode, suite=suite), \
                     patch.object(metal_root, 'stage_root') as root, \
                     patch.object(metal_disk.gt710_upload, 'prepare', return_value='fixture-route') as prepare:
                    (fixture.inputs / 'ext2.img').write_bytes(original)
                    metal_disk.stage(fixture.directory, fixture.inputs, 'suite', CORE['SHA'],
                                     fixture.site, fixture.build, mode=mode, suite=suite)
                    self.assertEqual(prepare.call_count, int(wanted))
                    self.assertEqual(root.call_args.kwargs['gt710_upload'], 'fixture-route' if wanted else None)
        finally:
            fixture.tearDown()

    def test_gpu_companion_authenticates_and_retains_startup_bulk(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            # Synthetic parser inputs, using the successful companion shape.
            resources = runpy.run_path(str(ROOT / 'tests/gt710_resources_report_test.py'))
            row = b'GT710_CORE_STARTUP {"schema":1,"irq_masked_max_us":37,"ready":true}\n'
            anchor = f'{len(row)} {hashlib.sha256(row).hexdigest()}\n'
            serial = ('GT710_CORE_STARTUP_BULK ' + anchor + 'GT710_BULK ' + anchor
                      + resources['transcript'](all_pass=True))
            files = {'run.json': json.dumps(CORE['gpu_boot']()), 'serial.txt': serial,
                     'events.jsonl': '{"event":"final-marker"}\n', 'ended': '1',
                     'exit-status': '0', 'dirty': '0', 'commit': CORE['SHA']}
            for name, text in files.items():
                (path / name).write_text(text)
            (path / 'gt710-pixels.rle').write_bytes(row)
            capture = API['core_producer_capture'](path, CORE['SHA'])
            self.assertEqual(API['core_startup'](capture['serial']), 37)
            (path / 'gt710-pixels.rle').write_bytes(row.replace(b'37', b'36'))
            with self.assertRaises(ValueError):
                API['core_producer_capture'](path, CORE['SHA'])


if __name__ == '__main__':
    unittest.main()
