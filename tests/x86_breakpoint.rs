#[allow(dead_code)]
#[path = "../kernel/src/signal/constants.rs"]
mod signal_constants;
mod signal {
    pub(crate) use super::signal_constants as constants;
}

#[path = "../kernel/src/arch_impl/x86_64/breakpoint.rs"]
mod breakpoint;

use breakpoint::{from_userspace, PendingTrap};

/// The siginfo is what Linux gave (`userspace/programs/src/debug_cases.x86_64.txt`, "breakpoint").
#[test]
fn a_trap_of_a_program_is_handed_on_once() {
    assert!(!from_userspace(0x08));
    assert!(!from_userspace(0x09));
    assert!(!from_userspace(0x0a));
    assert!(from_userspace(0x23));

    let pending = PendingTrap::default();
    assert!(!pending.is_pending());
    pending.breakpoint();
    assert!(pending.is_pending());
    assert_eq!(pending.take(), Some((5, 128, 0)));
    assert!(!pending.is_pending());
    assert_eq!(pending.take(), None);
    pending.trace(0x401001);
    assert_eq!(pending.take(), Some((5, 2, 0x401001)));
}
