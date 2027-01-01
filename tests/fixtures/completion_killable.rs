// Execute the production completion and signal state on a host thread.
// Only scheduling, IRQ masking, slab storage and unrelated timers are fakes.
#![feature(allocator_api)]
#![allow(dead_code)] // Production modules expose APIs outside this scoped check.
extern crate alloc;
use std::cell::RefCell;

mod memory {
    pub mod slab {
        pub struct Slab;
        impl Slab { pub fn alloc(&self) -> Option<*mut u8> { None } }
        pub static SIGNAL_HANDLERS_SLAB: Slab = Slab;
        pub struct SlabBox<T>(Box<T>);
        impl<T> SlabBox<T> {
            pub fn from_box(value: Box<T>) -> Self { Self(value) }
            pub unsafe fn from_slab(_: *mut T, _: &Slab) -> Self { unreachable!() }
        }
        impl<T> std::ops::Deref for SlabBox<T> {
            type Target = T;
            fn deref(&self) -> &T { &self.0 }
        }
        impl<T> std::ops::DerefMut for SlabBox<T> {
            fn deref_mut(&mut self) -> &mut T { &mut self.0 }
        }
        impl SlabBox<crate::signal::types::SignalTable> {
            // Production's copy is fallible (E1-13); this host stand-in is not.
            pub fn try_clone(&self) -> Result<Self, std::alloc::AllocError> {
                // SignalTable contains only two arrays of Copy ABI records.
                Ok(Self(Box::new(unsafe { std::ptr::read(&**self) })))
            }
        }
    }
}
extern crate self as spin;
#[derive(Default)] pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> { self.0.try_lock().ok() }
}
/// `spin::Once`, for the addresses that a debugger watches: nobody has one here.
pub struct Once<T>(std::sync::OnceLock<T>);
impl<T> Default for Once<T> { fn default() -> Self { Self(std::sync::OnceLock::new()) } }
impl<T> Once<T> {
    pub fn call_once(&self, make: impl FnOnce() -> T) -> &T { self.0.get_or_init(make) }
    pub fn get(&self) -> Option<&T> { self.0.get() }
}
mod ipc { pub mod fd { pub struct FdTableRef; } }
mod time {
    pub fn get_monotonic_time_ns() -> (u64,u64) {
        let now=crate::NOW.fetch_add(1_000_000, std::sync::atomic::Ordering::Relaxed);
        (now/1_000_000_000, now%1_000_000_000)
    }
    pub mod tsc {
        pub fn read_tsc() -> u64 { crate::NOW.load(crate::Ordering::Relaxed) }
        pub fn frequency_hz() -> u64 { 1_000_000_000 }
    }
}
mod process {
    #[path = "@ROOT@/kernel/src/process/capability.rs"] pub mod capability;
    pub mod seccomp {
        // No thread of this check has a seccomp filter.
        #[derive(Default)] pub struct EntryHook;
        impl EntryHook { pub fn for_child(&self) -> Self { Self } }
    }
    pub mod ptrace {
        // Nor a debugger.
        pub mod watch {
            #[cfg(target_arch = "x86_64")] pub const QUIET: u64 = 0xffff_0ff0;
            #[cfg(target_arch = "x86_64")] pub const STEP: u64 = 1 << 14;
            pub struct Watch;
            impl Watch {
                pub fn any(&self) -> bool { false }
                pub fn clear(&self) {}
            }
        }
    }
}
mod signal {
    #[path = "@ROOT@/kernel/src/signal/constants.rs"] pub mod constants;
    #[path = "@ROOT@/kernel/src/signal/timer_signal.rs"] mod timer_signal;
    pub mod timers {
        pub use super::timer_signal::TimerSignal;
        pub const SI_TIMER: i32 = -2;
        #[derive(Default)] pub struct PosixTimers;
        impl PosixTimers {
            pub fn take_next_due(&self, _: &super::types::ThreadSignals)
                -> Option<(u32, super::types::SigInfo, bool, std::sync::Arc<TimerSignal>)> { None }
            pub fn try_disarm_all(&self) {}
            pub fn is_active(&self) -> bool { false }
        }
    }
    #[path = "@ROOT@/kernel/src/signal/types.rs"] pub mod types;
    pub use types::ThreadSignals;
}

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
static PREEMPT:AtomicU32=AtomicU32::new(1);
static NOW:AtomicU64=AtomicU64::new(0);
static BLOCKS:AtomicU32=AtomicU32::new(0);
static STAGE:AtomicU32=AtomicU32::new(0);
/// A kill left pending on the thread, and the kill-custody sections it is in:
/// one, its syscall's.
static KILLED:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
static SECTIONS:AtomicU32=AtomicU32::new(1);
static IRQ_MASKED:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
thread_local! {
    static SIGNALS:RefCell<signal::types::SignalState>=RefCell::new(signal::types::SignalState::new());
    static CURRENT:RefCell<task::scheduler::Scheduler>=RefCell::new(task::scheduler::Scheduler::new());
}
fn send_kill() { send(signal::constants::SIGKILL); }
fn send(signal:u32) {
    SIGNALS.with(|state| {
        let state=state.borrow();
        assert!(state.thread.post_sent(signal,42,0,true));
        assert_eq!(state.thread.mirror.pending(),0,"kill must use the uncollected sender path");
    });
}
pub fn arch_without_interrupts<R>(f:impl FnOnce()->R)->R {
    let masked=IRQ_MASKED.swap(true,Ordering::Relaxed);
    let result=f();
    IRQ_MASKED.store(masked,Ordering::Relaxed);
    result
}
mod per_cpu {
    pub fn context_count()->u32 { crate::PREEMPT.load(crate::Ordering::Relaxed) }
    pub fn preemption_hold() { crate::PREEMPT.fetch_add(1,crate::Ordering::Relaxed); }
    pub fn preemption_release() {
        assert_eq!(crate::PREEMPT.fetch_sub(1,crate::Ordering::Relaxed),1);
        if crate::STAGE.load(crate::Ordering::Relaxed)==2 { crate::send_kill(); }
    }
    pub fn cpu_id()->usize { 0 }
    pub fn current_thread()->Option<crate::task::thread::Thread> {
        assert!(crate::IRQ_MASKED.load(crate::Ordering::Relaxed));
        Some(crate::task::thread::Thread::new())
    }
}
extern crate self as x86_64;
pub mod instructions { pub mod interrupts {
    pub fn without_interrupts<R>(f:impl FnOnce()->R)->R { crate::arch_without_interrupts(f) }
    pub fn disable() { crate::IRQ_MASKED.store(true,crate::Ordering::Relaxed); }
    pub fn enable_and_hlt() { panic!("syscall wait must not use idle's halt"); }
} }
mod arch_impl {
    pub mod x86_64 {
        #[path = "@ROOT@/kernel/src/arch_impl/x86_64/breakpoint.rs"]
        pub mod breakpoint;
    }
}

mod task {
    pub mod park {
        pub enum IoContext { Sleepable, EarlyBoot }
        #[derive(PartialEq)]
        pub enum ParkContext { Sleepable }
        pub fn context() -> ParkContext { ParkContext::Sleepable }
        pub fn io_context() -> Result<IoContext, ()> { Ok(IoContext::Sleepable) }
        pub fn release_baseline() { crate::per_cpu::preemption_release(); }
        pub fn retake_baseline(_: ()) { crate::per_cpu::preemption_hold(); }
    }
    #[path = "@ROOT@/kernel/src/task/completion.rs"] pub mod completion;
    pub mod thread {
        pub struct KillCustody;
        impl KillCustody {
            pub fn try_enter()->Option<Self> { crate::SECTIONS.fetch_add(1,crate::Ordering::Relaxed); Some(Self) }
        }
        impl Drop for KillCustody {
            fn drop(&mut self) { crate::SECTIONS.fetch_sub(1,crate::Ordering::Relaxed); }
        }
        #[derive(Clone,Copy,Debug,PartialEq)] pub enum ThreadState { Running, Ready, BlockedOnIO }
        pub struct Thread {
            pub state:ThreadState,
            pub blocked_in_syscall:bool,
            pub uninterruptible_io:bool,
            pub wake_time_ns:Option<u64>,
            pub signals:std::sync::Arc<crate::signal::types::ThreadSignals>,
        }
        impl Thread {
            pub fn new()->Self {
                Self { state:ThreadState::Running,blocked_in_syscall:false,uninterruptible_io:false,
                    wake_time_ns:None,signals:crate::SIGNALS.with(|s|s.borrow().thread.clone()) }
            }
            pub fn set_running(&mut self) { self.state=ThreadState::Running; }
            pub fn needs_user_return_check(&self)->bool { self.signals.needs_return_check() }
        }
    }
    pub mod scheduler {
        pub mod pressure {
            /// The time that the kernel waits for a disk, which nobody counts here.
            pub enum Delay { Disk }
            pub struct Stall;
            impl Stall { pub fn new(_:Delay)->Self { Self } }
        }
        pub struct Scheduler { pub thread:super::thread::Thread }
        impl Scheduler {
            pub fn new()->Self { Self { thread:super::thread::Thread::new() } }
            pub fn current_thread_mut(&mut self)->Option<&mut super::thread::Thread> { Some(&mut self.thread) }
            pub fn idle_thread(&self)->u64 { 0 }
            pub fn block_current_for_io_with_timeout(&mut self,deadline:Option<u64>) {
                assert_eq!(crate::PREEMPT.load(crate::Ordering::Relaxed),0);
                // Production refuses this block (`Thread::must_not_sleep`), and the wait spins.
                assert!(!crate::KILLED.load(crate::Ordering::Relaxed) || crate::SECTIONS.load(crate::Ordering::Relaxed)>1,
                    "a killed thread outside a section cannot sleep");
                self.thread.state=super::thread::ThreadState::BlockedOnIO;
                self.thread.blocked_in_syscall=true;
                self.thread.wake_time_ns=deadline;
                crate::BLOCKS.fetch_add(1,crate::Ordering::Relaxed);
            }
        }
        pub fn current_thread_id()->Option<u64> { Some(1) }
        pub fn with_current<R>(f:impl FnOnce(&mut Scheduler)->R)->Option<R> {
            // Stages 5 and 6: another processor records the signal, finds this thread
            // running, and lets the lock go to it.
            match crate::STAGE.load(crate::Ordering::Relaxed) {
                5 => crate::send_kill(),
                6 => crate::send(crate::signal::constants::SIGTERM),
                _ => {}
            }
            if crate::STAGE.load(crate::Ordering::Relaxed)>=5 { crate::STAGE.store(0,crate::Ordering::Relaxed); }
            crate::CURRENT.with(|s|Some(f(&mut s.borrow_mut())))
        }
        pub fn isr_unblock_for_io(tid:u64) { assert_eq!(tid,1); }
        pub fn kick_cpu_x86(cpu:usize) { assert_eq!(cpu,0); }
    }
    pub mod waitqueue {
        pub fn halt_blocked_current() {
            crate::CURRENT.with(|s| {
                let s=s.borrow();
                assert_eq!(s.thread.state,super::thread::ThreadState::BlockedOnIO);
                // Stage 4 runs the AHCI recorder's uninterruptible wait.
                assert_eq!(s.thread.uninterruptible_io,crate::STAGE.load(crate::Ordering::Relaxed)==4,
                    "killable wait hid itself from the sender wake");
            });
            if crate::STAGE.load(crate::Ordering::Relaxed)==3 { crate::send_kill(); }
            else { crate::COMPLETION.complete(1); }
        }
    }
}
mod syscall {
    #[path = "@ROOT@/kernel/src/syscall/errno.rs"] pub mod errno;
    @CHECK_SIGNALS@
    @FATAL_SIGNAL@
    @WAIT_SIGNALS@
}
static COMPLETION:task::completion::Completion=task::completion::Completion::new();
fn check_exit(expected:Result<bool,i32>,blocks:u32) {
    check_wait(COMPLETION.wait_timeout_killable(1,1_000_000_000),expected,blocks);
}
fn check_wait(ended:Result<bool,i32>,expected:Result<bool,i32>,blocks:u32) {
    assert_eq!(ended,expected);
    assert_eq!(COMPLETION.waiter_tid(),0,"wait left its registration behind");
    assert_eq!(PREEMPT.load(Ordering::Relaxed),1,"syscall preemption was not restored");
    assert_eq!(BLOCKS.load(Ordering::Relaxed),blocks);
    CURRENT.with(|s| {
        let s=s.borrow();
        assert_eq!(s.thread.state,task::thread::ThreadState::Running);
        assert!(!s.thread.blocked_in_syscall);
        assert!(!s.thread.uninterruptible_io);
    });
    // Reuse the very same completion after retiring the signal.
    SIGNALS.with(|s| *s.borrow_mut()=signal::types::SignalState::new());
    COMPLETION.reset();
    STAGE.store(0,Ordering::Relaxed);
    COMPLETION.complete(2);
    assert_eq!(COMPLETION.wait_timeout_killable(2,1_000_000_000),Ok(true));
}
#[test]
fn row_pending_sigkill_interrupts_before_sleep() {
    SIGNALS.with(|s|s.borrow_mut().set_pending(signal::constants::SIGKILL));
    check_exit(Err(4),0);
}
#[test]
fn uncollected_sigkill_interrupts_before_sleep() {
    send_kill();
    check_exit(Err(4),0);
}
#[test]
fn sigkill_between_preemption_release_and_block_interrupts() {
    STAGE.store(2,Ordering::Relaxed);
    check_exit(Err(4),0);
}
#[test]
fn sigkill_recorded_as_the_wait_takes_the_lock_interrupts() {
    STAGE.store(5,Ordering::Relaxed);
    check_exit(Err(4),0);
}
#[test]
fn a_signal_recorded_as_an_interruptible_wait_takes_the_lock_interrupts() {
    STAGE.store(6,Ordering::Relaxed);
    check_wait(COMPLETION.wait_timeout(1,1_000_000_000),Err(4),0);
}
#[test]
fn sigkill_after_block_interrupts_and_retires_waiter() {
    STAGE.store(3,Ordering::Relaxed);
    check_exit(Err(4),1);
}
#[test]
fn sigterm_does_not_interrupt_a_killable_completion() {
    SIGNALS.with(|s|s.borrow_mut().set_pending(signal::constants::SIGTERM));
    check_exit(Ok(true),1);
}
// The AHCI command recorder's observed wait (drivers/ahci/command_ring.rs):
// its observer sees each boundary and supplies no decision.
fn stages(observed:&RefCell<String>)->impl Fn(task::completion::WaitStage)+'_ {
    move |stage| observed.borrow_mut().push(match stage {
        task::completion::WaitStage::Park=>'P',
        task::completion::WaitStage::Wake=>'W',
        task::completion::WaitStage::Recheck=>'R',
    })
}
#[test]
fn observed_uninterruptible_wait_records_its_boundaries_without_deciding() {
    STAGE.store(4,Ordering::Relaxed);
    let observed=RefCell::new(String::new());
    assert_eq!(COMPLETION.wait_timeout_uninterruptible_observed(1,1_000_000_000,stages(&observed)),Ok(true));
    assert_eq!(*observed.borrow(),"RPRWR","park, wake and both rechecks in order");
    assert_eq!(COMPLETION.waiter_tid(),0,"wait left its registration behind");
    assert_eq!(PREEMPT.load(Ordering::Relaxed),1,"preemption was not restored");
    assert_eq!(BLOCKS.load(Ordering::Relaxed),1);
    CURRENT.with(|s| assert_eq!(s.borrow().thread.state,task::thread::ThreadState::Running));
    // A completion that already landed is seen by the first recheck alone.
    COMPLETION.reset();
    COMPLETION.complete(2);
    observed.borrow_mut().clear();
    assert_eq!(COMPLETION.wait_timeout_uninterruptible_observed(2,1_000_000_000,stages(&observed)),Ok(true));
    assert_eq!(*observed.borrow(),"R");
    assert_eq!(BLOCKS.load(Ordering::Relaxed),1,"a landed completion blocked");
    // The same wait without an observer reaches the same outcome by the same path.
    COMPLETION.reset();
    assert_eq!(COMPLETION.wait_timeout_uninterruptible(1,1_000_000_000),Ok(true));
    assert_eq!(BLOCKS.load(Ordering::Relaxed),2);
    assert_eq!(COMPLETION.waiter_tid(),0);
}
#[test]
fn a_killed_uninterruptible_wait_sleeps_until_its_request_is_done() {
    STAGE.store(4,Ordering::Relaxed);
    KILLED.store(true,Ordering::Relaxed);
    send_kill();
    assert_eq!(COMPLETION.wait_timeout_uninterruptible(1,1_000_000_000),Ok(true));
    assert_eq!(BLOCKS.load(Ordering::Relaxed),1);
    assert_eq!(SECTIONS.load(Ordering::Relaxed),1,"the wait's section ends with it");
    assert_eq!(PREEMPT.load(Ordering::Relaxed),1,"preemption was not restored");
}
