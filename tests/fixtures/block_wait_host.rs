//! Deterministic scheduler hooks for the production block admission queue.
//! A sleep runs another thread's scripted action and requires a wake before
//! returning to the driver. Each simulated thread has its own park word.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    static TID: Cell<u64> = const { Cell::new(1) };
    static IRQS: Cell<bool> = const { Cell::new(true) };
    static ON_SLEEP: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

pub fn during_sleep<R>(action: impl FnOnce() + 'static, wait: impl FnOnce() -> R) -> R {
    let previous = ON_SLEEP.with(|hook| hook.replace(Some(Box::new(action))));
    assert!(previous.is_none());
    let result = wait();
    assert!(ON_SLEEP.with(|hook| hook.borrow().is_none()), "the caller never slept");
    result
}

pub fn as_thread<R>(tid: u64, f: impl FnOnce() -> R) -> R {
    let previous = TID.with(|current| current.replace(tid));
    let result = f();
    TID.with(|current| current.set(previous));
    result
}

static WORDS: [WaitWord; 3] = [const { WaitWord::new() }; 3];
static BLOCKED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
static KILLED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];

fn index(tid: u64) -> usize {
    (tid - 1) as usize
}

pub fn cancel_current() {
    let slot = index(TID.with(Cell::get));
    KILLED[slot].store(true, Ordering::Relaxed);
    WORDS[slot].arrive(1, Arrival::Killed);
    assert!(BLOCKED[slot].swap(false, Ordering::Relaxed));
}

pub fn current_kill_pending() -> bool {
    KILLED[index(TID.with(Cell::get))].load(Ordering::Relaxed)
}

pub struct KillCustody;
impl KillCustody {
    pub fn try_enter() -> Option<Self> {
        Some(Self)
    }
}
impl Drop for KillCustody {
    fn drop(&mut self) {}
}

pub enum Arrival {
    Killed,
}

pub struct WaitWord(AtomicBool);
impl WaitWord {
    const fn new() -> Self {
        Self(AtomicBool::new(false))
    }
    pub fn begin(&self) -> u64 {
        self.0.store(false, Ordering::Relaxed);
        1
    }
    pub fn arrive(&self, _: u64, _: Arrival) {
        self.wake();
    }
    pub fn commit(&self, _: u64) -> Result<(), ()> {
        if self.0.load(Ordering::Relaxed) { Err(()) } else { Ok(()) }
    }
    pub fn finish(&self, _: u64) {}
    fn wake(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub struct IrqState(bool);
pub trait Hooks {
    fn current_tid(&self) -> Option<u64>;
    fn mask_irqs(&self) -> IrqState;
    fn restore_irqs(&self, saved: IrqState);
    fn publish_blocked(&self, tid: u64, deadline: Option<u64>, site: usize) -> bool;
    fn end_wait(&self, tid: u64);
    fn wake_task(&self, tid: u64);
    fn wake_from_interrupt(&self, tid: u64);
}

pub trait ParkHooks {
    fn word(&self) -> Option<&'static WaitWord>;
    fn set_irqs(&self, enabled: bool);
    fn sleep(&self);
}

pub struct KernelHooks;
impl Hooks for KernelHooks {
    fn current_tid(&self) -> Option<u64> {
        Some(TID.with(Cell::get))
    }
    fn mask_irqs(&self) -> IrqState {
        IrqState(IRQS.with(|irqs| irqs.replace(false)))
    }
    fn restore_irqs(&self, saved: IrqState) {
        self.set_irqs(saved.0);
    }
    fn publish_blocked(&self, tid: u64, deadline: Option<u64>, _: usize) -> bool {
        assert!(deadline.is_none(), "admission must stay off the timer heap");
        assert!(!BLOCKED[index(tid)].swap(true, Ordering::Relaxed));
        true
    }
    fn end_wait(&self, tid: u64) {
        BLOCKED[index(tid)].store(false, Ordering::Relaxed);
    }
    fn wake_task(&self, tid: u64) {
        let slot = index(tid);
        WORDS[slot].wake();
        assert!(BLOCKED[slot].swap(false, Ordering::Relaxed));
    }
    fn wake_from_interrupt(&self, tid: u64) {
        self.wake_task(tid);
    }
}

impl ParkHooks for KernelHooks {
    fn word(&self) -> Option<&'static WaitWord> {
        Some(&WORDS[index(self.current_tid()?)])
    }
    fn set_irqs(&self, enabled: bool) {
        IRQS.with(|irqs| irqs.set(enabled));
    }
    fn sleep(&self) {
        let tid = self.current_tid().unwrap();
        assert!(BLOCKED[index(tid)].load(Ordering::Relaxed), "waiter was not published");
        self.set_irqs(true);
        if let Some(action) = ON_SLEEP.with(|hook| hook.borrow_mut().take()) {
            action();
        } else {
            crate::run_park_hook();
        }
        assert!(
            !BLOCKED[index(tid)].load(Ordering::Relaxed),
            "admission waiter {tid} never received a wake"
        );
    }
}
