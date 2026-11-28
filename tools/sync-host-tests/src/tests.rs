//! E2.6a's checks (docs/plans/e2-sleepable-contexts.md §8, "E2.6: lock types
//! and the validator"). Each drives the production lock types and validator.
//! They guard mechanisms this PR adds, so they cannot be red on the tree
//! before it: there the types and the validator do not exist.

use crate::lock_core::Class;
use crate::model::{self, Cpu, Event, IrqSpinLock, SpinLock};
use crate::sleep_lock::SleepRwLock;
use crate::validator::{Acquisition, Kind, Violation};

fn fresh() {
    model::reset(Cpu::default());
}

fn violations() -> Vec<(Violation, u16, u16)> {
    model::receipts().into_iter().map(|r| (r.violation, r.a, r.b)).collect()
}

// ----------------------------------------------------------------- validator

#[test]
fn an_inverted_pair_is_flagged() {
    fresh();
    let a = SpinLock::new(0u32);
    let b = SpinLock::new(0u32);
    for _ in 0..3 {
        let _a = a.lock();
        let _b = b.lock();
    }
    assert!(violations().is_empty(), "one order, taken repeatedly, is not a violation");

    {
        let _b = b.lock();
        let _a = a.lock();
    }
    let (ia, ib) = (model::id(a.class()), model::id(b.class()));
    assert_eq!(violations(), vec![(Violation::Cycle, ib, ia)], "b -> a closes a -> b");

    // Reported once: the edge is now known.
    {
        let _b = b.lock();
        let _a = a.lock();
    }
    assert_eq!(violations().len(), 1);
}

#[test]
fn a_cycle_through_a_third_class_is_flagged() {
    fresh();
    let a = SpinLock::new(());
    let b = IrqSpinLock::new(());
    let c = SpinLock::new(());
    {
        let _a = a.lock();
        let _b = b.lock();
    }
    {
        let _b = b.lock();
        let _c = c.lock();
    }
    assert!(violations().is_empty());
    {
        let _c = c.lock();
        let _a = a.lock();
    }
    assert_eq!(violations(), vec![(Violation::Cycle, model::id(c.class()), model::id(a.class()))]);
}

#[test]
fn a_class_taken_in_irq_and_held_with_irqs_on_is_flagged() {
    fresh();
    let shared = SpinLock::new(());
    let masked = IrqSpinLock::new(());

    model::with(|cpu| cpu.hardirq = true);
    drop(shared.lock());
    drop(masked.lock());
    model::with(|cpu| cpu.hardirq = false);
    assert!(violations().is_empty());

    // In task context with interrupts on: the IrqSpinLock masks while held,
    // so only the SpinLock can be interrupted by a handler that takes it.
    drop(masked.lock());
    drop(shared.lock());
    assert_eq!(violations(), vec![(Violation::IrqUnsafe, model::id(shared.class()), 0)]);

    drop(shared.lock());
    assert_eq!(violations().len(), 1, "reported once per class");
}

#[test]
fn a_spinning_lock_across_a_park_is_flagged() {
    fresh();
    let spin = SpinLock::new(());
    let irq = IrqSpinLock::new(());
    let sleep = Class::here();

    // A sleeping lock may be held across a park.
    model::validator(|v, held| {
        v.acquire(held, &sleep, Acquisition { kind: Kind::Sleep, hardirq: false, irqs_on: true, site: 1 })
    });
    model::park();
    assert!(violations().is_empty());

    {
        let _spin = spin.lock();
        model::park();
    }
    {
        let _irq = irq.lock();
        model::park();
    }
    let (is, ii) = (model::id(spin.class()), model::id(irq.class()));
    assert_eq!(violations(), vec![(Violation::SpinAcrossPark, ii, 0), (Violation::SpinAcrossPark, is, 0)]);
}

#[test]
fn a_sleeping_acquisition_under_a_spinning_lock_is_flagged() {
    fresh();
    let spin = SpinLock::new(());
    let sleep = Class::here();
    let _spin = spin.lock();
    model::validator(|v, held| {
        v.acquire(held, &sleep, Acquisition { kind: Kind::Sleep, hardirq: false, irqs_on: true, site: 1 })
    });
    assert_eq!(violations(), vec![(Violation::SpinAcrossPark, model::id(spin.class()), model::id(&sleep))]);
}

#[test]
fn an_out_of_order_release_keeps_the_held_stack() {
    fresh();
    let (a, b, c, d) = (SpinLock::new(()), SpinLock::new(()), SpinLock::new(()), SpinLock::new(()));
    let ga = a.lock();
    let gb = b.lock();
    let gc = c.lock();
    drop(gb); // a hole below the top
    assert_eq!(model::validator(|_, held| held.cpu.depth()), 2);
    drop(gc); // trims the hole too
    let gd = d.lock();
    assert_eq!(model::validator(|_, held| held.cpu.depth()), 2);
    drop(gd);
    drop(ga);
    assert_eq!(model::validator(|_, held| held.cpu.depth()), 0);
    // d was taken under a only: no edge from the released b or c.
    let (ia, ib, ic, id) = (model::id(a.class()), model::id(b.class()), model::id(c.class()), model::id(d.class()));
    model::validator(|v, _| {
        assert!(v.has_edge(ia, id));
        assert!(!v.has_edge(ib, id) && !v.has_edge(ic, id));
    });
}

// ------------------------------------------------------- depth and mask order

#[test]
fn a_spin_lock_raises_then_lowers_the_depth() {
    fresh();
    let lock = SpinLock::new(7u32);
    {
        let guard = lock.lock();
        assert_eq!(*guard, 7);
        assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (1, true));
    }
    assert_eq!(model::with(|cpu| cpu.depth), 0);
    assert_eq!(model::log(), vec![Event::Raise, Event::Acquired(Kind::Spin), Event::Released(Kind::Spin), Event::Lower]);

    let held = lock.lock();
    assert!(lock.try_lock().is_none());
    drop(held);
    assert_eq!(model::with(|cpu| cpu.depth), 0, "a failed try_lock gives its level back");
}

static PROBED: IrqSpinLock<u32> = IrqSpinLock::new(0);

#[test]
fn an_irq_spin_lock_masks_raises_and_unlocks_before_restoring() {
    fresh();
    model::with(|cpu| cpu.probe = Some(|| PROBED.is_locked()));
    {
        let _outer = PROBED.lock();
        assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (1, false));
    }
    assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (0, true));
    assert_eq!(
        model::log(),
        vec![
            Event::Mask { was: true },
            Event::Raise,
            Event::Acquired(Kind::IrqSpin),
            Event::Released(Kind::IrqSpin),
            Event::LowerMasked,
            Event::Restore { to: true, probe: Some(false) },
        ]
    );

    // Nested inside a masked section, the inner release restores "masked".
    let other = IrqSpinLock::new(());
    {
        let _outer = other.lock();
        drop(PROBED.lock());
        assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (1, false));
    }
    assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (0, true));
    model::log();

    // A failed try_lock lowers, then restores.
    let held = PROBED.lock();
    model::log();
    assert!(PROBED.try_lock().is_none());
    assert_eq!(
        model::log(),
        vec![Event::Mask { was: false }, Event::Raise, Event::LowerMasked, Event::Restore { to: false, probe: Some(true) }]
    );
    drop(held);
    assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (0, true));
}

// ---------------------------------------------------------- before per-CPU init

#[test]
fn before_per_cpu_init_a_guard_masks_and_leaves_the_depth() {
    model::reset(Cpu { ready: false, ..Cpu::default() });
    let irq = IrqSpinLock::new(());
    let spin = SpinLock::new(());
    {
        let _irq = irq.lock();
        let _spin = spin.lock();
        assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (0, false));
    }
    assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (0, true));
    let log = model::log();
    assert!(log.contains(&Event::Mask { was: true }));
    assert!(!log.iter().any(|e| matches!(e, Event::Raise | Event::Lower | Event::LowerMasked)), "{log:?}");
}

#[test]
fn a_guard_taken_before_per_cpu_init_and_dropped_after_leaves_the_depth() {
    model::reset(Cpu { ready: false, ..Cpu::default() });
    let irq = IrqSpinLock::new(());
    let spin = SpinLock::new(());
    let early_irq = irq.lock();
    let early_spin = spin.lock();

    // Per-CPU init: the count exists now, at 0, and a later lock raises it.
    model::with(|cpu| cpu.ready = true);
    let late = SpinLock::new(());
    let late_guard = late.lock();
    assert_eq!(model::with(|cpu| cpu.depth), 1);

    // The early guards did not raise the depth, so they do not lower it (the
    // model fails on an underflow), and the late guard's level stays its own.
    drop(early_spin);
    assert_eq!(model::with(|cpu| cpu.depth), 1);
    drop(late_guard);
    drop(early_irq);
    assert_eq!(model::with(|cpu| (cpu.depth, cpu.irqs_enabled)), (0, true));
}

// --------------------------------------------------------------- SleepRwLock

#[test]
fn a_sleep_rw_lock_shares_readers_and_excludes_a_writer() {
    let lock = SleepRwLock::new(5u32);
    let r1 = lock.try_read().unwrap();
    let r2 = lock.try_read().unwrap();
    assert_eq!((*r1, *r2), (5, 5));
    assert!(lock.try_write().is_none(), "readers hold off a writer");
    drop(r1);
    assert!(lock.try_write().is_none());
    drop(r2);
    let mut w = lock.try_write().unwrap();
    *w = 6;
    assert!(lock.try_read().is_none(), "a writer excludes readers");
    assert!(lock.try_write().is_none());
    drop(w);
    assert_eq!(*lock.read(), 6);
    *lock.write() = 7;
    assert_eq!(*lock.try_read().unwrap(), 7);
}
