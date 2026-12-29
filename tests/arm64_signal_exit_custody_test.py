"""ARM64's signal exit against a group peer's kill, in a fixed interleaving (#3405).

The production code this drives, compiled on the host from the tree:
- the fatal-signal branch of `deliver_signals_aarch64` and all of
  `exit_by_signal_aarch64` (kernel/src/arch_impl/aarch64/syscall_entry.rs);
- `Thread::claim_for_kill`, `KillCustody::try_enter`, its `Drop` and the
  custody word's bits (kernel/src/task/thread.rs).

The model stands in for PROCESS_MANAGER, the group walk and the exit handoff.
A kill that claims a thread still running kernel code moves the thread's
scheduler ownership to the CPU its quarantine token went to, so the handoff's
local lookup (`schedule_terminated_from_exit`) cannot find it: the model's
`sys_exit_aarch64` reports that as the panic main hit.

Cases:
- overlap: while this thread walks its group, a peer's own walk reaches this
  thread's row and tries to claim it;
- claimed first: a peer's kill claimed this thread before it took its fatal
  signal under PROCESS_MANAGER;
- alone: no peer interferes.
"""
from pathlib import Path
import unittest

from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


def item(source, signature):
    start = source.index(signature)
    end = '\n' + signature[:len(signature) - len(signature.lstrip())] + '}'
    return source[start:source.index(end, start) + len(end)]


def constant(source, name):
    line = next(line for line in source.splitlines() if line.startswith(f'const {name}:'))
    return line


MODEL = r'''
#![allow(dead_code)]
use std::cell::{Cell, RefCell};

macro_rules! serial_println { ($($arg:tt)*) => { let _ = format!($($arg)*); }; }
pub(crate) use serial_println;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The thread ended its own row through the exit handoff.
    Exited,
    /// The handoff's lookup failed: a kill claimed the thread, so the thread
    /// is owned by the CPU its quarantine token went to (#3405).
    MissingFromScheduler,
    /// The thread parked for the claim, and the kill's termination switched it
    /// away for good.
    SwitchedAway,
}

thread_local! {
    static CURRENT: Cell<Option<&'static task::thread::Thread>> = Cell::new(None);
    static PM: RefCell<Option<process::ProcessManager>> = RefCell::new(None);
    static PM_HELD: Cell<bool> = Cell::new(false);
    static PEER_WALK_REACHES_US: Cell<bool> = Cell::new(false);
    static PEER_DEFERRED: Cell<bool> = Cell::new(false);
}

fn current() -> &'static task::thread::Thread {
    CURRENT.with(|current| current.get()).expect("a current thread")
}

pub mod per_cpu_aarch64 {
    pub fn current_thread() -> Option<&'static crate::task::thread::Thread> {
        crate::CURRENT.with(|current| current.get())
    }
}
pub mod per_cpu {
    pub fn current_thread() -> Option<&'static crate::task::thread::Thread> {
        crate::CURRENT.with(|current| current.get())
    }
}

pub mod task {
    pub mod thread {
        use core::sync::atomic::{AtomicU64, Ordering};

        @CONSTANTS@

        pub struct Thread {
            pub id: u64,
            pub kill_custody: AtomicU64,
        }

        impl Thread {
            @CLAIM_FOR_KILL@

            pub fn claimed(&self) -> bool {
                self.kill_custody.load(Ordering::Acquire) & KILL_CLAIMED != 0
            }

            pub fn sections(&self) -> u64 {
                self.kill_custody.load(Ordering::Acquire) & CUSTODY_COUNT
            }
        }

        @CUSTODY@

        impl KillCustody {
            @TRY_ENTER@

            /// The model of the production wait (`park_core::enter_syscall`,
            /// host-tested in tools/park-host-tests): it parks while the claim
            /// stands, and a kill that goes on terminates the parked thread,
            /// which is never resumed.
            pub fn enter_after_claim() -> Self {
                if crate::current().claimed() {
                    std::panic::panic_any(crate::Outcome::SwitchedAway);
                }
                Self::try_enter().expect("the claim was withdrawn")
            }
        }

        @DROP@
    }

    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> {
            crate::per_cpu_aarch64::current_thread().map(|thread| thread.id)
        }
    }
}

pub mod process {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ProcessId(pub u64);
    impl ProcessId {
        pub fn as_u64(&self) -> u64 { self.0 }
    }

    pub struct LogName(String);
    impl LogName {
        pub fn of(name: &str) -> Self { Self(name.into()) }
    }
    impl core::fmt::Display for LogName {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.write_str(&self.0) }
    }

    pub struct Process {
        pub id: ProcessId,
        pub thread: u64,
        pub name: String,
        pub group_end_status: Option<i32>,
        pub thread_group_id: Option<u64>,
        pub pending: Option<u32>,
    }

    pub struct ProcessManager {
        pub row: Process,
    }

    impl ProcessManager {
        pub fn find_process_by_thread(&self, thread: u64) -> Option<(ProcessId, &Process)> {
            (self.row.thread == thread).then(|| (self.row.id, &self.row))
        }
        pub fn find_process_by_thread_mut(&mut self, thread: u64) -> Option<(ProcessId, &mut Process)> {
            (self.row.thread == thread).then(|| (self.row.id, &mut self.row))
        }
    }

    /// PROCESS_MANAGER's guard.
    pub struct Guard(Option<ProcessManager>);
    impl core::ops::Deref for Guard {
        type Target = Option<ProcessManager>;
        fn deref(&self) -> &Self::Target { &self.0 }
    }
    impl core::ops::DerefMut for Guard {
        fn deref_mut(&mut self) -> &mut Self::Target { &mut self.0 }
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            let manager = self.0.take();
            crate::PM.with(|pm| *pm.borrow_mut() = manager);
            crate::PM_HELD.with(|held| held.set(false));
        }
    }

    pub fn manager() -> Guard {
        assert!(!crate::PM_HELD.with(|held| held.get()), "PROCESS_MANAGER taken twice");
        crate::PM_HELD.with(|held| held.set(true));
        Guard(crate::PM.with(|pm| pm.borrow_mut().take()))
    }

    pub fn with_process_manager<R>(f: impl FnOnce(&mut ProcessManager) -> R) -> Option<R> {
        let mut guard = manager();
        guard.as_mut().map(f)
    }
}

pub mod signal {
    pub mod constants {
        pub const SIGKILL: u32 = 9;
        pub const SIGTERM: u32 = 15;
        pub fn signal_name(_: u32) -> &'static str { "SIG" }
    }

    pub mod delivery {
        use crate::process::{Process, ProcessId};

        pub fn take_fatal_default_signal(process: &mut Process) -> Option<u32> {
            process.pending.take()
        }

        pub fn fatal_exit_code(sig: u32) -> Option<i32> { Some(-(sig as i32)) }

        pub fn signal_death_exit_code(process: &Process, sig: u32) -> i32 {
            match process.group_end_status {
                Some(code) if sig == super::constants::SIGKILL => code,
                _ => -(sig as i32),
            }
        }

        /// This thread's walk of its group. In the overlap case a peer's own
        /// walk reaches this thread's row now: its kill claims the row's
        /// thread under PROCESS_MANAGER (`claim_kill_locked`), or is refused
        /// and left pending when the thread is inside a section.
        pub fn terminate_thread_group_peers(_pid: ProcessId, _exit_code: i32) {
            assert!(!crate::PM_HELD.with(|held| held.get()), "group walk under PROCESS_MANAGER");
            if crate::PEER_WALK_REACHES_US.with(|reach| reach.get()) {
                let _hold = crate::process::manager();
                if !crate::current().claim_for_kill() {
                    crate::PEER_DEFERRED.with(|deferred| deferred.set(true));
                }
            }
        }
    }
}

/// The exit's handoff (`schedule_terminated_from_exit`): it finds the thread
/// on this CPU only if no kill claimed it.
fn sys_exit_aarch64(_exit_code: i32, custody: Option<task::thread::KillCustody>, _report_exit: bool) -> ! {
    assert!(!PM_HELD.with(|held| held.get()), "exit under PROCESS_MANAGER");
    let thread = current();
    if thread.claimed() {
        std::panic::panic_any(Outcome::MissingFromScheduler);
    }
    // The row has exited; the section ends before the handoff.
    drop(custody);
    assert_eq!(thread.sections(), 0, "a section is still open at the handoff");
    std::panic::panic_any(Outcome::Exited);
}

@EXIT_BY_SIGNAL@

pub mod syscall {
    pub mod ptrace {
        /// Nobody traces the thread, so no tracer hears of its exit.
        pub fn exiting(_status: i32, _frame: &mut u64) {}
    }
}

/// The syscall return's check, down to its fatal-signal branch.
fn deliver_fatal_signal() {
    let frame = &mut 0u64;
    let current_thread_id = task::scheduler::current_thread_id().expect("a current thread");
    let mut manager_guard = crate::process::manager();
    if let Some(ref mut manager) = *manager_guard {
        if let Some((_pid, process)) = manager.find_process_by_thread_mut(current_thread_id) {
            @BRANCH@
        }
    }
    drop(manager_guard);
}

#[derive(Debug, Clone, Copy)]
enum Case { Overlap, ClaimedFirst, Alone }

fn run(case: Case) -> (Outcome, bool) {
    let thread: &'static task::thread::Thread = Box::leak(Box::new(task::thread::Thread {
        id: 612,
        kill_custody: core::sync::atomic::AtomicU64::new(0),
    }));
    CURRENT.with(|current| current.set(Some(thread)));
    PM_HELD.with(|held| held.set(false));
    PEER_DEFERRED.with(|deferred| deferred.set(false));
    PEER_WALK_REACHES_US.with(|reach| reach.set(matches!(case, Case::Overlap)));
    // A non-leader row of a group another thread's exit_group killed: its
    // SIGKILL was left pending while it was inside a syscall. A thread a kill
    // claims has that SIGKILL withdrawn (`claim_kill_locked`), so the claimed
    // case takes another fatal signal, SIGTERM at its default action.
    let sig = match case {
        Case::ClaimedFirst => signal::constants::SIGTERM,
        _ => signal::constants::SIGKILL,
    };
    PM.with(|pm| *pm.borrow_mut() = Some(process::ProcessManager {
        row: process::Process {
            id: process::ProcessId(444),
            thread: 612,
            name: "peer".into(),
            group_end_status: Some(0),
            thread_group_id: Some(440),
            pending: Some(sig),
        },
    }));
    if matches!(case, Case::ClaimedFirst) {
        assert!(thread.claim_for_kill(), "a thread in no section is claimed");
    }
    let outcome = std::panic::catch_unwind(deliver_fatal_signal)
        .expect_err("the fatal branch returned");
    let outcome = *outcome.downcast::<Outcome>().expect("a model outcome, not a failed assertion");
    (outcome, PEER_DEFERRED.with(|deferred| deferred.get()))
}

#[test]
fn a_signal_exit_is_never_claimed_away_from_its_own_handoff() {
    std::panic::set_hook(Box::new(|info| {
        if info.payload().downcast_ref::<Outcome>().is_none() {
            eprintln!("{info}");
        }
    }));
    let seen = [Case::Overlap, Case::ClaimedFirst, Case::Alone].map(|case| (case, run(case)));
    let expected = [
        // A peer's kill that reaches this row once the fatal signal is taken
        // finds the exit's section open: it is left pending, and the thread
        // ends its own row.
        (Case::Overlap, (Outcome::Exited, true)),
        // A thread a kill claimed before it took its signal must not act on
        // its own exit: it waits to be switched away.
        (Case::ClaimedFirst, (Outcome::SwitchedAway, false)),
        (Case::Alone, (Outcome::Exited, false)),
    ];
    assert_eq!(format!("{seen:?}"), format!("{expected:?}"), "(outcome, peer kill deferred) per case");
}
'''


class Arm64SignalExitCustody(unittest.TestCase):
    def test_signal_exit_against_a_peer_kill(self):
        entry = (ROOT / 'kernel/src/arch_impl/aarch64/syscall_entry.rs').read_text()
        thread = (ROOT / 'kernel/src/task/thread.rs').read_text()
        branch = item(entry, '            if let Some(sig) = crate::signal::delivery::take_fatal_default_signal(process) {')
        exit_by_signal = item(entry, 'fn exit_by_signal_aarch64(')
        constants = '\n'.join(constant(thread, name) for name in ('KILL_CLAIMED', 'KILL_PENDING', 'CUSTODY_COUNT'))
        code = (
            MODEL.replace('@CONSTANTS@', constants)
            .replace('@CLAIM_FOR_KILL@', item(thread, '    pub(crate) fn claim_for_kill(&self) -> bool {'))
            .replace('@TRY_ENTER@', item(thread, '    pub fn try_enter() -> Option<Self> {') + item(thread, '    const fn empty() -> Self {'))
            .replace('@CUSTODY@', item(thread, 'pub struct KillCustody {'))
            .replace('@DROP@', item(thread, 'impl Drop for KillCustody {'))
            .replace('@EXIT_BY_SIGNAL@', exit_by_signal)
            .replace('@BRANCH@', branch)
        )
        run_rust(self, code)


if __name__ == '__main__':
    unittest.main()
