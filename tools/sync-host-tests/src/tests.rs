//! E2.6a's checks (docs/plans/e2-sleepable-contexts.md §8, "E2.6: lock types
//! and the validator"). Each drives the production lock types and validator.
//! They guard mechanisms this PR adds, so they cannot be red on the tree
//! before it: there the types and the validator do not exist.

use crate::line::{Line, Place};
use crate::lock_core::Class;
use crate::model::{self, Cpu, Event, IrqSpinLock, SpinLock};
use crate::sleep_lock::{SleepLock, SleepRwLock};
use crate::validator::{Acquisition, Kind, Violation};
use std::pin::pin;

fn fresh() {
    model::reset(Cpu::default());
}

fn violations() -> Vec<(Violation, u16, u16)> {
    model::receipts().into_iter().map(|r| (r.violation, r.a, r.b)).collect()
}

#[test]
fn sleeping_guard_compile_fail_checks() {
    // The doctests compile the production types with the same cfg(test)
    // Parker used by this crate's unit tests.
    let output = std::process::Command::new("rustdoc")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["--test", "-Z", "unstable-options", "--doctest-build-arg=--cfg=test", "--edition=2021", "src/guard_traits.md"])
        .output()
        .expect("run rustdoc compile-fail checks");
    assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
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
fn blocking_sleep_calls_in_hardirq_fail_before_acquisition() {
    fn assert_refused(class: &Class, call: impl FnOnce()) {
        model::reset(Cpu { hardirq: true, irqs_enabled: false, ..Cpu::default() });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
        let receipts = model::receipts();
        assert!(result.is_err(), "the blocking call returned from hard IRQ");
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].a, model::id(class));
        assert_ne!(receipts[0].site, 0);
    }

    let mutex = crate::sleep_lock::SleepLock::new(());
    let rw = SleepRwLock::new(());
    assert_refused(mutex.class(), || drop(mutex.lock()));
    assert_refused(mutex.class(), || drop(mutex.lock_interruptible()));
    assert_refused(rw.class(), || drop(rw.read()));
    assert_refused(rw.class(), || drop(rw.write()));
    assert!(!mutex.is_locked());
    assert!(rw.try_write().is_some());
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
fn an_out_of_order_irq_release_is_reported() {
    fresh();
    let outer = IrqSpinLock::new(());
    let inner = IrqSpinLock::new(());
    let a = outer.lock();
    let b = inner.lock();
    drop(a);
    let receipts = model::receipts();
    // Finish the fixed interleaving with the mask the inner guard requires.
    model::with(|cpu| cpu.irqs_enabled = false);
    drop(b);
    assert_eq!(receipts.len(), 1);
    assert_eq!((receipts[0].a, receipts[0].b), (model::id(outer.class()), model::id(inner.class())));
}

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

// ----------------------------------------------------------------- SleepLock

/// A release wakes one contender. Each of them gets its turn: one that is
/// left asleep beside a free lock hangs this test.
#[test]
fn contenders_of_a_sleep_lock_hand_it_on() {
    const THREADS: u64 = 12;
    const TURNS: u64 = 20_000;
    let lock = SleepLock::new(0u64);
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| (0..TURNS).for_each(|_| *lock.lock() += 1));
        }
    });
    assert_eq!(*lock.lock(), THREADS * TURNS);
    assert!(lock.parks() > 0, "nobody had to wait");
}

/// Defects: a failed first start was remembered for good, and first users that came
/// together each started a service of their own.
#[test]
fn a_first_use_starts_one_service_and_forgets_a_failure() {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    const THREADS: u32 = 8;
    let service = crate::first_use::FirstUse::new();
    let (starters, tries, services) = (AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0));
    // As `kthread::service`: the first has no memory, and one that starts is counted.
    let start = || {
        assert_eq!(starters.fetch_add(1, SeqCst), 0, "two start it at once");
        std::thread::sleep(std::time::Duration::from_millis(20));
        let first = tries.fetch_add(1, SeqCst) == 0;
        starters.fetch_sub(1, SeqCst);
        if first { Err("no memory") } else { Ok(services.fetch_add(1, SeqCst) + 1) }
    };
    let together = std::sync::Barrier::new(THREADS as usize);
    let refused: u32 = std::thread::scope(|scope| {
        let users: Vec<_> = (0..THREADS)
            .map(|_| scope.spawn(|| {
                together.wait();
                let used = service.start(start);
                assert!(matches!(used, Ok(1) | Err("no memory")), "{used:?}");
                used.is_err() as u32
            }))
            .collect();
        users.into_iter().map(|user| user.join().unwrap()).sum()
    });
    assert_eq!((refused, tries.load(SeqCst), services.load(SeqCst)), (1, 2, 1));
    assert_eq!((service.get(), service.start(start), service.try_start(start)), (Some(&1), Ok(&1), Some(Ok(&1))));
}

/// A caller that may not sleep does not wait for the one that starts it.
#[test]
fn a_first_use_that_may_not_wait_leaves_the_start_to_the_other() {
    let service = crate::first_use::FirstUse::new();
    let started = service.start(|| {
        assert_eq!(service.try_start(|| Ok::<_, ()>(2)), None);
        Ok::<_, ()>(1)
    });
    assert_eq!(started, Ok(&1));
}

/// One that a release woke finds the lock taken again, once. After that the lock
/// is its own at the next release: whoever tries then, tries in vain.
#[test]
fn a_woken_contender_is_passed_over_once() {
    let lock = SleepLock::new(0u64);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut guard = lock.lock();
        scope.spawn(|| {
            let mut mine = lock.lock();
            *mine = 1;
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::yield_now();
            }
        });
        let mut passed = 0;
        loop {
            // It sleeps, for the first time or after it came in vain.
            while lock.parks() <= passed || lock.asleep() != 1 {
                std::thread::yield_now();
            }
            drop(guard);
            match lock.try_lock() {
                Some(again) => guard = again,
                None => break,
            }
            passed += 1;
            if passed > 1 {
                done.store(true, std::sync::atomic::Ordering::SeqCst);
                drop(guard);
                panic!("a woken contender was passed over twice");
            }
        }
        done.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    assert_eq!(*lock.lock(), 1);
}

// ----------------------------------------------------------------------- Line

/// The line keeps the order of the tickets, whoever joins or leaves it when,
/// and each knows what those before it ask for.
#[test]
fn a_line_keeps_the_order_in_which_its_places_came() {
    let [first, second, third, late] = [1u32, 2, 3, 4].map(Place::new);
    let (first, second, third, late) = (pin!(first), pin!(second), pin!(third), pin!(late));
    let mut line = Line::new();
    for place in [&third, &first, &second] {
        assert!(line.join(place.as_ref()));
        assert!(!line.join(place.as_ref()), "it joined twice");
    }
    let older = |line: &Line<u32>, place| line.older(place).copied().collect::<Vec<_>>();
    assert_eq!(line.iter().copied().collect::<Vec<_>>(), [1, 2, 3]);
    // One that is in no line sees those that wait.
    assert_eq!((older(&line, &late), older(&line, &second)), (vec![1, 2, 3], vec![1]));
    assert!(line.leave(&second) && !line.leave(&second));
    assert_eq!(older(&line, &late), [1, 3]);
    assert_eq!(line.serve(), Some(1));
    assert!(!first.waits() && third.waits());
    assert!(!line.leave(&first), "one that was served waits no longer");
    assert_eq!((line.serve(), line.serve()), (Some(3), None));
    assert!(line.join(late.as_ref()) && line.join(second.as_ref()));
    assert_eq!((line.serve(), line.serve()), (Some(2), Some(4)));
}

#[test]
#[should_panic(expected = "a place was dropped in its line")]
fn a_place_is_not_dropped_in_its_line() {
    let mut line = Line::new();
    let place = pin!(Place::new(()));
    line.join(place.as_ref());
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
