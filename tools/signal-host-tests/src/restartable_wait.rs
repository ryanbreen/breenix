//! `check_signals_for_restartable_wait`, the kernel's own text, over one row and
//! its thread, and what the interrupted call comes to under the handler that
//! delivery enters. Host stand-ins: the current thread, and a process manager
//! that counts how often it is locked.

use crate::errno::{EINTR, RESTART_CALL};
use crate::signal::constants::*;
use crate::signal::types::{FailedCall, SignalAction, SignalState, ThreadSignals, CALL_BYTES};
use crate::syscall::check_signals_for_restartable_wait as check;
use std::cell::{Cell, RefCell, RefMut};
use std::sync::{atomic::Ordering, Arc};

pub struct Job {
    pub stopped: Option<u32>,
}

pub struct Process {
    pub signals: SignalState,
    pub job: Job,
}

impl Process {
    pub fn held_by_stop(&self) -> bool {
        self.job.stopped.is_some() && !self.signals.is_traced()
    }
}

const TID: u64 = 7;

pub struct Manager(Process);

impl Manager {
    pub fn find_process_by_thread(&self, tid: u64) -> Option<(u64, &Process)> {
        (tid == TID).then_some((1, &self.0))
    }
}

thread_local! {
    // A second lock inside the first panics, where the kernel's would hang.
    static MANAGER: &'static RefCell<Option<Manager>> = Box::leak(Box::default());
    static LOCKS: Cell<usize> = const { Cell::new(0) };
}

pub fn manager() -> RefMut<'static, Option<Manager>> {
    LOCKS.set(LOCKS.get() + 1);
    MANAGER.with(|manager| *manager).borrow_mut()
}

pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

pub mod per_cpu {
    use super::*;

    pub struct Thread {
        pub id: u64,
        pub signals: Arc<ThreadSignals>,
    }

    impl Thread {
        pub fn needs_user_return_check(&self) -> bool {
            self.signals.needs_return_check()
        }
    }

    pub fn current_thread() -> Option<Thread> {
        let guard = MANAGER.with(|manager| *manager).borrow();
        guard.as_ref().map(|manager| Thread { id: TID, signals: manager.0.signals.thread.clone() })
    }
}

const RESTARTS: Option<i32> = Some(RESTART_CALL);
/// Where the interrupted call's instruction is, and the call's first argument
/// or number, which its result register holds again.
const CALL: (u64, u64) = (0x40_0100, 5);
const AGAIN: (u64, u64) = CALL;
const FAILED: (u64, u64) = (CALL.0 + CALL_BYTES, (-(EINTR as i64)) as u64);

/// Check a wait of a process that `prepare` set up: the result, whether
/// PROCESS_MANAGER was taken, and what stays pending for the return path.
fn wait(prepare: impl FnOnce(&mut Process)) -> (Option<i32>, bool, u64) {
    let mut process = Process { signals: SignalState::default(), job: Job { stopped: None } };
    prepare(&mut process);
    MANAGER.with(|manager| *manager.borrow_mut() = Some(Manager(process)));
    LOCKS.set(0);
    let result = check();
    let locked = LOCKS.get() != 0;
    let guard = MANAGER.with(|manager| *manager).borrow();
    (result, locked, guard.as_ref().unwrap().0.signals.pending_set())
}

/// Another thread took the stop: the process is stopped, with nothing pending here.
fn stop(process: &mut Process) {
    process.job.stopped = Some(SIGSTOP);
    process.signals.thread.mirror.set_job_stopped(true);
    process.signals.thread.return_work.store(true, Ordering::Release);
}

/// The code under the handler that delivery enters next, for a thread whose
/// wait ended with RESTART_CALL.
fn under_handler(process: &mut Process) -> (u64, u64) {
    assert_eq!(process.signals.thread.send_back(FAILED.0), CALL.0);
    process.signals.collect_sent_signals();
    let sig = process.signals.next_deliverable_signal().expect("a signal to deliver");
    let action = *process.signals.get_handler(sig);
    assert!(action.is_handler());
    seen_by(&process.signals, action.flags, CALL)
}

/// What a handler with `flags` finds saved over code interrupted at `code`.
fn seen_by(signals: &SignalState, flags: u64, code: (u64, u64)) -> (u64, u64) {
    let action = SignalAction { handler: 0x1000, mask: 0, flags, restorer: 0 };
    FailedCall::resume(signals.thread.call_failed_by(&action), code.0, code.1)
}

fn catch(process: &mut Process, sig: u32, flags: u64) {
    process.signals.set_handler(sig, SignalAction { handler: 0x1000, mask: 0, flags, restorer: 0 });
}

#[test]
fn a_wait_with_nothing_to_act_on_goes_on_without_the_process_manager() {
    assert_eq!(wait(|_| {}), (None, false, 0));
    // The return hint is set, but the only signal is blocked, then ignored.
    let blocked = wait(|p| {
        catch(p, SIGUSR1, 0);
        p.signals.set_pending(SIGUSR1);
        p.signals.set_blocked(sig_mask(SIGUSR1));
        assert!(p.signals.thread.needs_return_check());
    });
    assert_eq!(blocked, (None, false, sig_mask(SIGUSR1)));
    let ignored = wait(|p| {
        p.signals.set_handler(SIGUSR1, SignalAction { handler: SIG_IGN, mask: 0, flags: 0, restorer: 0 });
        assert!(p.signals.thread.post_sent(SIGUSR1, 1, 0, false));
    });
    assert_eq!((ignored.0, ignored.1), (None, false));
}

/// POSIX.1-2024 sigaction, SA_RESTART, for a signal on the row, one kill sent,
/// and one an interval timer raised, the last two not yet on the row.
#[test]
fn a_caught_signal_ends_the_wait_and_restarts_the_call_only_with_sa_restart() {
    for (flags, expected) in [(0, FAILED), (SA_RESTART, AGAIN), (SA_SIGINFO, FAILED), (SA_RESTART | SA_SIGINFO, AGAIN)] {
        let ways: [fn(&mut Process); 3] = [
            |p| p.signals.set_pending(SIGUSR1),
            |p| assert!(p.signals.thread.post_sent(SIGUSR1, 1, 0, true)),
            |p| p.signals.thread.timer_pending.store(sig_mask(SIGUSR1), Ordering::Release),
        ];
        for send in ways {
            let (result, _, pending) = wait(|p| {
                catch(p, SIGUSR1, flags);
                send(p);
            });
            assert_eq!((result, pending), (RESTARTS, sig_mask(SIGUSR1)), "flags {flags:#x}");
        }
        let state = SignalState::default();
        state.thread.send_back(FAILED.0);
        assert_eq!(seen_by(&state, flags, CALL), expected, "flags {flags:#x}");
    }
}

/// Another thread can change the action after the wait has seen the signal, and
/// a signal that comes later can be delivered first. The handler that runs
/// decides, both ways.
#[test]
fn the_handler_that_runs_decides_not_the_one_the_wait_saw() {
    for (seen, runs, expected) in [(SA_RESTART, 0, FAILED), (0, SA_RESTART, AGAIN)] {
        let changed = |change: fn(&mut Process, u64)| {
            assert_eq!(wait(|p| { catch(p, SIGUSR2, seen); p.signals.set_pending(SIGUSR2); }).0, RESTARTS);
            let mut manager = MANAGER.with(|manager| *manager).borrow_mut();
            let process = &mut manager.as_mut().unwrap().0;
            change(process, runs);
            under_handler(process)
        };
        assert_eq!(changed(|p, runs| catch(p, SIGUSR2, runs)), expected, "a new action, flags {runs:#x}");
        let earlier = changed(|p, runs| {
            catch(p, SIGUSR1, runs);
            p.signals.set_pending(SIGUSR1);
        });
        assert_eq!(earlier, expected, "a signal delivered first, flags {runs:#x}");
    }
}

/// Only the interrupted call fails: not code anywhere else, and not the same
/// instruction once user mode has run, in a handler or after a return check
/// with nothing to deliver.
#[test]
fn a_handler_leaves_other_code_as_it_was() {
    let state = SignalState::default();
    assert_eq!(seen_by(&state, 0, CALL), CALL, "no call was interrupted");

    state.thread.send_back(FAILED.0);
    assert!(state.thread.needs_return_check(), "a return check settles the call");
    for elsewhere in [(FAILED.0, 7), (CALL.0 - CALL_BYTES, 7), (0, 0), (u64::MAX, 0)] {
        assert_eq!(seen_by(&state, 0, elsewhere), elsewhere);
    }
    state.clear_quiet_return_hint();
    assert!(!state.thread.needs_return_check());
    assert_eq!(seen_by(&state, 0, CALL), CALL, "after a quiet return check");

    state.thread.send_back(FAILED.0);
    state.thread.leave_call();
    assert_eq!(seen_by(&state, 0, CALL), CALL, "in a handler that runs the same instruction");
}

/// A return check that leaves a signal to deliver keeps the call for it.
#[test]
fn a_check_that_is_not_quiet_keeps_the_call() {
    let mut state = SignalState::default();
    state.set_handler(SIGUSR1, SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 });
    state.set_pending(SIGUSR1);
    state.thread.send_back(FAILED.0);
    state.clear_quiet_return_hint();
    assert!(state.thread.needs_return_check());
    assert_eq!(seen_by(&state, 0, CALL), FAILED);
}

/// A call that the thread was sent back to make once more is made at the same
/// place, whether no handler ran in between or one with SA_RESTART did. Every
/// other call of the thread is made at another place.
#[test]
fn a_call_made_once_more_is_made_at_the_same_place() {
    let handler = |flags| SignalAction { handler: 0x1000, mask: 0, flags, restorer: 0 };
    let state = SignalState::default();
    let thread = &state.thread;
    let here = thread.place();
    thread.send_back(FAILED.0);
    thread.leave_call();
    assert_eq!(thread.place(), here, "after a stop");

    thread.send_back(FAILED.0);
    thread.begin_handler(&handler(SA_RESTART));
    let inside = thread.place();
    assert_ne!(inside, here, "in the handler");
    // A call of the handler's that another handler makes fail.
    thread.send_back(FAILED.0);
    thread.begin_handler(&handler(0));
    thread.end_handler();
    assert_ne!(thread.place(), inside, "after the inner handler");
    thread.end_handler();
    assert_eq!(thread.place(), here, "after the outer one");

    thread.send_back(FAILED.0);
    thread.begin_handler(&handler(0));
    thread.end_handler();
    let after = thread.place();
    assert_ne!(after, here, "after a handler that made the call fail");
    // A handler that interrupted no call changes nothing for the next one.
    thread.begin_handler(&handler(0));
    thread.end_handler();
    assert_eq!(thread.place(), after);
    // The call made once more ends in another way.
    thread.send_back(FAILED.0);
    thread.leave_call();
    assert_eq!(thread.place(), after);
    thread.end_call();
    assert_ne!(thread.place(), after, "after the call ended");
    let after = thread.place();
    // One left by a jump: the thread is where it was only to itself.
    thread.send_back(FAILED.0);
    thread.begin_handler(&handler(SA_RESTART));
    assert_ne!(thread.place(), after, "after a jump out of a handler");
}

/// A stop is left to the return path, which reports it to the parent and holds
/// the thread. The call is then made again, whether the stop is still
/// pending or another thread has already taken it.
#[test]
fn a_job_control_stop_ends_the_wait_and_restarts_the_call() {
    for sig in [SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU] {
        assert_eq!(wait(|p| p.signals.set_pending(sig)), (RESTARTS, true, sig_mask(sig)));
        let sent = wait(|p| assert!(p.signals.thread.post_sent(sig, 1, 0, false)));
        assert_eq!((sent.0, sent.2), (RESTARTS, sig_mask(sig)));
    }
    assert_eq!(wait(stop), (RESTARTS, true, 0));
    // A blocked stop signal is nothing to act on.
    let blocked = wait(|p| {
        p.signals.set_blocked(sig_mask(SIGTSTP));
        p.signals.set_pending(SIGTSTP);
    });
    assert_eq!(blocked, (None, false, sig_mask(SIGTSTP)));
    // A stop signal with a handler is a caught signal like any other, and so
    // is a signal whose handler runs once the process continues.
    let caught = |sig: u32, stopped: bool| wait(move |p| {
        catch(p, sig, 0);
        p.signals.set_pending(sig);
        if stopped {
            stop(p);
        }
    });
    for (sig, stopped) in [(SIGTSTP, false), (SIGUSR1, true)] {
        assert_eq!(caught(sig, stopped).0, RESTARTS);
        let mut manager = MANAGER.with(|manager| *manager).borrow_mut();
        assert_eq!(under_handler(&mut manager.as_mut().unwrap().0), FAILED, "signal {sig}");
    }
}

#[test]
fn a_fatal_signal_ends_the_wait_and_stays_for_the_return_path() {
    for sig in [SIGKILL, SIGTERM, SIGQUIT] {
        let (result, _, pending) = wait(|p| p.signals.set_pending(sig));
        assert!(result.is_some() && pending == sig_mask(sig), "signal {sig}");
    }
    let stopped = wait(|p| {
        stop(p);
        p.signals.set_pending(SIGKILL);
    });
    assert!(stopped.0.is_some(), "a kill of a stopped process");
}

/// A signal whose default action does nothing in a running process neither ends
/// the wait nor hides the caught signal behind it.
#[test]
fn a_signal_without_effect_does_not_end_the_wait() {
    for idle in [SIGCHLD, SIGCONT, SIGWINCH] {
        assert_eq!(wait(|p| p.signals.set_pending(idle)).0, None, "signal {idle}");
        for (flags, expected) in [(0, FAILED), (SA_RESTART, AGAIN)] {
            let result = wait(|p| {
                catch(p, SIGURG, flags);
                for sig in [idle, SIGURG] {
                    p.signals.set_pending(sig);
                }
            });
            assert_eq!(result.0, RESTARTS, "signal {idle} beside a caught one");
            let mut manager = MANAGER.with(|manager| *manager).borrow_mut();
            assert_eq!(under_handler(&mut manager.as_mut().unwrap().0), expected, "signal {idle} beside a caught one");
        }
    }
}

#[test]
fn restart_call_is_no_errno() {
    // x86-64 psABI A.2.1: a return value from -4095 to -1 is an errno.
    assert!(RESTART_CALL > 4095);
}
