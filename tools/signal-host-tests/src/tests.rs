use crate::signal::constants::*;
use crate::signal::types::SignalState;
use core::sync::atomic::Ordering;

fn state() -> SignalState {
    SignalState::try_new().expect("signal state")
}

/// The return-to-user hint after the return path found no work: what
/// `needs_action_on_return_to_user` false leads to on both architectures.
fn hint_after_quiet_return(state: &SignalState) -> bool {
    assert!(!state.has_deliverable_signals());
    state.clear_quiet_return_hint();
    state.thread.return_work.load(Ordering::Acquire)
}

/// A shell with its whole mask set is sent SIGCONT, at its default action, and
/// then clears its mask (utilities process-utils/timeout-forward: the
/// SIGCONT `timeout` forwards after SIGTERM, to a shell outside sigsuspend).
/// The signal was kept pending because it was blocked when generated; once
/// unblocked, delivery skips it, so the return path must not keep coming
/// back for it.
#[test]
fn a_default_ignored_signal_unblocked_leaves_no_return_work() {
    for (what, unblock) in [
        ("SIG_SETMASK", (|s: &mut SignalState| s.set_blocked(0)) as fn(&mut SignalState)),
        ("SIG_UNBLOCK", |s: &mut SignalState| s.unblock_signals(sig_mask(SIGCONT))),
    ] {
        let mut s = state();
        s.set_blocked(!0);
        s.set_pending(SIGCONT);
        assert_ne!(s.pending_set() & sig_mask(SIGCONT), 0, "{what}: a blocked default SIGCONT is kept pending");
        unblock(&mut s);
        assert!(
            !hint_after_quiet_return(&s),
            "{what}: an unblocked default SIGCONT keeps the return-to-user hint set, so every return to user mode comes back for a signal nothing delivers"
        );
        assert_eq!(s.pending_set() & sig_mask(SIGCONT), 0, "{what}: the unblocked SIGCONT is still pending");
    }
}

/// Each default-ignored standard signal, pending while blocked: unblocked, it
/// is gone, and a caught signal pending beside it is still delivered.
#[test]
fn unblocking_discards_only_the_ignored_signals() {
    let mut s = state();
    let caught = SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 };
    s.set_handler(SIGUSR1, caught);
    s.set_blocked(!0);
    for sig in [SIGCHLD, SIGURG, SIGWINCH, SIGCONT, SIGUSR1] {
        s.set_pending(sig);
    }
    s.set_blocked(0);
    assert_eq!(s.pending_set(), sig_mask(SIGUSR1), "only the caught SIGUSR1 stays pending");
    assert_eq!(s.next_deliverable_signal(), Some(SIGUSR1));
    assert!(s.thread.return_work.load(Ordering::Acquire), "the caught signal still asks the return path to deliver it");
}

/// A default-ignored signal still blocked stays pending for sigwait, as
/// before, and leaves the return-to-user hint clear.
#[test]
fn a_blocked_default_ignored_signal_stays_pending() {
    let mut s = state();
    s.set_blocked(sig_mask(SIGCHLD));
    s.set_pending(SIGCHLD);
    s.set_blocked(sig_mask(SIGCHLD) | sig_mask(SIGUSR2));
    assert_eq!(s.pending_set(), sig_mask(SIGCHLD));
    assert!(!hint_after_quiet_return(&s));
}

/// A forked process and a new thread start with their creator's seccomp
/// filters, and one either installs later is its own (seccomp(2)).
#[test]
fn a_new_thread_starts_with_its_creators_filters() {
    // BPF_RET of SECCOMP_RET_ALLOW.
    let install = |s: &SignalState| {
        let mut program = Compiler::new(1).unwrap();
        program.push(Insn { code: 6, jt: 0, jf: 0, k: 0x7fff_0000 }).unwrap();
        s.thread.entry.add(program.finish().unwrap()).unwrap();
    };
    let parent = state();
    assert!(!parent.try_fork().unwrap().thread.entry.armed());
    install(&parent);
    for child in [parent.try_fork().unwrap(), parent.try_new_thread().unwrap()] {
        assert!(child.thread.entry.armed(), "the child runs without its creator's filter");
        install(&child);
        assert_eq!((child.thread.entry.count(), parent.thread.entry.count()), (2, 1));
    }
}

use crate::seccomp::{Compiler, Insn};
use crate::signal::types::SignalAction;
