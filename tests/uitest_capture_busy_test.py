"""Run the production capture and BreenGL readback callers at a forced busy present."""
from pathlib import Path
import os
import subprocess
import unittest

from gt710_gr_live_unwind_test import item
from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


def source(path):
    old = os.environ.get('UITEST_OLD_COMMIT')
    return subprocess.check_output(['git', 'show', f'{old}:{path}'], cwd=ROOT, text=True) if old else (ROOT / path).read_text()


class CaptureBusy(unittest.TestCase):
    def test_capture_waits_for_completion_without_resetting_deadline(self):
        from ui_host_check import run
        self.assertEqual(run("uitest_capture_busy"), 0)

    def test_production_completion_descriptor_retains_wake(self):
        events = source('kernel/src/window/events.rs')
        completion = events[events.index('static COMPLETIONS:'):]
        scene = source('kernel/src/window/scene.rs')
        release = item(scene, 'impl Drop for Admission')
        code = r'''
#![feature(allocator_api)]
use std::sync::Arc;
pub mod spin {pub struct Once<T>(std::sync::OnceLock<T>);impl<T> Once<T>{pub const fn new()->Self{Self(std::sync::OnceLock::new())}pub fn get(&self)->Option<&T>{self.0.get()}pub fn call_once(&self,f:impl FnOnce()->T)->&T{self.0.get_or_init(f)}}impl<T> Default for Once<T>{fn default()->Self{Self::new()}}}
pub mod breengel_abi {pub mod errno {pub const EPERM:i32=1;pub const ENOMEM:i32=12;pub const EINVAL:i32=22;pub const EFAULT:i32=14;}}
// The live claim's grant is 4; grant 5 belongs to a claim that has ended.
pub mod readers {pub fn grant_live(grant:u64)->bool{grant==4}}
pub struct WaitQueueHead(std::sync::atomic::AtomicUsize);
impl Default for WaitQueueHead{fn default()->Self{Self::new()}}
impl WaitQueueHead {pub fn new()->Self{Self(std::sync::atomic::AtomicUsize::new(0))}pub fn wake_up(&self){assert!(!REGISTRY.lock().unwrap().present.busy);self.0.fetch_add(1,std::sync::atomic::Ordering::Relaxed);}}
pub mod ipc {
 pub mod poll {pub mod events {pub const POLLIN:i16=1;pub const POLLHUP:i16=16;}}
 pub mod object {pub trait IpcFile {fn as_any(&self)->&dyn core::any::Any;fn fill_stat(&self,st:&mut crate::syscall::fs::Stat);fn poll_events(&self)->i16;fn poll_queue(&self)->Option<std::sync::Arc<crate::WaitQueueHead>>;fn changes(&self)->Option<(u64,u64)>;fn read(&self,buf:u64,count:usize)->Result<u64,u64>;}}
}
pub mod syscall {pub mod fs {pub struct Stat{pub st_mode:u32,pub st_nlink:u32,pub st_blksize:u32}}pub mod userptr {pub fn copy_to_user(dst:*mut u64,src:&u64)->Result<(),u64>{if dst.is_null(){Err(14)}else{unsafe{dst.write(*src)};Ok(())}}}}
struct Present{busy:bool}impl Present{fn request_full(&mut self){}}
struct Registry{present:Present}
static REGISTRY:std::sync::Mutex<Registry>=std::sync::Mutex::new(Registry{present:Present{busy:false}});
mod events {
 use super::*;
 COMPLETION
}
struct Admission{serial:u64}
RELEASE
#[test]fn completion_is_level_triggered_after_busy_clears(){
 use ipc::object::IpcFile;
 let file=events::PresentationFile::new(0).unwrap();
 assert_eq!(file.poll_events(),0);
 REGISTRY.lock().unwrap().present.busy=true;
 let admission=Admission{serial:7};
 assert_eq!(file.poll_events(),0);
 drop(admission);
 // Finish before ppoll registers: the generation retains readiness.
 assert_eq!(file.poll_events(),1);
 assert_eq!(file.poll_queue().unwrap().0.load(std::sync::atomic::Ordering::Relaxed),1);
 assert_eq!(file.read(0,8),Err(14));assert_eq!(file.poll_events(),1);
 let mut generation=0u64;assert_eq!(file.read(&mut generation as *mut u64 as u64,8),Ok(8));
 assert_eq!(generation,1);assert_eq!(file.poll_events(),0);
 // Releasing a failed admission is also a reason to recheck, not a pixel result.
 REGISTRY.lock().unwrap().present.busy=true;drop(Admission{serial:0});
 assert_eq!(file.poll_events(),1);
}
#[test]fn descriptor_lives_only_with_the_claim_it_was_opened_through(){
 use ipc::object::IpcFile;
 // #4279: a compositor that is not root opened these through claims 4 (live) and 5 (ended).
 let live=events::PresentationFile::new(4).unwrap();
 let ended=events::PresentationFile::new(5).unwrap();
 let mut generation=0u64;
 assert_eq!(live.read(&mut generation as *mut u64 as u64,8),Ok(8));
 assert_eq!(ended.read(&mut generation as *mut u64 as u64,8),Err(1));
 assert_eq!(ended.read(0,4),Err(1));
 assert_eq!(ended.poll_events(),16);
 assert_ne!(live.poll_events(),16);
}
'''
        code = code.replace('COMPLETION', completion).replace('RELEASE', release.replace('REGISTRY.lock()', 'REGISTRY.lock().unwrap()').replace('super::events::completed()', 'events::completed()'))
        run_rust(self, code)


if __name__ == '__main__':
    unittest.main()
