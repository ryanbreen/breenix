//! `check_signals_for_restartable_wait`, the kernel's own text, over one row and
//! its thread. Host stand-ins: the current thread, and a process manager
//! that counts how often it is locked.

use crate::errno::{EINTR, RESTART_CALL};
use crate::signal::constants::*;
use crate::signal::types::{SignalAction, SignalState, ThreadSignals};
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
const FAILS: Option<i32> = Some(EINTR);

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
fn a_caught_signal_restarts_the_call_only_with_sa_restart() {
    for (flags, expected) in [(0, FAILS), (SA_RESTART, RESTARTS), (SA_SIGINFO, FAILS), (SA_RESTART | SA_SIGINFO, RESTARTS)] {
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
            assert_eq!((result, pending), (expected, sig_mask(SIGUSR1)), "flags {flags:#x}");
        }
    }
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
    assert_eq!(caught(SIGTSTP, false).0, FAILS);
    assert_eq!(caught(SIGUSR1, true).0, FAILS);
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
/// the wait nor decides for the caught signal behind it.
#[test]
fn a_signal_without_effect_does_not_end_the_wait() {
    for idle in [SIGCHLD, SIGCONT, SIGWINCH] {
        assert_eq!(wait(|p| p.signals.set_pending(idle)).0, None, "signal {idle}");
        for (flags, expected) in [(0, FAILS), (SA_RESTART, RESTARTS)] {
            let result = wait(|p| {
                catch(p, SIGURG, flags);
                for sig in [idle, SIGURG] {
                    p.signals.set_pending(sig);
                }
            });
            assert_eq!(result.0, expected, "signal {idle} beside a caught one");
        }
    }
}

#[test]
fn restart_call_is_no_errno() {
    // x86-64 psABI A.2.1: a return value from -4095 to -1 is an errno.
    assert!(RESTART_CALL > 4095);
}
