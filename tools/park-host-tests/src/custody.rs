//! E2.10a's host model of syscall entry (design §4.4 "Shared entry" and §8
//! "E2.10a-f"): production `park_core::enter_syscall`, driven for both
//! classes, braked (baseline 1) and preemptible (baseline 0), on both
//! architectures' entry interrupt states, with and without a kill claiming
//! the thread while it was in user mode.
//!
//! Red on the tree before E2.10a for the preemptible class: entry left the
//! entry's level held whatever the class, so a preemptible syscall ran at
//! depth 1, and a claimed entry halted as the current thread, keeping its
//! CPU, instead of parking.

use crate::model::{Action, At, Event, Model};
use crate::park_core::enter_syscall;

const BRAKED: u32 = 1;
const PREEMPTIBLE: u32 = 0;

/// ARM64 enters with interrupts enabled, x86 with them masked.
const ENTRY_IRQS: [(&str, bool); 2] = [("ARM64", true), ("x86", false)];

fn class_name(baseline: u32) -> &'static str {
    if baseline == BRAKED {
        "braked"
    } else {
        "preemptible"
    }
}

fn receipts(model: &Model) -> usize {
    model.events().iter().filter(|event| matches!(event, Event::Receipt(_))).count()
}

/// Entry leaves each class at its own baseline, depth equal to it, custody
/// open once and no receipt: a braked syscall holds its one level, a
/// preemptible one none. A claimed entry gets there after the claim is
/// withdrawn, and its wait releases no level the class does not hold.
#[test]
fn entry_leaves_each_class_at_its_baseline_with_custody_open() {
    for baseline in [BRAKED, PREEMPTIBLE] {
        for (arch, irqs) in ENTRY_IRQS {
            for claimed in [false, true] {
                let case = format!("{} {arch} entry, claimed {claimed}", class_name(baseline));
                let model = Model::syscall_entry(irqs);
                if claimed {
                    model.claim();
                    model.at(At::Asleep(1), Action::Withdraw);
                }
                enter_syscall(&model, &model, baseline);
                assert_eq!(model.depth(), baseline, "{case}: depth after entry");
                assert_eq!(model.baseline(), baseline, "{case}: recorded baseline");
                assert_eq!(model.custody(), 1, "{case}: custody opened once");
                assert_eq!(receipts(&model), 0, "{case}: no contract violation: {:?}", model.events());
            }
        }
    }
}

/// A thread a kill claimed in user mode owns nothing. It parks on the
/// custody queue with no section open and no level held, whatever its class,
/// so a termination finds it switched out and the CPU runs other work; it
/// does not halt as the current thread. The withdrawal's wake ends the park
/// wherever it lands in the wait.
#[test]
fn a_claimed_entry_parks_owning_nothing_until_the_withdrawal() {
    use crate::park_core::Point;
    let withdrawals = [At::Asleep(1), At::Point(Point::Published), At::Point(Point::SignalChecked)];
    for baseline in [BRAKED, PREEMPTIBLE] {
        for (arch, irqs) in ENTRY_IRQS {
            for at in withdrawals {
                let case = format!("{} {arch} entry, withdrawn at {at:?}", class_name(baseline));
                let model = Model::syscall_entry(irqs);
                model.claim();
                model.at(at, Action::Withdraw);
                enter_syscall(&model, &model, baseline);
                let events = model.events();
                assert!(
                    !events.iter().any(|event| matches!(event, Event::Halt { .. })),
                    "{case}: halted as the current thread: {events:?}"
                );
                for event in &events {
                    match event {
                        Event::Sleep { depth, irqs } => {
                            assert_eq!(*depth, 0, "{case}: parked holding a level");
                            assert!(*irqs, "{case}: parked with interrupts masked");
                        }
                        Event::SleptInCustody(open) => assert_eq!(*open, 0, "{case}: parked inside a section"),
                        _ => {}
                    }
                }
                if at == At::Asleep(1) {
                    assert_eq!(model.sleeps(), 1, "{case}: the claimed entry parked once: {events:?}");
                }
                assert!(!model.linked(), "{case}: still linked on the custody queue");
                assert_eq!(model.depth(), baseline, "{case}: depth after entry");
                assert_eq!(model.custody(), 1, "{case}: custody opened once");
            }
        }
    }
}
