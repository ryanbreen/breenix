//! A model CPU for the lock types: one per test thread.

use crate::lock_core::{Class, LockCpu};
use crate::validator::{Acquisition, Held, HeldStack, Kind, Validator, ValidatorReceipt};
use core::panic::Location;
use std::cell::RefCell;

/// What the lock types asked of the CPU, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Interrupts were saved (`was` enabled) and masked.
    Mask { was: bool },
    Raise,
    Lower,
    LowerMasked,
    /// The saved state was restored; `probe` read whether the probed lock
    /// was still held at that point.
    Restore { to: bool, probe: Option<bool> },
    Acquired(Kind),
    Released(Kind),
}

pub struct Cpu {
    /// Per-CPU state installed.
    pub ready: bool,
    pub depth: u32,
    pub irqs_enabled: bool,
    pub hardirq: bool,
    pub log: Vec<Event>,
    /// Reads a lock's state at each restore, to place the unlock.
    pub probe: Option<fn() -> bool>,
}

impl Default for Cpu {
    fn default() -> Self {
        Self { ready: true, depth: 0, irqs_enabled: true, hardirq: false, log: Vec::new(), probe: None }
    }
}

struct Checker {
    validator: Box<Validator>,
    cpu_held: HeldStack,
    thread_held: HeldStack,
}

thread_local! {
    static CPU: RefCell<Cpu> = RefCell::new(Cpu::default());
    static CHECKER: RefCell<Checker> = RefCell::new(Checker::new());
}

impl Checker {
    fn new() -> Self {
        Self { validator: Box::new(Validator::new()), cpu_held: HeldStack::new(), thread_held: HeldStack::new() }
    }
}

/// Reset this thread's CPU and validator.
pub fn reset(cpu: Cpu) {
    CPU.with(|c| *c.borrow_mut() = cpu);
    CHECKER.with(|c| *c.borrow_mut() = Checker::new());
    crate::sleep_lock::set_host_hardirq_check(|class, site| {
        let hardirq = with(|cpu| cpu.hardirq);
        if hardirq {
            validator(|v, _| v.sleep_in_hardirq(class, site));
        }
        hardirq
    });
}

pub fn with<R>(f: impl FnOnce(&mut Cpu) -> R) -> R {
    CPU.with(|c| f(&mut c.borrow_mut()))
}

pub fn log() -> Vec<Event> {
    with(|cpu| core::mem::take(&mut cpu.log))
}

fn push(event: Event) {
    with(|cpu| cpu.log.push(event));
}

fn held(checker: &Checker, hardirq: bool) -> Held<'_> {
    Held {
        cpu: &checker.cpu_held,
        thread: (!hardirq).then_some(&checker.thread_held),
        fallback: None,
    }
}

/// This thread's validator, as the kernel's testing builds run one.
pub fn validator<R>(f: impl FnOnce(&Validator, Held<'_>) -> R) -> R {
    let hardirq = with(|cpu| cpu.hardirq);
    CHECKER.with(|checker| {
        let checker = checker.borrow();
        f(&checker.validator, held(&checker, hardirq))
    })
}

/// The validator's receipts, newest first.
pub fn receipts() -> Vec<ValidatorReceipt> {
    let mut out = [ValidatorReceipt { violation: crate::validator::Violation::HeldFull, a: 0, b: 0, site: 0 }; 64];
    let n = validator(|v, _| v.receipts(&mut out));
    out[..n].to_vec()
}

/// The class's validator index.
pub fn id(class: &Class) -> u16 {
    validator(|v, _| v.class_id(class)).expect("class table has room")
}

/// The context parks (`park::wait`).
#[track_caller]
pub fn park() {
    let site = Location::caller() as *const Location<'static> as u64;
    validator(|v, held| v.park(held, site));
}

/// The model's lock CPU.
pub struct Model;

impl LockCpu for Model {
    type Mask = bool;

    fn depth_ready() -> bool {
        with(|cpu| cpu.ready)
    }

    fn raise() {
        with(|cpu| {
            assert!(cpu.ready, "raise before per-CPU state");
            cpu.depth += 1;
            cpu.log.push(Event::Raise);
        });
    }

    fn lower() {
        with(|cpu| {
            assert!(cpu.depth > 0, "depth underflow");
            cpu.depth -= 1;
            cpu.log.push(Event::Lower);
        });
    }

    fn lower_masked() {
        with(|cpu| {
            assert!(cpu.depth > 0, "depth underflow");
            assert!(!cpu.irqs_enabled, "an IrqSpinLock release lowers while still masked");
            cpu.depth -= 1;
            cpu.log.push(Event::LowerMasked);
        });
    }

    #[track_caller]
    fn mask() -> bool {
        with(|cpu| {
            let was = cpu.irqs_enabled;
            cpu.irqs_enabled = false;
            cpu.log.push(Event::Mask { was });
            was
        })
    }

    fn restore(mask: &bool) {
        let probe = with(|cpu| cpu.probe).map(|probe| probe());
        with(|cpu| {
            cpu.irqs_enabled = *mask;
            cpu.log.push(Event::Restore { to: *mask, probe });
        });
    }

    fn check_irq_restore(class: &Class, mask: &bool) {
        if *mask {
            validator(|v, held| v.irq_restore(held, class));
        }
    }

    fn acquired(class: &Class, kind: Kind, site: &'static Location<'static>) {
        push(Event::Acquired(kind));
        let (hardirq, irqs_on) = with(|cpu| (cpu.hardirq, cpu.irqs_enabled));
        let acquisition = Acquisition { kind, hardirq, irqs_on, site: site as *const Location<'static> as u64 };
        validator(|v, held| v.acquire(held, class, acquisition));
    }

    fn released(class: &Class, kind: Kind) {
        push(Event::Released(kind));
        validator(|v, held| v.release(held, class, kind));
    }
}

pub type SpinLock<T> = crate::lock_core::SpinLock<T, Model>;
pub type IrqSpinLock<T> = crate::lock_core::IrqSpinLock<T, Model>;
