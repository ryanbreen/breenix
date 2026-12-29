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

/// Delivery takes SIGKILL first, then a fault's signal, then the lowest number
/// (signal(7), "Real-time signals"), and the lock-free copies agree.
#[test]
fn signals_are_delivered_in_order() {
    let mut s = state();
    let caught = SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 };
    s.set_handler(SIGRTMIN + 1, caught);
    for sig in [SIGRTMIN + 1, SIGRTMIN, SIGTERM, SIGHUP, SIGSEGV, SIGUSR1, SIGKILL] {
        s.set_pending(sig);
    }
    s.set_blocked(sig_mask(SIGUSR1));
    for expected in [SIGKILL, SIGSEGV, SIGHUP, SIGTERM, SIGRTMIN, SIGRTMIN + 1] {
        assert_eq!(s.next_deliverable_signal(), Some(expected));
        assert_eq!(s.thread.mirror.next_deliverable(&s.thread), Some(expected));
        s.take(expected);
    }
    assert_eq!(s.next_deliverable_signal(), None, "the blocked SIGUSR1 was chosen");
    assert_eq!(s.thread.mirror.next_deliverable(&s.thread), None);
}

/// A fault's signal keeps its handler, which is given the fault's siginfo,
/// unless it is blocked or ignored: then it takes its default action.
#[test]
fn a_fault_cannot_be_blocked_or_ignored() {
    let action = |handler| SignalAction { handler, mask: 0, flags: 0, restorer: 0 };
    for (handler, blocked, kept) in [(0x1000, 0, true), (0x1000, !0, false), (SIG_IGN, 0, false)] {
        let mut s = state();
        s.set_blocked(blocked);
        let others = s.blocked() & !sig_mask(SIGSEGV);
        s.set_handler(SIGSEGV, action(handler));
        s.set_pending_info(SIGSEGV, SigInfo::sender(SI_USER, 7, 0));
        s.raise_unavoidable(SIGSEGV, SigInfo::fault(1, 0xdead000));
        assert_eq!(s.get_handler(SIGSEGV).is_handler(), kept);
        assert_eq!(s.next_deliverable_signal(), Some(SIGSEGV));
        assert_eq!(s.take(SIGSEGV).fields[0], 0xdead000, "si_addr");
        assert_eq!(s.blocked(), others, "another signal's block changed");
    }
}

/// A fault is taken before a signal of its number that was pending already,
/// whose place it takes; a timer's signal behind that one stays, and the timer
/// whose signal was displaced can send another. The fault is the thread's own.
#[test]
fn a_fault_takes_the_oldest_place_of_its_signal() {
    let mut s = state();
    s.set_handler(SIGSEGV, SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 });
    let timers = [Arc::new(TimerSignal::default()), Arc::new(TimerSignal::default())];
    for (id, timer) in timers.iter().enumerate() {
        assert!(s.reserve_timer_signal());
        s.queue_timer_signal(SIGSEGV, SigInfo::timer(id as i32, 0), true, timer.clone());
    }
    s.raise_unavoidable(SIGSEGV, SigInfo::fault(1, 0xdead000));
    assert_eq!(timers.each_ref().map(|timer| timer.discards.load(Ordering::Relaxed)), [1, 0]);
    assert!(s.get_handler(SIGSEGV).is_handler());
    assert_eq!(s.take(SIGSEGV).fields[0], 0xdead000, "si_addr");
    assert_eq!(s.next_deliverable_signal(), Some(SIGSEGV), "the second timer's signal was lost");
    assert_eq!(s.take(SIGSEGV).fields[0], 1, "si_timerid");
    assert_eq!(s.pending_set(), 0);

    s.set_process_pending(SIGSEGV);
    s.raise_unavoidable(SIGSEGV, SigInfo::fault(1, 0xdead000));
    assert_eq!(s.process_pending, 0, "another thread could accept the fault");
}

/// A timer that expires, or a kill that is sent, after the row's collection
/// interrupts the thread but is not delivered: it has no siginfo on the row
/// until the next collection.
#[test]
fn a_signal_not_yet_collected_is_not_delivered() {
    let mut s = state();
    let caught = SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 };
    for sig in [SIGALRM, SIGUSR1, SIGUSR2] {
        s.set_handler(sig, caught);
    }
    s.thread.posix_pending.store(sig_mask(SIGUSR1), Ordering::Release);
    s.thread.timer_pending.store(sig_mask(SIGALRM), Ordering::Release);
    assert!(s.thread.post_sent(SIGUSR2, 7, 0, false));
    assert_eq!(s.next_deliverable_signal(), None);
    assert!(s.has_deliverable_signals() && s.thread.needs_return_check());
    s.collect_sent_signals();
    assert_eq!(s.next_deliverable_signal(), Some(SIGUSR2));
    assert_eq!(s.take(SIGUSR2).fields[0], 7, "si_pid");
    assert_eq!(s.next_deliverable_signal(), None);
}

/// A realtime signal kill left pending without an instance is delivered before
/// one sigqueue queues after it for the same of the thread and the process, and
/// neither is lost.
#[test]
fn a_realtime_signal_without_an_instance_keeps_its_place() {
    let mut s = state();
    s.pend_unqueued(SIGRTMIN, SigInfo::sender(SI_USER, 7, 0), true);
    assert!(s.try_generate(SIGRTMIN, SigInfo::sender(SI_QUEUE, 8, 0), true));
    assert_eq!(s.next_info(SIGRTMIN).0.fields[0], 7);
    assert_eq!(s.take(SIGRTMIN).fields[0], 7);
    assert_eq!((s.thread_pending(), s.process_pending), (0, sig_mask(SIGRTMIN)));
    assert_eq!(s.next_deliverable_signal(), Some(SIGRTMIN), "the queued instance was lost");
    assert_eq!(s.take(SIGRTMIN).fields[0], 8);
    assert_eq!(s.pending_set(), 0);
}

/// Each signal of one number is taken in the order it was generated, wherever
/// it was kept: without an instance, queued on the thread, or queued on
/// another thread of the process and moved here (signal(7), "Real-time
/// signals"). `sources` says where each of the process's signals went.
#[test]
fn signals_moved_between_threads_keep_the_order_they_were_generated_in() {
    #[derive(Clone, Copy, PartialEq)]
    enum At { Slot, Queue, Other, OtherSlot }
    use At::*;
    for sources in [
        &[Slot, Other][..],
        &[Other, Slot],
        &[OtherSlot, Queue],
        &[Queue, OtherSlot],
        &[Slot, Other, Queue, Other],
        &[Queue, OtherSlot, Queue, Other],
    ] {
        let (mut here, mut other) = (state(), state());
        for (id, at) in sources.iter().enumerate() {
            let info = SigInfo::sender(SI_QUEUE, id as u32, 0);
            let to = if matches!(at, Other | OtherSlot) { &mut other } else { &mut here };
            match at {
                Slot | OtherSlot => to.pend_unqueued(SIGRTMIN, info, true),
                Queue | Other => assert!(to.try_generate(SIGRTMIN, info, true)),
            }
        }
        while other.pending_set() != 0 {
            assert!(here.reserve_instance());
            let moved = other.take_process_directed(SIGRTMIN).unwrap();
            here.accept_moved(moved, SIGRTMIN);
        }
        for id in 0..sources.len() as u64 {
            assert_eq!(here.next_deliverable_signal(), Some(SIGRTMIN));
            assert_eq!(here.take(SIGRTMIN).fields[0], id);
        }
        assert_eq!(here.pending_set(), 0);
    }
}

/// A realtime signal with no memory for an instance is pending all the same,
/// once, with its siginfo, and the return path is asked to deliver it.
#[test]
fn a_realtime_signal_without_an_instance_is_still_delivered() {
    let mut s = state();
    s.pend_unqueued(SIGRTMIN, SigInfo::sender(SI_USER, 7, 0), true);
    s.pend_unqueued(SIGRTMIN, SigInfo::sender(SI_USER, 8, 0), true);
    assert!(s.thread.return_work.load(Ordering::Acquire));
    assert_eq!(s.next_deliverable_signal(), Some(SIGRTMIN));
    assert_eq!(s.take(SIGRTMIN).fields[0], 7);
    assert_eq!(s.pending_set(), 0, "a second instance was pending");
}

/// An interval timer expires at its deadline and not before; a periodic one
/// then keeps its phase, however late the pass is (setitimer(2)).
#[test]
fn an_interval_timer_reloads_in_step() {
    let micros = |n: i64| Timeval { tv_sec: 0, tv_usec: n };
    let timer = IntervalTimer::default();
    assert!(!timer.expire(1_000), "a timer never set expired");
    timer.set_value(&Itimerval { it_interval: micros(10), it_value: micros(100) }, 1_000);
    assert!(!timer.expire(1_099));
    assert!(timer.expire(1_100));
    assert_eq!(timer.deadline_micros(), Some(1_110));
    assert!(timer.expire(1_137));
    assert_eq!(timer.deadline_micros(), Some(1_140));
    timer.set_value(&Itimerval { it_interval: micros(0), it_value: micros(5) }, 2_000);
    assert!(timer.expire(2_005));
    assert!(!timer.is_active() && !timer.expire(3_000), "a one-shot timer expired twice");
}

/// The stack grows down from its top, which is a pointer to it when empty; its
/// base is the top of whatever lies below (sigaltstack(2), SS_ONSTACK).
#[test]
fn an_alternate_stack_holds_the_pointers_that_run_on_it() {
    let stack = AltStack { base: 0x1000, size: 0x800, flags: 0 };
    let on = [0xfff, 0x1000, 0x1001, 0x1800, 0x1801].map(|sp| stack.contains_sp(sp));
    assert_eq!(on, [false, false, true, true, false]);
    assert!(!AltStack { flags: SS_DISABLE, ..stack }.contains_sp(0x1400));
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

/// A fork makes its child's state before it copies the parent's descriptors.
/// Another thread that ignores SIGPIPE, and then puts a pipe nobody reads on
/// standard output, may do both in between: the child gets that pipe, so it
/// ignores SIGPIPE too. What is the forking thread's own stays as it was.
#[test]
fn a_fork_child_has_the_dispositions_its_descriptors_came_with() {
    let action = |handler| SignalAction { handler, mask: 0, flags: 0, restorer: 0 };
    let mut parent = state();
    parent.set_handler(SIGPIPE, action(0x1000));
    parent.set_blocked(sig_mask(SIGUSR1));
    let mut child = parent.try_fork().unwrap();
    parent.set_handler(SIGPIPE, action(SIG_IGN));
    parent.set_handler(SIGTERM, action(0x2000));
    parent.set_pending(SIGTERM);
    child.follow_dispositions(&parent);
    for (sig, handler) in [(SIGPIPE, SIG_IGN), (SIGTERM, 0x2000)] {
        assert_eq!(child.get_handler(sig).handler, handler);
        assert_eq!(child.thread.mirror.action(sig).unwrap().handler, handler);
    }
    assert_ne!(child.thread.mirror.ignored() & sig_mask(SIGPIPE), 0);
    child.generate(SIGPIPE, SigInfo::sender(SI_USER, 7, 0), false);
    assert_eq!((child.pending_set(), child.blocked()), (0, sig_mask(SIGUSR1)));
    // The fork calls it in the hold that copies the descriptors.
    let fork = include_str!("../../../kernel/src/process/fork.rs");
    let copy = &fork[fork.find("pub fn copy_process_state(").unwrap()..];
    let copy = &copy[..copy.find("\n}\n").unwrap()];
    assert!(copy.contains("child_process.signals.follow_dispositions(&parent_process.signals);"));
}

/// A traced thread's tracer sees each signal before anything comes of it: one
/// that is ignored too, which ends the thread's wait. What it lets through is
/// next to be delivered, whatever else is pending, and a signal that was kept
/// only for the tracer goes with it (ptrace(2), "Signal injection and
/// suppression").
#[test]
fn a_tracer_sees_each_signal_first() {
    let mut s = state();
    s.set_traced(true);
    s.generate(SIGWINCH, SigInfo::sender(SI_USER, 7, 0), false);
    s.generate(SIGTERM, SigInfo::sender(SI_USER, 8, 0), false);
    assert!(s.has_deliverable_signals(), "a signal the tracer has not seen leaves the wait asleep");
    assert_eq!(s.next_deliverable_signal(), None, "a signal is delivered before the tracer saw it");
    assert_eq!(s.next_traced_signal(), Some(SIGTERM));
    let seen = s.take(SIGTERM);
    s.pass(SIGTERM, seen);
    assert_eq!((s.next_traced_signal(), s.next_deliverable_signal()), (None, Some(SIGTERM)));
    s.take(SIGTERM);
    assert_eq!(s.next_traced_signal(), Some(SIGWINCH));
    // One that is ignored does nothing when it is let through.
    let seen = s.take(SIGWINCH);
    s.pass(SIGWINCH, seen);
    assert_eq!((s.pending_set(), s.next_deliverable_signal()), (0, None));
    // SIGKILL is shown to nobody.
    s.generate(SIGWINCH, SigInfo::sender(SI_USER, 7, 0), false);
    s.generate(SIGKILL, SigInfo::sender(SI_USER, 7, 0), false);
    assert_eq!((s.next_traced_signal(), s.next_deliverable_signal()), (None, Some(SIGKILL)));
    s.take(SIGKILL);
    s.set_traced(false);
    assert_eq!(s.pending_set(), 0, "an ignored signal outlives its tracer");
}

/// A stop that is owed to the tracer ends a wait as a signal does, and is gone
/// from what a wait looks at once it has been told.
#[test]
fn a_stop_owed_to_the_tracer_ends_a_wait() {
    let mut s = state();
    s.set_traced(true);
    assert!(!s.has_deliverable_signals() && s.thread.mirror.pending() == 0);
    s.set_owes(true);
    assert!(s.has_deliverable_signals() && s.thread.mirror.pending() != 0);
    assert!(s.thread.return_work.load(Ordering::Acquire));
    assert_eq!((s.pending_set(), s.next_deliverable_signal()), (0, None));
    s.set_owes(false);
    assert!(!s.has_deliverable_signals() && s.thread.mirror.pending() == 0);
    s.set_owes(true);
    s.set_traced(false);
    assert!(!s.has_deliverable_signals(), "the stop is owed to nobody");
}

use crate::seccomp::{Compiler, Insn};
use crate::timer_groups_check::NO_MEMORY;
use crate::signal::timers::TimerSignal;
use alloc::sync::Arc;
use crate::signal::types::{AltStack, IntervalTimer, Itimerval, SigInfo, SignalAction, Timeval};

/// A standard signal is pending at most once for the thread and once for its
/// process (signal(7)), and signalfd(2) gives what was sent to the thread first,
/// and of the signals sent to one of the two the lowest number.
#[test]
fn the_thread_and_the_process_have_a_signal_each() {
    let mut s = state();
    s.set_blocked(!0);
    let from = |pid| SigInfo::sender(SI_USER, pid, 0);
    for (sig, pid, process) in [
        (SIGUSR1, 1, true),
        (SIGUSR2, 2, false),
        (SIGUSR1, 3, false),
        (SIGUSR1, 4, true),
        (SIGUSR1, 5, false),
        (SIGHUP, 6, true),
    ] {
        assert!(s.try_generate(sig, from(pid), process));
    }
    assert_eq!(s.process_pending, sig_mask(SIGUSR1) | sig_mask(SIGHUP));
    assert_eq!(s.thread_pending(), sig_mask(SIGUSR1) | sig_mask(SIGUSR2));
    let set = sig_mask(SIGUSR1) | sig_mask(SIGUSR2) | sig_mask(SIGHUP);
    let taken: Vec<_> = std::iter::from_fn(|| s.take_first(set)).map(|(sig, info)| (sig, info.fields[0])).collect();
    assert_eq!(taken, [(SIGUSR1, 3), (SIGUSR2, 2), (SIGHUP, 6), (SIGUSR1, 1)]);
    assert_eq!((s.pending_set(), s.process_pending, s.queued_count()), (0, 0, 0));
}

/// A handler gets both of them, the thread's first in either order of sending.
#[test]
fn both_of_one_signal_are_delivered() {
    for sent in [[(1, false), (2, true)], [(2, true), (1, false)]] {
        let mut s = state();
        s.set_handler(SIGUSR1, SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 });
        for (pid, process) in sent {
            assert!(s.try_generate(SIGUSR1, SigInfo::sender(SI_USER, pid, 0), process));
        }
        for pid in [1, 2] {
            assert_eq!(s.next_deliverable_signal(), Some(SIGUSR1));
            assert_eq!(s.next_info(SIGUSR1).0.fields[0], pid);
            assert_eq!(s.take(SIGUSR1).fields[0], pid);
        }
        assert_eq!((s.next_deliverable_signal(), s.pending_set()), (None, 0));
    }
}

/// The thread's signals are taken before its process's, realtime ones too, and a
/// fault's first among each: by a handler, from the lock-free copies, and by what
/// sigtimedwait and signalfd use. The suite's case `signal-takers` has the same
/// from Linux.
#[test]
fn the_threads_signals_come_before_the_processs() {
    let sent = [
        (SIGHUP, true),
        (SIGSEGV, true),
        (SIGTERM, false),
        (SIGRTMIN, false),
        (SIGBUS, false),
        (SIGRTMIN, true),
        (SIGUSR1, true),
    ];
    let expected = [SIGBUS, SIGTERM, SIGRTMIN, SIGSEGV, SIGHUP, SIGUSR1, SIGRTMIN];
    let make = || {
        let mut s = state();
        for (sig, process) in sent {
            s.set_handler(sig, SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 });
            assert!(s.try_generate(sig, SigInfo::kernel(), process));
        }
        s
    };
    let mut handled = make();
    for sig in expected {
        assert_eq!(handled.thread.mirror.next_deliverable(&handled.thread), Some(sig));
        assert_eq!(handled.next_deliverable_signal(), Some(sig));
        handled.take(sig);
    }
    let mut taken = make();
    assert_eq!(std::iter::from_fn(|| taken.take_first(!0)).map(|(sig, _)| sig).collect::<Vec<_>>(), expected);
}

/// A standard signal is pending for the thread and for the process each in a place
/// that is there already: with no memory left, neither stands for the other, a
/// signal of the process moves to another thread, and the tracer's goes first.
#[test]
fn a_standard_signal_needs_no_memory() {
    let (mut s, mut other) = (state(), state());
    s.set_blocked(!0);
    let from = |pid| SigInfo::sender(SI_USER, pid, 0);
    let without_memory = |run: &mut dyn FnMut()| {
        NO_MEMORY.set(true);
        run();
        NO_MEMORY.set(false);
    };
    without_memory(&mut || {
        s.generate(SIGUSR1, from(1), true);
        s.generate(SIGUSR1, from(2), false);
        other.generate(SIGUSR2, from(3), true);
        let moved = (!other.moves_queued(SIGUSR2)).then(|| other.take_process_directed(SIGUSR2)).flatten();
        s.accept_moved(moved.unwrap(), SIGUSR2);
    });
    assert_eq!((s.thread_pending(), s.process_pending), (sig_mask(SIGUSR1), sig_mask(SIGUSR1) | sig_mask(SIGUSR2)));
    let taken: Vec<_> = std::iter::from_fn(|| s.take_first(!0)).map(|(sig, info)| (sig, info.fields[0])).collect();
    assert_eq!(taken, [(SIGUSR1, 2), (SIGUSR1, 1), (SIGUSR2, 3)]);

    s.set_traced(true);
    s.set_blocked(0);
    without_memory(&mut || {
        s.generate(SIGTERM, from(4), false);
        s.pass(SIGTERM, from(5));
    });
    assert_eq!(s.next_deliverable_signal(), Some(SIGTERM));
    assert_eq!([s.take(SIGTERM), s.take(SIGTERM)].map(|info| info.fields[0]), [5, 4]);
}

/// Two of one signal are told apart, so that a frame written for one that another
/// thread took meanwhile is not used for the next.
#[test]
fn one_signal_is_not_taken_for_the_next() {
    let mut s = state();
    s.set_handler(SIGUSR1, SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 });
    s.generate(SIGUSR1, SigInfo::kernel(), true);
    let planned = s.next_info(SIGUSR1).1;
    assert!(s.take_of_process(SIGUSR1).is_some());
    s.generate(SIGUSR1, SigInfo::kernel(), true);
    assert_ne!(s.next_info(SIGUSR1).1, planned);
}

/// A signal of the process that moves to a thread with one of its own is pending
/// beside it, and is what another thread takes from there.
#[test]
fn a_moved_signal_of_the_process_waits_beside_the_threads_own() {
    let (mut here, mut other) = (state(), state());
    assert!(other.try_generate(SIGUSR1, SigInfo::sender(SI_USER, 1, 0), true));
    assert!(here.try_generate(SIGUSR1, SigInfo::sender(SI_USER, 2, 0), false));
    here.accept_moved(other.take_process_directed(SIGUSR1).unwrap(), SIGUSR1);
    assert_eq!((here.thread_pending(), here.process_pending), (sig_mask(SIGUSR1), sig_mask(SIGUSR1)));
    let (info, ..) = here.take_process_directed(SIGUSR1).unwrap();
    assert_eq!(info.fields[0], 1);
    assert_eq!((here.thread_pending(), here.process_pending), (sig_mask(SIGUSR1), 0));
    assert_eq!(here.take(SIGUSR1).fields[0], 2);
    assert_eq!(here.pending_set(), 0);
}

/// A signal sent without the lock while one of its number is pending is refused
/// there, for only the row knows whether that one stands for it.
#[test]
fn a_signal_already_pending_is_left_to_the_row() {
    let mut s = state();
    s.set_blocked(!0);
    assert!(s.thread.post_sent(SIGUSR1, 1, 0, true));
    assert!(!s.thread.post_sent(SIGUSR1, 2, 0, false));
    s.collect_sent_signals();
    assert!(!s.thread.post_sent(SIGUSR1, 3, 0, false));
    assert!(s.try_generate(SIGUSR1, SigInfo::sender(SI_USER, 3, 0), true));
    assert_eq!(s.take_first(!0).map(|(_, info)| info.fields[0]), Some(1));
    assert_eq!(s.take_first(!0).map(|(_, info)| info.fields[0]), Some(3));
    assert_eq!(s.take_first(!0).map(|(sig, _)| sig), None);
}
