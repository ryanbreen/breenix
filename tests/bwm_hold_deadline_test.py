"""Execute the response-hold wait and shared descriptor park against a tick model."""
import os
from pathlib import Path
import unittest
from gt710_gr_live_unwind_test import item
import gt710_receipt_timing_test as timing
source = timing.source
ROOT = Path(__file__).resolve().parents[1]

class HoldDeadline(unittest.TestCase):
    run_fixture = timing.ReceiptTiming.run_fixture

    def test_hold_deadline_is_not_rounded_to_a_scheduler_tick(self):
        wake_path = 'userspace/programs/src/bwm/wake.rs'
        wake_source = source(wake_path)
        if os.environ.get('BREENIX_RECEIPT_SOURCE_REV'):
            # Preserve the historical checkout-free regression comparison.
            wake = 'mod wake { ' + wake_source.replace('//!', '//') + ' }'
        else:
            wake = f'#[path = "{ROOT / wake_path}"] mod wake;'
        precise = 'wait_ns' in wake_source
        call = 'wake::wait_ns(ms, now, Some(deadline))' if precise else 'Some(ms as u64 * 1_000_000)'
        fixture = '''
WAKE
#[test]fn hold_uses_exact_monotonic_remaining_time(){
 for offset in [0,1,999_999] {
  let now=1_000_000_000+offset;let deadline=now+1_200_000;
  let ms=wake::timeout(false,false,80_000_000_000,now,
   wake::Deadlines{presentation:Some(deadline),..Default::default()});
  assert_eq!(CALL,Some(1_200_000),"hold consumed dispatch guard through millisecond rounding");
 }
}
'''.replace('WAKE',wake).replace('CALL',call)
        self.run_fixture('#![allow(dead_code)]\n'+fixture)
        bwm = source('userspace/programs/src/bwm.rs')
        self.assertIn('io::poll_ns(self.fds', bwm)
        self.assertIn('let clock_hold = hold.into_iter().chain(clock_pace.deadline()).min()', bwm)
        self.assertIn('wake::wait_ns(timeout, pacing_ns(), clock_hold)', bwm)
        self.assertNotIn('let monotonic_ns = monotonic_ms()', bwm)

    def test_descriptor_park_arms_the_exact_deadline_and_accepts_early_readiness(self):
        multiplex = source('kernel/src/syscall/multiplex.rs')
        park = item(multiplex, '    pub(super) fn park(') + item(multiplex, '    fn park_registered(')
        fixture = r'''
#![allow(dead_code)] // Park has an ARM-only address-space restore branch.
use std::cell::{Cell,RefCell};
thread_local!{static NOW:Cell<u64>=const{Cell::new(1_000_999_999)};static DUE:Cell<u64>=const{Cell::new(u64::MAX)};static SCHED:RefCell<task::scheduler::Scheduler>=RefCell::new(task::scheduler::Scheduler{thread:task::scheduler::Thread{state:task::thread::ThreadState::Ready,blocked_in_syscall:false,wake_time_ns:None}});}
mod task{
 pub mod thread{#[derive(PartialEq,Eq)]pub enum ThreadState{BlockedOnIO,Ready}
  pub struct Signals;
  impl Signals{pub fn wait_to_be_told(&self,_:u64){}}
  pub fn current_thread_signals()->Option<&'static Signals>{None}}
 pub mod scheduler{
  pub struct Thread{pub state:super::thread::ThreadState,pub blocked_in_syscall:bool,pub wake_time_ns:Option<u64>}
  impl Thread{pub fn set_ready(&mut self){self.state=super::thread::ThreadState::Ready;}}
  pub struct Scheduler{pub thread:Thread}
  // The scheduler sets the timer for the earliest deadline as it releases its queue.
  impl Scheduler{pub fn block_current_for_io_with_timeout(&mut self,d:Option<u64>){self.thread.state=super::thread::ThreadState::BlockedOnIO;self.thread.wake_time_ns=d;crate::DUE.with(|v|v.set(d.unwrap_or(u64::MAX)));}
   pub fn wake_expired_timers(&mut self){if self.thread.wake_time_ns.is_some_and(|d|crate::NOW.with(|n|n.get())>=d){self.thread.state=super::thread::ThreadState::Ready;}}
   pub fn current_thread_mut(&mut self)->Option<&mut Thread>{Some(&mut self.thread)}}
  pub fn with_current<R>(f:impl FnOnce(&mut Scheduler)->R)->Option<R>{Some(crate::SCHED.with(|s|f(&mut s.borrow_mut())))}
  pub fn yield_current(){}
 }
}
mod per_cpu{pub fn preemption_release(){}pub fn preemption_hold(){}}
fn arch_halt_while_blocked(){let due=DUE.with(Cell::get);NOW.with(|n|n.set(due.min(1_005_000_000)));}
fn check_signals_for_wait()->Option<()>{None}
mod handlers{pub fn poll_ensure_address_space(){}}
mod signalfd{pub fn waiting(_:u64)->(u64,u64){(0,0)}pub fn pass_on(_:u64,_:u64){}}
mod multiplex{
 struct WallClockWait;
 impl WallClockWait{fn moved(&self)->bool{false}}
 // No signalfd and no timerfd is waited for.
 struct Asked{signals:u64,due:u64,wall_clock:Option<WallClockWait>}
 const ENOMEM: i32 = 12;
 fn now()->u64{crate::NOW.with(|n|n.get())}
 pub struct WaitSet{pub notified:bool,pub woken:bool}
 impl WaitSet{fn register(&self)->bool{true}fn still_registered(&self)->bool{!self.woken}fn outdated(&self)->bool{false}fn unregister(&self){}
  fn asked(&self)->Asked{Asked{signals:0,due:u64::MAX,wall_clock:None}} PARK }
}
#[test]fn exact_wake_precedes_the_tick(){
 let deadline=1_002_199_999;
 multiplex::WaitSet{notified:true,woken:false}.park(deadline,||false).unwrap();
 assert_eq!(NOW.with(Cell::get),deadline,"descriptor timeout waited for the 5ms tick");
}
#[test]fn readiness_does_not_sleep(){
 NOW.with(|n|n.set(1_000_999_999));
 // Ready at the last look, or woken between it and the sleep.
 for (woken,ready) in [(false,true),(true,false)] {
  multiplex::WaitSet{notified:true,woken}.park(1_002_199_999,||ready).unwrap();
  assert_eq!(NOW.with(Cell::get),1_000_999_999);
 }
}
'''.replace('PARK',park)
        self.run_fixture(fixture)

if __name__ == '__main__':
    unittest.main()
