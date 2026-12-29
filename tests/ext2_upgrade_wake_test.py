"""Neither a reader ahead of the upgrader nor one that did not get in may leave
the upgrader to its 200ms park timeout."""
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
if __name__=='__main__':unittest.main()
