"""Neither a reader ahead of the upgrader nor one that did not get in may leave
the upgrader to its 200ms park timeout, and no writer waits for room for its
writes with the lock."""
from pathlib import Path
import unittest
from gt710_gr_live_unwind_test import item
from suite_collection_test import run_rust
ROOT=Path(__file__).resolve().parents[1]
class UpgradeWake(unittest.TestCase):
 def test_last_reader_releases_eligible_upgrader_in_shared_queue(self):
  source=(ROOT/'kernel/src/fs/ext2/mod.rs').read_text()
  drop=item(item(source,'impl Drop for Ext2ReadGuard'),'fn drop(')
  run_rust(self,r'''
use std::{collections::VecDeque,sync::{Mutex,atomic::{AtomicUsize,AtomicBool,Ordering}}};
static READERS:AtomicUsize=AtomicUsize::new(1);static WRITER:AtomicBool=AtomicBool::new(false);
#[derive(Clone,Copy)]enum Kind{Reader,Upgrade}
struct Queue(Mutex<VecDeque<Kind>>);impl Queue{
 fn wake(&self,k:Kind){assert_eq!(READERS.load(Ordering::SeqCst),0,"woke while inner guard remained held");if matches!(k,Kind::Upgrade){WRITER.store(true,Ordering::SeqCst);}}
 fn notify_one(&self){let next=self.0.lock().unwrap().pop_front();if let Some(k)=next{self.wake(k)}}
 fn notify_all(&self){while let Some(k)=self.0.lock().unwrap().pop_front(){self.wake(k)}}
}
struct Inner;impl Drop for Inner{fn drop(&mut self){READERS.fetch_sub(1,Ordering::SeqCst);}}
struct Ext2ReadGuard<'a>{inner:Option<Inner>,waiters:&'a Queue}
impl Drop for Ext2ReadGuard<'_>{@DROP@}
#[test]fn reader_ahead_of_upgrader(){let wake_methods:[fn(&Queue);2]=[Queue::notify_one,Queue::notify_all];assert_eq!(wake_methods.len(),2);for kinds in [[Kind::Reader,Kind::Upgrade],[Kind::Upgrade,Kind::Reader]]{READERS.store(1,Ordering::SeqCst);WRITER.store(false,Ordering::SeqCst);let q=Queue(Mutex::new(VecDeque::from(kinds)));drop(Ext2ReadGuard{inner:Some(Inner),waiters:&q});assert!(WRITER.load(Ordering::SeqCst),"eligible upgrader remains parked until EXT2_LOCK_PARK_TIMEOUT_NS=200000000");}}
'''.replace('@DROP@',drop))
 def test_a_reader_that_did_not_get_in_wakes_an_upgrader_that_saw_its_count(self):
  # spin's try_read counts a reader, looks, and takes the count back. An
  # upgrader whose try falls between the two parks, and no guard is dropped.
  source=(ROOT/'kernel/src/fs/ext2/mod.rs').read_text()
  run_rust(self,r'''
use std::{cell::Cell,rc::Rc};
mod crate_{pub mod task{pub mod thread{#[derive(Clone,Copy)]pub enum ThreadState{BlockedOnIO}pub fn current_kill_pending()->bool{false}}
pub mod waitqueue{use std::cell::Cell;use super::thread::ThreadState;#[allow(dead_code)]pub enum PrepareOutcome{Mismatch,PublishFailed,OutOfMemory,Queued}
#[derive(Default)]pub struct WaitQueue{pub locked:Cell<bool>,pub upgrader_parked:Cell<bool>,pub woken:Cell<usize>}
impl WaitQueue{pub fn notify_all(&self){assert!(!self.locked.get());self.woken.set(self.woken.get()+1);self.upgrader_parked.set(false);}pub fn leave(&self){}
pub fn begin_wait_if(&self,_:ThreadState,_:Option<u64>,cond:impl FnOnce()->bool)->PrepareOutcome{self.locked.set(true);let wait=cond();self.locked.set(false);if wait{PrepareOutcome::Queued}else{PrepareOutcome::Mismatch}}}}}}
use crate_::task;
const EXT2_LOCK_PARK_TIMEOUT_NS:u64=200_000_000;const EXT2_ACQUIRE_KILLED:&str="killed";
fn ext2_now_ns()->u64{0}fn ext2_lock_can_sleep()->bool{true}fn ext2_record_park(_:&str){}
thread_local!{static PARKED:Cell<Option<&'static task::waitqueue::WaitQueue>> =const{Cell::new(None)};static FREE:Cell<bool> =const{Cell::new(false)};}
fn ext2_schedule_current_wait(){PARKED.with(|q|assert!(!q.get().unwrap().upgrader_parked.get(),"both wait for a lock that nobody holds"));FREE.set(true);}
@ACQUIRE@
#[test]fn the_upgrader_is_woken(){
 let q:&'static task::waitqueue::WaitQueue=Box::leak(Box::default());PARKED.set(Some(q));
 let tries=Rc::new(Cell::new(0));let seen=tries.clone();
 let got=ext2_acquire(false,q,"lock",true,||{seen.set(seen.get()+1);if FREE.get(){return Some(7);}if !q.locked.get(){q.upgrader_parked.set(true);}None},||Err("spun"));
 assert_eq!(got,Ok(7));assert!(tries.get()>=3);assert_eq!(q.woken.get(),1,"one wake for the one try outside of the queue's lock");
}
'''.replace('@ACQUIRE@',item(source,'fn ext2_acquire<T>(').replace('crate::task','crate_::task')))
 def test_a_writer_waits_for_room_without_the_guard(self):
  source=(ROOT/'kernel/src/fs/ext2/mod.rs').read_text()
  run_rust(self,r'''
extern crate alloc;use std::{cell::Cell,sync::Arc};
thread_local!{static HELD:Cell<usize> =const{Cell::new(0)};static CROWDED:Cell<usize> =const{Cell::new(0)};static WAITS:Cell<usize> =const{Cell::new(0)};static BROKEN:Cell<bool> =const{Cell::new(false)};}
mod mount_device{pub struct MountDevice;impl MountDevice{pub fn has_room(&self)->bool{super::CROWDED.get()==0}
pub fn close(&self){assert_eq!(super::HELD.get(),1,"a transaction ends without the guard");}
pub fn make_room(&self)->Result<(),()>{assert_eq!(super::HELD.get(),0,"the disk is waited for with the guard");super::WAITS.set(super::WAITS.get()+1);if super::BROKEN.get(){return Err(());}super::CROWDED.set(super::CROWDED.get()-1);Ok(())}}}
struct Ext2Fs{device:Arc<mount_device::MountDevice>}impl Ext2Fs{fn ask_for_freed(&self){}}
struct Custody;fn ext2_kill_custody(_:&())->Custody{Custody}fn readers_first(_:&'static MountSlot){assert_eq!(HELD.get(),0);}
struct MountSlot{fs:(),waiters:()}static SLOT:MountSlot=MountSlot{fs:(),waiters:()};
struct Inner(Option<Ext2Fs>);impl Drop for Inner{fn drop(&mut self){HELD.set(HELD.get()-1);}}
fn ext2_acquire_write(_:bool,_:&(),_:&(),_:&str)->Result<Inner,&'static str>{assert_eq!(HELD.replace(1),0);Ok(Inner(Some(Ext2Fs{device:Arc::new(mount_device::MountDevice)})))}
#[allow(dead_code)]struct Ext2WriteGuard{inner:Option<Inner>,slot:&'static MountSlot,_custody:Custody}
impl Ext2WriteGuard{fn as_ref(&self)->Option<&Ext2Fs>{self.inner.as_ref().unwrap().0.as_ref()}
@FULL@}
@GUARD@
#[test]fn it_waits_without(){
 for (crowded,broken,waits,left) in [(0,false,0,0),(1,false,1,0),(3,false,3,0),(1,true,1,1)]{
  CROWDED.set(crowded);BROKEN.set(broken);WAITS.set(0);
  let guard=write_guard(&SLOT,true,"lock").unwrap();
  assert_eq!((HELD.get(),WAITS.get(),CROWDED.get()),(1,waits,left));drop(guard);
 }
}
'''.replace('@FULL@',item(source,'fn full(')).replace('@GUARD@',item(source,'fn write_guard(')))
 def test_a_writer_that_comes_back_lets_the_readers_go_first_that_wait(self):
  source=(ROOT/'kernel/src/fs/ext2/mod.rs').read_text()
  run_rust(self,r'''
use std::sync::atomic::{AtomicU64,AtomicUsize,Ordering};
mod crate_{pub mod task{pub mod thread{pub enum ThreadState{BlockedOnIO}}
pub mod waitqueue{use super::thread::ThreadState;#[allow(dead_code)]pub enum PrepareOutcome{Mismatch,PublishFailed,OutOfMemory,Queued}
pub struct WaitQueue;impl WaitQueue{pub fn leave(&self){}
pub fn begin_wait_if(&self,_:ThreadState,_:Option<u64>,cond:impl FnOnce()->bool)->PrepareOutcome{if cond(){PrepareOutcome::Queued}else{PrepareOutcome::Mismatch}}}}}}
struct Lock(AtomicUsize);impl Lock{fn try_read(&self)->Option<()>{self.0.fetch_update(Ordering::SeqCst,Ordering::SeqCst,|n|n.checked_sub(1)).is_err().then_some(())}}
struct MountSlot{fs:Lock,waiters:crate_::task::waitqueue::WaitQueue,readers:AtomicUsize,read_name:&'static str}
static SLOT:MountSlot=MountSlot{fs:Lock(AtomicUsize::new(0)),waiters:crate_::task::waitqueue::WaitQueue,readers:AtomicUsize::new(0),read_name:"read"};
static NOW:AtomicU64=AtomicU64::new(0);static PARKS:AtomicUsize=AtomicUsize::new(0);static STAYS:AtomicUsize=AtomicUsize::new(0);
fn ext2_now_ns()->u64{NOW.load(Ordering::SeqCst)}fn ext2_lock_can_sleep()->bool{true}
// Each park takes 10 us, and one reader has had its turn after it.
fn ext2_schedule_current_wait(){NOW.fetch_add(10_000,Ordering::SeqCst);PARKS.fetch_add(1,Ordering::SeqCst);if STAYS.load(Ordering::SeqCst)==0{SLOT.readers.fetch_sub(1,Ordering::SeqCst);}}
struct Custody;fn ext2_kill_custody(_:&crate_::task::waitqueue::WaitQueue)->Custody{Custody}
#[allow(dead_code)]struct Ext2ReadGuard{inner:Option<()>,waiters:&'static crate_::task::waitqueue::WaitQueue,_custody:Custody}
fn ext2_spin_wait<T>(_:bool,_:&str,_:impl FnMut()->Option<T>)->Result<T,&'static str>{Err("spun")}
// How many readers it finds counted after each try that did not get in.
fn ext2_acquire<T>(_:bool,_:&crate_::task::waitqueue::WaitQueue,_:&str,_:bool,mut f:impl FnMut()->Option<T>,_:impl FnOnce()->Result<T,&'static str>)->Result<T,&'static str>{
 loop{if let Some(v)=f(){return Ok(v);}assert_eq!(SLOT.readers.load(Ordering::SeqCst),1,"a reader that waits is counted once");}}
@WAITING@
@NEW@
@DROP@
@READ@
@FIRST@
#[test]fn turns(){
 for tries in [0,1,5]{SLOT.fs.0.store(tries,Ordering::SeqCst);drop(read_slot(&SLOT).unwrap());assert_eq!(SLOT.readers.load(Ordering::SeqCst),0);}
 for readers in [0,1,3]{PARKS.store(0,Ordering::SeqCst);SLOT.readers.store(readers,Ordering::SeqCst);readers_first(&SLOT);assert_eq!((PARKS.load(Ordering::SeqCst),SLOT.readers.load(Ordering::SeqCst)),(readers,0));}
 // One that does not come does not keep the writer.
 STAYS.store(1,Ordering::SeqCst);SLOT.readers.store(1,Ordering::SeqCst);let before=ext2_now_ns();readers_first(&SLOT);assert!(ext2_now_ns()-before<=1_010_000);
}
'''.replace('@WAITING@',"struct WaitingReader(&'static AtomicUsize);").replace('@NEW@',item(source,'impl WaitingReader')).replace('@DROP@',item(source,'impl Drop for WaitingReader'))
   .replace('@READ@',item(source,'fn read_slot(')).replace('@FIRST@',item(source,'fn readers_first(').replace('crate::task','crate_::task')))
if __name__=='__main__':unittest.main()
