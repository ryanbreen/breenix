//! Which thread of a process takes a signal, and which are woken for it: the
//! process manager's own text, over rows that have a signal state and a thread.
use crate::signal::constants::*;
use crate::signal::origin::Origin;
use crate::signal::types::{SigInfo, SignalAction, SignalState};
use crate::signal::IntervalTimers;
use std::sync::{atomic::Ordering, Arc};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProcessId(u64);

impl ProcessId {
    fn as_u64(self) -> u64 {
        self.0
    }
}

pub struct Thread {
    id: u64,
}

pub struct Process {
    id: ProcessId,
    thread_group_id: Option<u64>,
    main_thread: Option<Thread>,
    signals: SignalState,
    itimers: Arc<IntervalTimers>,
    killed_by_exec: bool,
}

impl Process {
    fn held_by_stop(&self) -> bool {
        false
    }
}

/// The threads of one process.
pub struct ProcessManager(Vec<Process>);

impl ProcessManager {
    fn of(threads: u64) -> Self {
        let itimers = Arc::new(IntervalTimers::default());
        let row = |id| Process {
            id: ProcessId(id),
            thread_group_id: Some(1),
            main_thread: Some(Thread { id: 100 + id }),
            signals: SignalState::default(),
            itimers: itimers.clone(),
            killed_by_exec: false,
        };
        let mut all = Self((1..=threads).map(row).collect());
        for row in &mut all.0 {
            row.signals.set_blocked(!0);
        }
        all
    }

    fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Process)> {
        self.0.iter().find(|row| row.main_thread.as_ref().is_some_and(|thread| thread.id == tid)).map(|row| (row.id, row))
    }

    fn get_process(&self, pid: ProcessId) -> Option<&Process> {
        self.0.iter().find(|row| row.id == pid)
    }

    fn get_process_mut(&mut self, pid: ProcessId) -> Option<&mut Process> {
        self.0.iter_mut().find(|row| row.id == pid)
    }

    fn thread_group_of(&self, _: ProcessId) -> Option<u64> {
        Some(1)
    }

    fn group_rows(&self, _: u64) -> impl Iterator<Item = &Process> {
        self.0.iter()
    }

    fn group_rows_mut(&mut self, _: u64) -> impl Iterator<Item = &mut Process> {
        self.0.iter_mut()
    }

    fn row(&mut self, id: u64) -> &mut SignalState {
        &mut self.get_process_mut(ProcessId(id)).unwrap().signals
    }

    /// Send `sig` to the process as process `from`: the thread to wake.
    fn send(&mut self, sig: u32, from: u32) -> Option<u64> {
        self.queue_process_signal(ProcessId(1), sig, Origin(SigInfo::sender(SI_USER, from, 0)))
    }

    /// What thread `id` takes with sigtimedwait or signalfd: the signal and its sender.
    fn take(&mut self, id: u64, set: u64) -> Option<(u32, u64)> {
        self.take_signal(100 + id, set).map(|(sig, info)| (sig, info.fields[0]))
    }
}

include!(concat!(env!("OUT_DIR"), "/manager.rs"));

const SET: u64 = sig_mask(SIGUSR1) | sig_mask(SIGUSR2);

/// A thread that was told of a signal and has not looked again claims nothing: any
/// other takes it, with a call or with a handler (signalfd(2), epoll(7)).
#[test]
fn a_thread_that_is_told_claims_nothing() {
    let mut process = ProcessManager::of(3);
    process.row(2).thread.wait_to_be_told(SET);
    assert_eq!(process.send(SIGUSR1, 7), Some(102), "it is told");
    assert_eq!(process.take(3, SET), Some((SIGUSR1, 7)), "and another takes the signal");
    assert_eq!(process.take(2, SET), None);

    // Nor does one that waits in sigtimedwait for a signal that another took.
    process.row(2).thread.wait_to_be_told(0);
    process.row(2).thread.wait_set.store(SET, Ordering::Release);
    assert_eq!(process.send(SIGUSR1, 8), Some(102));
    assert_eq!(process.take(1, SET), Some((SIGUSR1, 8)));

    // One that unblocks it gets it, whoever else waits.
    process.row(2).thread.wait_to_be_told(SET);
    process.send(SIGUSR1, 9);
    process.row(3).set_handler(SIGUSR1, SignalAction { handler: 0x1000, mask: 0, flags: 0, restorer: 0 });
    process.row(3).set_blocked(0);
    process.route_pending_signals_to(103);
    assert_eq!(process.row(3).next_deliverable_signal(), Some(SIGUSR1));
    assert_eq!(process.row(3).take(SIGUSR1).fields[0], 9);
    process.row(2).thread.wait_to_be_told(0);
}

/// Every thread sees its own signals first and then those of the process, the
/// lowest number first, whichever row keeps them.
#[test]
fn the_process_has_one_order_whatever_row_keeps_a_signal() {
    let mut process = ProcessManager::of(3);
    process.row(3).generate(SIGUSR1, SigInfo::sender(SI_USER, 1, 0), true);
    process.row(2).generate(SIGHUP, SigInfo::sender(SI_USER, 2, 0), true);
    process.row(1).generate(SIGUSR2, SigInfo::sender(SI_USER, 3, 0), true);
    process.row(1).generate(SIGUSR2, SigInfo::sender(SI_USER, 4, 0), false);
    let set = SET | sig_mask(SIGHUP);
    let taken: Vec<_> = std::iter::from_fn(|| process.take(1, set)).collect();
    assert_eq!(taken, [(SIGUSR2, 4), (SIGHUP, 2), (SIGUSR1, 1), (SIGUSR2, 3)]);

    process.get_process_mut(ProcessId(2)).unwrap().killed_by_exec = true;
    process.row(2).generate(SIGUSR1, SigInfo::sender(SI_USER, 5, 0), true);
    assert_eq!(process.take(2, set), None, "a thread that exec ends takes what the last one is to have");
    assert_eq!(process.take(1, set), Some((SIGUSR1, 5)));
}

/// A standard signal is pending for a process once, though another thread is to
/// have the second one, and the first one's information stays.
#[test]
fn a_process_has_a_standard_signal_once() {
    let mut process = ProcessManager::of(2);
    process.send(SIGUSR1, 1);
    process.row(2).thread.wait_set.store(SET, Ordering::Release);
    process.send(SIGUSR1, 2);
    assert_eq!(process.take(1, SET), Some((SIGUSR1, 1)));
    assert_eq!(process.take(1, SET), None);
}
