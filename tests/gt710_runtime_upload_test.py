"""G12: retain startup before suite entry and late evidence after reclamation."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tests'))
from gt710_gr_live_unwind_test import item


class RuntimeUpload(unittest.TestCase):
    def test_gpu_entry_runs_startup_and_final_slots_once_in_order(self):
        source = (ROOT / 'userspace/programs/src/suite_gpu.rs').read_text()
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        transport = (ROOT / 'userspace/programs/src/gt710_artifacts.rs').read_text()
        self.assertIn('.with_finalizer(final_upload)', source)
        run = item(runner, 'pub fn run_with_finalizer(')
        finalizer_call = 'self.finish_run(suite_start, scoped, place.is_some(), counts.failed, reclaimed, finalize,'
        self.assertLess(run.index('memory_record::verdict('), run.index(finalizer_call))
        finish = item((ROOT / 'libs/libbreenix/src/suite_finish.rs').read_text(), 'fn finish_run(')
        self.assertIn('finalize();', finish)
        fixture = r'''
use std::sync::Mutex;
static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
mod libbreenix { pub mod gpu {
    pub mod abi {
        pub mod backend { pub const GK208:u32 = 6; }
        pub struct Caps { pub backend:u32 }
    }
    pub fn caps()->(i64,abi::Caps) { EVENTS(); (0,abi::Caps{backend:6}) }
    #[allow(non_snake_case)] fn EVENTS() {super::super::EVENTS.lock().unwrap().push("caps");}
} }
mod gt710_heap {
    pub const HEAP: &[u8] = b"case-boundary evidence";
    pub fn prepare(total:usize)->Result<(),String> {
        assert_eq!(total,3);
        let mut events=super::EVENTS.lock().unwrap();
        assert!(events.is_empty());
        events.push("prepare");
        Ok(())
    }
    pub fn encode()->Result<Vec<u8>,String> {
        let mut events=super::EVENTS.lock().unwrap();
        assert_eq!(*events,["prepare","caps","startup-upload","cases","reclaim","caps"]);
        events.push("encode");
        Ok(HEAP.to_vec())
    }
}
mod gt710_artifacts {
    use super::libbreenix;
    // TRANSPORT
    fn upload_slot_records(resources:Option<&libbreenix::gpu::abi::Caps>, final_slot:bool,
                           extra:&[u8], pictures:&[u8], allocations:&[u8])->Result<(),String> {
        assert!(pictures.is_empty() && allocations.is_empty());
        let mut events=super::EVENTS.lock().unwrap();
        if final_slot {
            assert_eq!(resources.map(|caps|caps.backend),Some(6));
            assert_eq!(extra,super::gt710_heap::HEAP);
            assert_eq!(*events,["prepare","caps","startup-upload","cases","reclaim","caps","encode"]);
            events.push("final-upload");
        } else {
            assert!(resources.is_none() && extra.is_empty());
            assert_eq!(*events,["prepare","caps"]);
            events.push("startup-upload");
        }
        Ok(())
    }
}
struct Category { cases:&'static [()] }
struct Suite { id:&'static str, categories:&'static [Category], finalizer:Option<fn()> }
static SUITE:Suite = Suite{id:"gpu",categories:&[Category{cases:&[(),()]},Category{cases:&[()]}],finalizer:None}
    .with_finalizer(final_upload);
impl Suite {
BUILDER
SETUP
RUN
    fn run_with_finalizer(&self, finalize:impl FnOnce())->! {
        assert_eq!(*EVENTS.lock().unwrap(), ["prepare","caps","startup-upload"]);
        EVENTS.lock().unwrap().extend(["cases","reclaim"]);
        finalize();
        assert_eq!(EVENTS.lock().unwrap().last(),Some(&"final-upload"));
        std::process::exit(0)
    }
}
FINAL
PREPARE
ENTRY
fn main() { producer_main(); }
'''
        entry = item(source, 'fn main()').replace('fn main()', 'fn producer_main()')
        entry = entry.replace('#[cfg(target_arch="x86_64")]', '')
        fixture = fixture.replace('ENTRY', entry).replace('FINAL', item(source, 'fn final_upload()').replace('#[cfg(target_arch="x86_64")]', ''))
        fixture = fixture.replace('PREPARE', item(source, 'fn prepare()').replace('#[cfg(target_arch="x86_64")]', ''))
        fixture = fixture.replace('// TRANSPORT', '\n'.join(item(transport, marker) for marker in (
            'pub fn upload()', 'pub(super) fn upload_slot(', 'pub(super) fn upload_slot_with(')))
        fixture = fixture.replace('BUILDER', item(runner, 'pub const fn with_finalizer('))
        fixture = fixture.replace('SETUP', item(runner, 'pub fn setup('))
        fixture = fixture.replace('RUN', item(runner, 'pub fn run(&self)'))
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / 'entry.rs').write_text(fixture)
            subprocess.run(priority + ['rustc', '--edition=2021', '-Dwarnings', str(path / 'entry.rs'), '-o', str(path / 'entry')], check=True)
            subprocess.run([str(path / 'entry')], check=True)


if __name__ == '__main__': unittest.main()
