"""Exercise live DMA ownership through moves, retention and final release."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class DmaOwner(unittest.TestCase):
    def test_live_owner_follows_the_allocation(self):
        source = (ROOT / 'kernel/src/gpu/dma_owner.rs').read_text()
        report = (ROOT / 'kernel/src/fs/procfs/report.rs').read_text()
        harness = r'''
#![feature(allocator_api)]
extern crate alloc;
extern crate self as spin;
pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
 pub const fn new(v:T)->Self {Self(std::sync::Mutex::new(v))}
 pub fn lock(&self)->std::sync::MutexGuard<'_,T>{self.0.lock().unwrap()}
}
mod irq_safe_mutex { pub use crate::Mutex as IrqSafeMutex; }
mod fs { pub mod procfs { #[allow(dead_code)] pub mod report { REPORT } } }
mod owner { SOURCE }
// The frames report's gpu-dma rows, written as the kernel writes them: into a
// frames slot's scratch room (fs/procfs/report.rs).
mod owner_census {
 pub fn census()->String{
  let mut room=vec![std::mem::MaybeUninit::uninit();crate::fs::procfs::report::FRAMES_SCRATCH];
  let mut text=String::new();
  crate::owner::write_census(&mut text,&mut crate::fs::procfs::report::Scratch::new(&mut room)).unwrap();
  text
 }
}
use owner_census as owner_text;
mod owner_api { pub use crate::owner::{Allocation, release_spare}; pub use crate::owner_text::census; }
fn main() {
 use owner_api as owner;
 let a=owner::Allocation::new(8013,"Pages").unwrap();
 a.identify("native-resource",731,27);
 let b=owner::Allocation::new(17,"GR-channel").unwrap();
 b.identify("GR-channel",0,1);
 let s=owner::census();
 assert!(s.contains("pages=8030 allocations=2"),"{s}");
 assert!(s.contains("owner=native-resource resource=731 context=27 pages=8013"),"{s}");
 assert!(s.contains("owner=GR-channel resource=0 context=1 pages=17"),"{s}");
 assert!(s.contains("site="),"allocation caller missing: {s}");
 let retained=std::mem::ManuallyDrop::new(a);
 drop(b);
 assert!(owner::census().contains("pages=8013 allocations=1"));
 // A failed hardware drain retains this guard just as it retains the pages.
 let mut moved=retained;
 unsafe {std::mem::ManuallyDrop::drop(&mut moved)};
 assert!(owner::census().contains("pages=0 allocations=0"));
 // gpu.md's bounded-validation case snapshots 16 MiB in individual pages,
 // while the native channel and runner already own allocations.
 let mut live=Vec::new();
 for _ in 0..4097 {live.push(owner::Allocation::new(1,"stream-snapshot").expect("diagnostic metadata refused the contract's stream"));}
 let census=owner::census();
 assert!(census.lines().count()<=4097,"owner census is not bounded");
 let n=live.len();drop(live.pop());
 live.push(owner::Allocation::new(2,"reused").unwrap());
 assert!(owner::census().contains(&format!("pages={} allocations={}",n+1,n)));
 drop(live);
 assert!(owner::census().contains("pages=0 allocations=0"));
 // Op 6 gives the room back; the registry still records and releases after it.
 assert!(owner::release_spare());
 let c=owner::Allocation::new(3,"after-release").unwrap();
 assert!(owner::census().contains("pages=3 allocations=1"));
 drop(c);
 assert!(owner::census().contains("pages=0 allocations=0"));
}
'''.replace('REPORT', report).replace('SOURCE', source)
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            (p / 'owner.rs').write_text(harness)
            subprocess.run(priority + ['rustc', '--edition=2021', '-Dwarnings', str(p / 'owner.rs'), '-o', str(p / 'owner')], check=True)
            subprocess.run([str(p / 'owner')], check=True)


if __name__ == '__main__':
    unittest.main()
