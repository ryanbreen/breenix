#!/usr/bin/env python3
"""Run wait4, waitid, and the reports they wait for on the host.

kernel/src/syscall/wait.rs is compiled as it is, with the functions that report
a child to its parent copied out of process/manager.rs, signal/delivery.rs, and
task/process_task.rs, against stand-in rows. Another thread's reap is made to
land between a wait's scan and its claim, which on a machine is a race. Checked
as well: every thread of the parent is woken, by a reap too, a stop is reported
although the process's first thread has ended, a thread created while its
process is stopped starts stopped, and an exit closes the descriptors before the
row can be reaped. The end of a process, and of a PID namespace, is run with another
thread waiting, taking a tracee, or ending between any two steps of it (`mod ends`), and
what wait, waitid, and a pidfd say never goes back. The hold that shows an end has queued
SIGCHLD to whoever is to hear of it first, the parent or an outside tracer, once.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile

import host_namespaces

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    """The item that starts at `marker`, through its closing brace."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


def read(name):
    return (ROOT / "kernel/src" / name).read_text(encoding="utf-8")


manager, delivery, process_task = read("process/manager.rs"), read("signal/delivery.rs"), read("task/process_task.rs")
process, wait, signals = read("process/process.rs"), read("syscall/wait.rs"), read("syscall/signal.rs")
threadless = signals.index("static THREADLESS_ASKS")

# An exit's steps, in the order the parent can see them.
exit_steps = block(process_task, "fn thread_exit(")
steps = [exit_steps.index(step) for step in ("process.take_fd_entries()", "close_extracted_fds(fd_entries)",
                                            "process.terminate_minimal(exit_code)")]
assert steps == sorted(steps), "an exit makes its row a zombie before its descriptors are closed"
assert exit_steps.count("take_fd_entries") == exit_steps.count("close_extracted_fds") == 1

# A new thread has its creator's stop, on the signal state it keeps, before its
# row is published, and in the hold that publishes it. A new process has not.
clone = read("syscall/clone.rs")
INHERIT = "if is_thread {\n        crate::signal::delivery::inherit_stop(&mut child_process, parent);\n    }"
steps = [clone.index(step) for step in ("parent_cwd, parent_signals,\n    );", INHERIT,
                                        "manager.insert_process(row, child_pid, child_process);",
                                        "spawn_admitted(scheduler_thread, admission)")]
assert steps == sorted(steps), "a new thread is published before it has its creator's stop"
assert clone.count("inherit_stop(") == 1 and "child_process.signals = " not in clone
assert "drop(manager_guard)" not in clone[steps[0]:steps[2]], "a stop can land between the look and the publication"

# One function ends a trace, and so wakes whoever may wait for the tracee. `end_stop` drops one that has ended, once
# the thread has taken its tracer's last answer. Each reap is made after the trace has ended.
ENDS = re.compile(r"\btrace\s*\.take\(\)|\btrace\s*=\s*None|\btrace\.let_go\(|\btrace\.gone\s*=|\btrace\.former\s*=")
ends = {}
for path in sorted((ROOT / "kernel/src").rglob("*.rs")):
    source = path.read_text(encoding="utf-8")
    if "ptrace" in source and path != ROOT / "kernel/src/process/ptrace.rs" and ENDS.search(source):
        ends[str(path.relative_to(ROOT / "kernel/src"))] = len(ENDS.findall(source))
end_trace, ptrace_calls = block(manager, "fn end_trace("), read("syscall/ptrace.rs")
assert ends == {"process/manager.rs": len(ENDS.findall(end_trace)),
                "syscall/ptrace.rs": len(ENDS.findall(block(ptrace_calls, "fn end_stop(")))}, f"a trace ends elsewhere: {ends}"
assert manager.count(".child_waiters(of)") == end_trace.count(".child_waiters(of)") == 1
for reaps, count in ((block(manager, "fn exec_take_over_group("), 2), (block(wait, "fn complete_wait("), 2)):
    assert reaps.count(".end_trace(") == count and reaps.index("TraceEnd::Reaped") < reaps.index(".reap_row(")
assert "self.has_tracer(child)" in block(manager, "fn reap_if_unwaited(")

# Both ways out of a thread publish the end of its process in the hold in which the row ends, as `ends::hold` does here.
killed, locked = block(read("process/mod.rs"), "fn exit_process_and_retire("), block(manager, "fn exit_process_locked(")
for body, order in ((exit_steps, ["process.terminate_minimal(", ".settle_exit_children(", ".signal_tracer(pid)", ".reap_if_unwaited(pid)", ".process_ended(leader)", "PM lock dropped here"]),
                    (locked, ["process.terminate(", ".settle_exit_children("]),
                    (killed, ["pm.exit_process_locked(", ".signal_tracer(pid)", ".process_ended(leader)", "wake_group_parent("])):
    at = [body.index(step) for step in order]
    assert at == sorted(at), order

MANAGER = ["get_process", "get_process_mut", "thread_group_of", "group_rows", "group_rows_mut", "wait_children",
           "leader_waits_for_group", "group_has_other_live_rows", "child_waiters", "child_waiters_beside",
           "more_child_waiters", "child_waiters_after", "traces", "has_tracer", "held_for_tracer", "is_child_of", "tracees", "end_told_late", "take_traced_end",
           "end_trace", "abandoned_tracee", "parent_of_process",
           "report_exit", "reap_if_unwaited", "declines_zombies", "queue_end_signal",
           "first_of", "first_has_members", "is_ended_first", "surviving_thread", "thread_group_peer_ids",
           "settle_exit_children", "reparent_children_to_init", "mark_adopted", "take_adopted", "end_namespace",
           "take_namespace_end", "publish_end", "process_ended", "publish_end_of_first", "decide_zombie", "signal_end", "signal_tracer"]
DELIVERY = ["wake_traced", "child_exit_info", "notify_parent_of_job_change_locked", "mark_stopped", "inherit_stop", "stop_thread_group", "group_stop", "complete_stop_report"]
job_start = process.index("/// A stop or continue a parent has not yet collected")

# ptrace(2)'s states, without their own tests, which tools/process-needs-host-tests runs.
ptrace = read("process/ptrace.rs").split("#[cfg(test)]")[0]

harness = r'''
#![feature(allocator_api)]
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]
extern crate alloc;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct ProcessId(u64);
impl ProcessId {
    pub const fn new(id: u64) -> Self { ProcessId(id) }
    pub const fn as_u64(self) -> u64 { self.0 }
}

@@NAMESPACES@@
pub mod log {
    macro_rules! quiet { ($($t:tt)*) => {}; }
    pub(crate) use quiet as debug;
    pub(crate) use quiet as error;
}

#[derive(Default)]
pub struct Entry;
impl Entry { pub fn set_traced(&self, _: bool, _: bool) {} }
/// What a debugger has the processor do, which no wait asks about.
#[derive(Default)]
pub struct Debugged;
impl Debugged {
    pub fn set_step(&self, _: bool) {}
    pub fn stepped(&self) -> bool { false }
    pub fn clear_slots(&self) {}
}
#[derive(Default)]
pub struct Mirror { stopped: AtomicBool }
impl Mirror { pub fn set_job_stopped(&self, stopped: bool) { self.stopped.store(stopped, Ordering::Relaxed); } }
#[derive(Default)]
pub struct ThreadSignals {
    pub quiet_wait_query: AtomicU64,
    pub quiet_wait_mutations: AtomicU64,
    pub return_work: AtomicBool,
    pub mirror: Mirror,
    pub entry: Entry,
    pub debug: Debugged,
}
#[derive(Default)]
pub struct Action { pub flags: u64 }
impl Action { pub fn is_ignore(&self) -> bool { false } }
#[derive(Default)]
pub struct Signals { pub thread: ThreadSignals, action: Action, traced: bool }
impl Signals {
    pub fn is_traced(&self) -> bool { self.traced }
    pub fn set_traced(&mut self, traced: bool) { self.traced = traced; }
    pub fn set_owes(&self, _: bool) {}
    pub fn get_handler(&self, _sig: u32) -> &Action { &self.action }
    pub fn has_deliverable_signals(&self) -> bool { false }
    pub fn clear_pending(&mut self, _sig: u32) {}
}
#[derive(Default)]
pub struct Cpu { pub waited: Totals, exited: AtomicBool, reaped: AtomicBool }
/// How many of a process's threads have not ended (`LockOwner::live_rows`).
#[derive(Default)]
pub struct Count(AtomicUsize);
impl Count {
    pub fn live_rows(&self) -> usize { self.0.load(Ordering::Acquire) }
    pub fn leave(&self) { assert_ne!(self.0.fetch_sub(1, Ordering::AcqRel), 0); }
}
#[derive(Default)]
pub struct Totals;
impl Totals { pub fn read(&self) {} }
impl Cpu {
    pub fn split_ns(&self) -> (u64, u64) { (3, 4) }
    pub fn children_split_ns(&self) -> (u64, u64) { (0, 0) }
    @@PUBLISHED@@
}
pub struct Thread { pub id: u64 }
pub struct Cred { pub uid: Kuid, pub user_ns: UserNs }
impl Default for Cred { fn default() -> Self { Self { uid: Kuid::ROOT, user_ns: UserNs::FIRST } } }

@@JOB@@
@@ADOPTED@@
@@MEMBERS@@
@@REAPER@@
/// The nodes of a list that no step of an exit allocates (`process::child_list`).
type ChildList = Vec<ProcessId>;
#[derive(Default)]
pub struct Reaper { subreaper: bool }
impl Reaper { pub fn is_subreaper(&self) -> bool { self.subreaper } }

pub struct Row {
    pub id: ProcessId,
    pub parent: Option<ProcessId>,
    pub children: Vec<ProcessId>,
    pub thread_group_id: Option<u64>,
    pub exit_signal: u8,
    pub pgid: ProcessId,
    pub cred: Cred,
    pub job: JobControl,
    pub exit_code: Option<i32>,
    pub reaped: bool,
    pub adopted: Adopted,
    pub end_signalled: bool,
    pub main_thread: Option<Thread>,
    pub signals: Signals,
    pub cpu: Arc<Cpu>,
    pub lock_owner: Arc<Count>,
    pub trace: Option<Box<process::ptrace::Trace<ProcessId>>>,
    pub pid_ns: PidNs,
    pub exit_started: bool,
    pub members: Members,
    pub reaper: Reaper,
}
impl Row {
    @@ROW@@
    pub fn is_non_leader_thread(&self) -> bool { self.thread_group_id.is_some_and(|group| group != self.id.0) }
    pub fn is_terminated(&self) -> bool { self.exit_code.is_some() }
    pub fn is_tombstone(&self) -> bool { self.reaped }
    fn thread_group(&self) -> ProcessId { self.thread_group_id.map_or(self.id, ProcessId) }
    pub fn sends_sigchld(&self) -> bool { self.exit_signal == 17 }
    pub fn cr3_value(&self) -> Option<u64> { None }
}
type Process = Row;

trait Rows {
    fn live_row(&self, pid: &ProcessId) -> Option<&Row>;
    fn live_row_mut(&mut self, pid: &ProcessId) -> Option<&mut Row>;
    fn reaper_ancestor(&self, pid: &ProcessId, within: &PidNs) -> Option<(Option<ProcessId>, bool, bool)>;
}
impl Rows for BTreeMap<ProcessId, Row> {
    fn live_row(&self, pid: &ProcessId) -> Option<&Row> { self.get(pid).filter(|row| !row.reaped) }
    fn live_row_mut(&mut self, pid: &ProcessId) -> Option<&mut Row> { self.get_mut(pid).filter(|row| !row.reaped) }
    @@ANCESTOR@@
}

pub struct Manager { processes: BTreeMap<ProcessId, Row>, designated_init: Option<ProcessId> }
use process::manager::{ChildWaiters, GroupExited, ReapOutcome, TraceEnd, TraceEnded};
use process::ptrace;
impl Manager {
@@MANAGER@@
    pub fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Row)> {
        self.processes.values().find(|row| !row.reaped && row.main_thread.as_ref().unwrap().id == tid).map(|row| (row.id, row))
    }
    /// The production claim's outcome: one claimer of a row that has ended.
    pub fn reap_row(&mut self, pid: ProcessId, _reaper: ProcessId, _status: i32) -> process::manager::ReapOutcome {
        match self.processes.live_row_mut(&pid) {
            Some(row) if row.is_terminated() => row.reaped = true,
            _ => return process::manager::ReapOutcome::Refused,
        }
        let row = &self.processes[&pid];
        let pids = row.pid_ns.clone();
        if !row.is_non_leader_thread() { row.cpu.mark_reaped(); }
        self.publish_end_of_first(&pids);
        process::manager::ReapOutcome::Claimed(None)
    }
    // What an exit owes process groups, and children that asked for a signal, is in tests/process_group_host.py.
    fn mark_groups_orphaned_by_exit(&mut self, _: ProcessId, _: &ChildList) -> bool { false }
    fn mark_parent_ended(&mut self, _: ProcessId, _: &ChildList) -> bool { false }
    fn take_parent_death(&self) -> Option<(ProcessId, (u32, ProcessId, Kuid))> { None }
    pub fn queue_process_signal(&mut self, pid: ProcessId, _sig: u32, info: signal::origin::Origin) -> Option<u64> {
        TOLD.lock().unwrap().push((pid.0, info.0));
        None
    }
    fn signal_wake(&self, _: ProcessId, _: u32) -> Option<u64> { None }
}

static MANAGER: Mutex<Option<Manager>> = Mutex::new(None);
/// The thread whose system call runs.
static CURRENT: AtomicU64 = AtomicU64::new(0);
/// The threads woken for a child's change, in order.
static WOKEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// Acquisitions of PROCESS_MANAGER left before another thread reaps this PID, or
/// as its tracer, 30, takes its end.
static RIVAL: Mutex<Option<(usize, u64)>> = Mutex::new(None);
/// Who was sent SIGCHLD, and for which child.
static TOLD: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
/// The threads that were sent SIGKILL and have not run since.
static KILLED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

pub mod process {
    pub use crate::{Manager as ProcessManager, ProcessId, Row as Process};
@@PROCESS@@    pub mod process { pub use crate::{Adopted, JobReport, Row as Process}; }
    pub mod ptrace {
@@PTRACE@@
    }
    pub mod manager {
        use crate::{ProcessId, Row as Process};
        pub enum ReapOutcome { Claimed(Option<Process>), Refused }
        pub @@GROUP_EXITED@@
        pub @@TRACE_END@@
        pub @@TRACE_ENDED@@
        @@SETTLE@@
        @@WAITERS@@
    }
    pub fn manager() -> crate::MutexGuard<'static, Option<crate::Manager>> {
        let mut guard = crate::MANAGER.lock().unwrap();
        let mut rival = crate::RIVAL.lock().unwrap();
        *rival = match *rival {
            Some((0, pid)) => {
                let (manager, pid) = (guard.as_mut().unwrap(), ProcessId(pid));
                if manager.held_for_tracer(pid) {
                    let _ = manager.end_trace(pid, crate::process::manager::TraceEnd::LetGo(0, (0, 0)));
                } else {
                    let _ = manager.reap_row(pid, ProcessId(0), 0);
                }
                None
            }
            Some((left, pid)) => Some((left - 1, pid)),
            None => None,
        };
        guard
    }
    pub fn with_process_manager<R>(f: impl FnOnce(&mut crate::Manager) -> R) -> Option<R> {
        let found = manager().as_mut().map(f);
        crate::ends::after_a_hold();
        found
    }
    pub fn process_manager_mutations() -> u64 { 0 }
}

mod memory {
    pub mod oom {
        pub fn note_changed() {}
    }
}
pub mod task {
    pub mod scheduler {
        pub struct Current;
        pub struct CurrentThread { pub blocked_in_syscall: bool }
        impl CurrentThread { pub fn set_ready(&mut self) {} }
        impl Current {
            pub fn block_current_for_child_exit(&mut self) {}
            pub fn current_thread_mut(&mut self) -> Option<&mut CurrentThread> { None }
            /// Every thread but the caller is blocked.
            pub fn thread_may_run(&self, _tid: u64) -> bool { false }
            pub fn block_ready_user_thread(&mut self, _tid: u64) -> bool { false }
            pub fn kick_thread(&mut self, _tid: u64) {}
        }
        pub fn with_current<R>(f: impl FnOnce(&mut Current) -> R) -> Option<R> { Some(f(&mut Current)) }
        pub fn with_scheduler<R>(f: impl FnOnce(&mut Current) -> R) -> Option<R> { Some(f(&mut Current)) }
        pub fn thread_may_run(_tid: u64) -> bool { false }
        pub fn park_for_stop(_tid: u64, _caller: bool) -> bool { false }
        pub fn current_thread_id() -> Option<u64> { Some(crate::CURRENT.load(crate::Ordering::Relaxed)) }
        pub fn yield_current() { panic!("the wait slept with a child to report") }
        pub fn wake_for_child_exit(tid: u64) { crate::WOKEN.lock().unwrap().push(tid); }
        pub fn wake_for_signal(_tid: u64, _child_exit: bool) {}
        pub const MAX_CPUS: usize = 8;
        pub fn current_cpu() -> usize { 0 }
    }
    pub mod thread {
        /// Each thread counts its own calls (`ThreadSignals::survivor_asks`).
        pub struct Asks { pub survivor_asks: std::sync::atomic::AtomicU32 }
        static ASKS: [Asks; 2048] = [const { Asks { survivor_asks: std::sync::atomic::AtomicU32::new(0) } }; 2048];
        pub fn share_current_thread_signals() -> Option<&'static Asks> {
            super::scheduler::current_thread_id().map(|tid| &ASKS[tid as usize])
        }
        pub fn current_pid_ns() -> crate::PidNs { crate::PidNs::FIRST }
        pub fn current_thread_signals() -> Option<&'static crate::ThreadSignals> { None }
    }
    pub mod usage {
        pub struct Usage;
        impl Usage {
            pub fn merge(&mut self, _: ()) {}
            pub fn abi(&self, (user, system): (u64, u64)) -> [i64; 18] {
                let mut words = [0; 18];
                (words[1], words[3]) = (user as i64, system as i64);
                words
            }
        }
        pub fn group(_: &crate::Manager, _: &crate::Cpu) -> Usage { Usage }
    }
    pub mod process_task {
        use super::scheduler;
        use crate::process::ProcessId;
        pub(crate) @@WAKE@@
        pub(crate) @@WAKE_PARENT@@
    }
}
pub mod tracing { pub mod providers { pub use crate::gone as teardown; pub mod process {
    pub fn trace_waitpid_block(_: u16, _: u16) {}
    pub fn trace_waitpid_wake(_: u16, _: u16) {}
} } }
pub mod per_cpu {
    pub fn preemption_release() {}
    pub fn preemption_hold() {}
}
pub mod arch_impl { pub mod aarch64 { pub mod ttbr0 { pub fn restore_process_ttbr0(_: u64) {} } } }
pub fn arch_halt_while_blocked() {}
pub fn arch_without_interrupts<T>(f: impl FnOnce() -> T) -> T { f() }
pub mod gone { pub fn record_init_reparent(_: usize, _: bool) {} }

pub mod signal {
    #[path = "@@ROOT@@/kernel/src/signal/constants.rs"]
    pub mod constants;
    pub mod types {
        use super::constants::*;
        pub @@CHILD_STATUS@@
    }
    pub struct SigInfo;
    impl SigInfo { pub fn kernel() -> Self { SigInfo } }
    pub mod origin {
        pub struct Origin(pub u64);
        impl From<super::SigInfo> for Origin { fn from(_: super::SigInfo) -> Self { Origin(0) } }
        impl Origin {
            pub fn child(_code: i32, child: &crate::Row, _status: i32) -> Self { Origin(child.id.0) }
        }
    }
    pub mod delivery {
        use super::{constants::*, types::child_exit_code_status, origin::Origin, SigInfo};
        use crate::process::{process::{JobReport, Process}, ProcessId, ProcessManager};
        #[derive(Clone, Copy)]
        pub @@NOTIFICATION@@
        @@DELIVERY@@
        pub fn stop(manager: &mut ProcessManager, pid: ProcessId, sig: u32, caller: Option<u64>) {
            stop_thread_group(manager, pid, sig, caller);
        }
        pub fn inherit(thread: &mut Process, creator: &Process) {
            inherit_stop(thread, creator);
        }
    }
}

pub mod syscall {
    #[path = "@@ROOT@@/kernel/src/syscall/errno.rs"]
    pub mod errno;
    #[path = "@@ROOT@@/kernel/src/syscall/pidfd_rules.rs"]
    pub mod pidfd_rules;
    #[path = "@@ROOT@@/kernel/src/syscall/clone_rules.rs"]
    pub mod clone_rules;
    #[derive(Debug, PartialEq)]
    pub enum SyscallResult { Ok(u64), Err(u64) }
    pub mod userptr {
        pub fn copy_to_user<T: Copy>(to: *mut T, value: &T) -> Result<(), u64> {
            unsafe { to.write_unaligned(*value) };
            Ok(())
        }
    }
    pub mod pidfd {
        pub struct Target { pub nonblocking: bool, pub pid: crate::ProcessId }
        pub fn target(_fd: i32) -> Result<Target, u64> { Err(9) }
        pub fn ended_or_reaped() {}
        use crate::{process::ProcessManager, ProcessId};
        use super::pidfd_rules::Life;
        pub @@LIFE@@
    }
    pub fn check_signals_for_restartable_wait() -> Option<i32> { None }
    pub mod wait {
@@WAIT@@
    }
    pub mod ptrace {
        use crate::process::{manager::TraceEnd, ptrace::{self, option}, with_process_manager};
        use crate::signal::constants::SIGKILL;
        pub(crate) @@RELEASE_ONE@@
    }
    /// What an exit leaves to do. A SIGKILL is noted, and ends its process when that runs next.
    pub mod signal {
        use crate::signal::{constants::{SIGKILL, SI_USER}, SigInfo};
        use crate::{Kuid, ProcessId};
        enum Origin { From { code: i32, process: ProcessId, user: Kuid, word: u64 }, Kernel }
        impl From<SigInfo> for Origin { fn from(_: SigInfo) -> Self { Self::Kernel } }
        enum Sender { Kernel }
        fn signal_orphaned_groups() {}
        pub fn signal_process_from_kernel(pid: ProcessId, _: u32) { crate::KILLED.lock().unwrap().push(pid.0); }
        fn send_signal_to_process(pid: ProcessId, sig: u32, _: &Sender, _: Origin) { signal_process_from_kernel(pid, sig); }
        fn send_signal_to_each(member: impl Fn(&crate::Row) -> bool, sig: u32, _: &Sender, _: Origin) {
            let all = |m: &mut crate::Manager| m.processes.values().filter(|row| member(row)).map(|row| row.id).collect::<Vec<_>>();
            crate::process::with_process_manager(all).unwrap().into_iter().for_each(|pid| signal_process_from_kernel(pid, sig));
        }
@@SURVIVORS@@
    }
}

use syscall::wait::{sys_waitid, sys_waitpid, WEXITED, WNOHANG, WNOWAIT, WUNTRACED};
use syscall::SyscallResult;
const ECHILD: SyscallResult = SyscallResult::Err(10);

/// Thread `id` of process `group`, whose row's parent is `parent`.
fn row(id: u64, group: u64, parent: u64) -> Row {
    Row {
        id: ProcessId(id), parent: Some(ProcessId(parent)), children: Vec::new(), thread_group_id: Some(group), exit_signal: 17,
        pgid: ProcessId(group), cred: Cred::default(), job: JobControl::default(), exit_code: None, reaped: false, adopted: Adopted::Settled, end_signalled: false,
        main_thread: Some(Thread { id: id + 1000 }), signals: Signals::default(), cpu: Default::default(), lock_owner: Default::default(), trace: None, pid_ns: PidNs::FIRST, exit_started: false,
        members: Members::Free, reaper: Reaper::default(),
    }
}

/// Install `rows`, each on its parent's list, with row `caller` making the calls. The end of each process that has none
/// left to run is published.
fn install(rows: Vec<Row>, caller: u64) {
    let mut processes: BTreeMap<_, _> = rows.into_iter().map(|row| (row.id, row)).collect();
    let mut shared: BTreeMap<ProcessId, (Arc<Cpu>, Arc<Count>)> = BTreeMap::new();
    for row in processes.values_mut() {
        let (cpu, count) = shared.entry(row.thread_group()).or_default();
        count.0.fetch_add(!row.is_terminated() as usize, Ordering::Relaxed);
        (row.cpu, row.lock_owner) = (cpu.clone(), count.clone());
    }
    let children: Vec<_> = processes.values().filter(|row| row.thread_group_id == Some(row.id.0)).map(|row| (row.id, row.parent)).collect();
    for (child, parent) in children {
        if let Some(parent) = parent.and_then(|parent| processes.get_mut(&parent)) { parent.children.push(child); }
    }
    let mut manager = Manager { processes, designated_init: None };
    for leader in shared.into_keys() { manager.publish_end(leader); }
    *MANAGER.lock().unwrap() = Some(manager);
    CURRENT.store(caller + 1000, Ordering::Relaxed);
    WOKEN.lock().unwrap().clear();
    *RIVAL.lock().unwrap() = None;
    KILLED.lock().unwrap().clear();
    TOLD.lock().unwrap().clear();
}

/// The end of a process and of a PID namespace, in every order of its steps: each hold of PROCESS_MANAGER is one, and
/// between any two another thread may wait, or end, and run what that leaves to do.
mod ends {
    use super::*;
    use super::syscall::{pidfd, pidfd_rules::{published_life, readiness}};
    use std::cell::Cell;
    thread_local! {
        /// The holds until the other thread begins. None: nothing is looked at.
        static BEFORE: Cell<Option<u32>> = const { Cell::new(None) };
        /// What it does after each hold from then on.
        static OTHER: Cell<fn()> = const { Cell::new(|| ()) };
        static BUSY: Cell<bool> = const { Cell::new(false) };
        /// The first process was waited for.
        static TAKEN: Cell<bool> = const { Cell::new(false) };
        /// Its parent declines zombies.
        static DECLINES: Cell<bool> = const { Cell::new(false) };
        /// Who hears of the end first: its parent, or a tracer outside.
        static HEARS: Cell<u64> = const { Cell::new(PARENT) };
        /// What its pidfd said last, and whether its parent was told by waitid that it has ended.
        static SAID: Cell<(i16, bool)> = const { Cell::new((0, false)) };
        static ACCOUNT: Cell<Option<Arc<Cpu>>> = const { Cell::new(None) };
    }
    const PARENT: u64 = 10;
    const FIRST: u64 = 100;
    /// A second thread of it.
    const THREAD: u64 = 101;
    const OUTSIDER: u64 = 30;

    pub fn after_a_hold() {
        let Some(before) = BEFORE.get() else { return };
        if BUSY.replace(true) { return; }
        nobody_names_a_parent_that_is_gone();
        no_answer_goes_back();
        BEFORE.set(Some(before.saturating_sub(1)));
        if before == 0 {
            OTHER.get()();
            no_answer_goes_back();
        }
        BUSY.set(false);
    }
    fn nobody_names_a_parent_that_is_gone() {
        let guard = MANAGER.lock().unwrap();
        let rows = &guard.as_ref().unwrap().processes;
        for row in rows.values().filter(|row| !row.reaped && !row.is_non_leader_thread()) {
            assert!(row.parent.is_none_or(|parent| rows.live_row(&parent).is_some()), "{:?} names {:?}, which is gone", row.id, row.parent);
        }
    }
    /// The first process's pidfd says the same with PROCESS_MANAGER free and busy, and never less than before. waitid
    /// with WNOWAIT finds the end as soon as the pidfd does and until the first is taken, or never if the parent declines
    /// zombies.
    fn no_answer_goes_back() {
        let cpu = ACCOUNT.take().unwrap();
        let exact = pidfd::life(MANAGER.lock().unwrap().as_ref().unwrap(), ProcessId(FIRST), false);
        let published = published_life(false, cpu.exited(), false, cpu.reaped());
        let polled = readiness(Some(exact), published);
        assert_eq!(polled, readiness(None, published), "a poll depends on who holds the lock");
        // What a tracer has not taken yet, the parent does not find.
        let waits = parent_runs() && !cpu.reaped() && HEARS.get() == PARENT;
        ACCOUNT.set(Some(cpu));
        let (before, found_before) = SAID.get();
        assert_eq!(polled & before, before, "a pidfd that was readable is not");
        let found = found_by_the_parent();
        assert!(!(found && DECLINES.get()), "found by a parent that declines zombies");
        if waits {
            assert!(found || !found_before, "an end that waitid told of has gone");
            assert!(DECLINES.get() || found == (polled != 0), "waitid and the pidfd differ");
        }
        let told = TOLD.lock().unwrap().contains(&(HEARS.get(), FIRST));
        assert!(told || polled == 0 || !parent_runs(), "an end is shown and has not queued its signal");
        SAID.set((polled, found));
    }
    fn parent_runs() -> bool { !MANAGER.lock().unwrap().as_ref().unwrap().processes[&ProcessId(PARENT)].is_terminated() }
    fn found_by_the_parent() -> bool {
        let mut info = [0i32; 32];
        let to_info = info.as_mut_ptr() as u64;
        as_thread(PARENT, || sys_waitid(1, FIRST, to_info, WEXITED | WNOWAIT | WNOHANG) == SyscallResult::Ok(0)) && info[4] == FIRST as i32
    }
    fn as_thread<T>(pid: u64, call: impl FnOnce() -> T) -> T {
        let running = CURRENT.swap(pid + 1000, Ordering::Relaxed);
        let done = call();
        CURRENT.store(running, Ordering::Relaxed);
        done
    }
    /// `caller` waits for `child` and does not sleep. Whether it was there to take.
    fn wait_as(caller: u64, child: u64) -> bool {
        let taken = as_thread(caller, || sys_waitpid(child as i64, 0, WNOHANG, 0)) == SyscallResult::Ok(child);
        if taken && child == FIRST { TAKEN.set(true); }
        taken
    }
    /// A hold in which row `pid` ends, or in which a kill has ended it, and what is done after: of the thread itself
    /// (`process_task::thread_exit`), or of a kill before that (`process::exit_process_and_retire`).
    fn hold(pid: u64, kill: bool) {
        let pid = ProcessId(pid);
        let left = process::with_process_manager(|m| {
            let row = m.processes.live_row_mut(&pid)?;
            if !row.is_terminated() {
                (row.exit_started, row.exit_code) = (true, Some(0));
                row.lock_owner.leave();
            }
            let leader = row.thread_group();
            let owed = m.settle_exit_children(pid, true);
            let _ = m.signal_tracer(pid);
            if !kill && leader != pid { let _ = m.reap_if_unwaited(pid); }
            Some((owed, m.process_ended(leader)))
        });
        let Some((owed, told)) = left.unwrap() else { return };
        if let Some(told) = told { task::process_task::wake_group_parent(told, pid); }
        if owed { syscall::signal::signal_survivors(); }
    }
    fn runs(pid: u64) -> bool {
        MANAGER.lock().unwrap().as_ref().unwrap().processes.live_row(&ProcessId(pid)).is_some_and(|row| !row.is_terminated())
    }
    fn exit(pid: u64) {
        if runs(pid) { as_thread(pid, || hold(pid, false)); }
    }
    fn kill(pid: u64) {
        if runs(pid) { as_thread(pid, || [true, false].map(|kill| hold(pid, kill))); }
    }
    /// Those that were sent SIGKILL end, the last first if `backwards`.
    fn run_the_killed(backwards: bool) {
        loop {
            let mut killed = std::mem::take(&mut *KILLED.lock().unwrap());
            if killed.is_empty() { return; }
            if backwards { killed.reverse(); }
            killed.into_iter().for_each(kill);
        }
    }
    fn inside(ns: &PidNs, mut row: Row) -> Row {
        if row.thread_group() == row.id && !ns.is_first() { ns.enter(row.id, &[], &|_| true).unwrap(); }
        row.pid_ns = ns.clone();
        row
    }
    /// The first process with a second thread and the `others`, its parent, one outside, and init.
    fn begin(threads: bool, declines: bool, others: impl FnOnce(&PidNs) -> Vec<Row>) {
        begin_in(&PidNs::new(&PidNs::FIRST, UserNs::FIRST, 9, None).unwrap(), threads, declines, others);
    }
    fn begin_in(ns: &PidNs, threads: bool, declines: bool, others: impl FnOnce(&PidNs) -> Vec<Row>) {
        let mut parent = row(PARENT, PARENT, 1);
        if declines { parent.signals.action.flags = signal::constants::SA_NOCLDWAIT; }
        let mut rows = vec![Row { parent: None, ..row(1, 1, 1) }, parent, row(OUTSIDER, OUTSIDER, 1), inside(ns, row(FIRST, FIRST, PARENT))];
        if threads { rows.push(inside(ns, row(THREAD, FIRST, FIRST))); }
        rows.extend(others(ns));
        install(rows, FIRST);
        let mut guard = MANAGER.lock().unwrap();
        let manager = guard.as_mut().unwrap();
        manager.designated_init = Some(ProcessId(1));
        ACCOUNT.set(Some(manager.processes[&ProcessId(FIRST)].cpu.clone()));
        TAKEN.set(false);
        DECLINES.set(declines);
        HEARS.set(PARENT);
        SAID.set((0, false));
    }
    fn left() -> Vec<u64> {
        let guard = MANAGER.lock().unwrap();
        guard.as_ref().unwrap().processes.values().filter(|row| !row.reaped && row.id.0 >= FIRST).map(|row| row.id.0).collect()
    }
    /// Run `case`, which ends with nobody of the first process and its namespace left, with `other` done from each step on.
    /// Whoever is the parent then is sent one SIGCHLD.
    fn from_each_step(other: fn(), case: impl Fn()) {
        OTHER.set(other);
        for before in 0.. {
            BEFORE.set(Some(before));
            case();
            let more = BEFORE.replace(None).unwrap();
            assert_eq!(left(), [0u64; 0], "left when the other thread begins after {before} steps");
            let told: Vec<_> = TOLD.lock().unwrap().iter().filter(|told| told.1 == FIRST).map(|told| told.0).collect();
            assert!(told == [PARENT] || HEARS.get() != PARENT && told == [HEARS.get(), PARENT] || !parent_runs() && matches!(told[..], [1] | [PARENT, 1]), "told {told:?}, after {before} steps");
            if more > 0 { return; }
        }
    }
    fn the_parent_waits() { wait_as(PARENT, FIRST); }
    /// It is waited for now, by its parent or by init, if it was not before.
    fn taken_at_last(declines: bool) {
        let parent = if parent_runs() { PARENT } else { 1 };
        assert!(TAKEN.get() || wait_as(parent, FIRST) || declines, "the parent has nothing to wait for");
    }

    /// With children that ended before it, that run on, and that are the first processes of further namespaces; with and
    /// without a second thread, whichever ends last; with a parent that wants no zombies; and with one that ends
    /// at any moment.
    #[test]
    fn the_end_of_a_namespace_leaves_nobody() {
        for (threads, thread_last) in [(false, false), (true, false), (true, true)] {
            for (declines, backwards) in [(false, false), (false, true), (true, false)] {
                for other in [the_parent_waits, || exit(PARENT)] {
                    from_each_step(other, || {
                        begin(threads, declines, |ns| {
                            let inner = PidNs::new(ns, UserNs::FIRST, 10, None).unwrap();
                            let mut all = vec![inside(ns, exited(row(102, 102, FIRST), 3)), inside(ns, exited(row(103, 103, FIRST), 0))];
                            all.extend([(104, FIRST), (105, 104)].map(|(id, parent)| inside(ns, row(id, id, parent))));
                            // 104 has made a namespace in this one, whose first process is 106.
                            all.extend([(106, 104), (107, 106)].map(|(id, parent)| inside(&inner, row(id, id, parent))));
                            all.push(inside(&inner, exited(row(108, 108, 106), 0)));
                            all
                        });
                        let mut order = if threads { vec![FIRST, THREAD] } else { vec![FIRST] };
                        if !thread_last { order.reverse(); }
                        order.into_iter().for_each(exit);
                        run_the_killed(backwards);
                        taken_at_last(declines);
                    });
                }
            }
        }
    }

    /// Someone outside has a child in the namespace that has ended, or traces one: the first process is waited for once
    /// that one is, or once the outsider has ended (Linux 7.0 answered so).
    #[test]
    fn a_member_that_somebody_outside_keeps_holds_the_first() {
        for traced in [false, true] {
            for ends in [false, true] {
                from_each_step(the_parent_waits, || {
                    begin(true, false, |ns| {
                        let mut kept = row(102, 102, if traced { FIRST } else { OUTSIDER });
                        if traced { kept = traced_by(kept, OUTSIDER, OUTSIDER); }
                        vec![inside(ns, kept)]
                    });
                    exit(FIRST);
                    exit(THREAD);
                    run_the_killed(false);
                    assert!(!TAKEN.get() && !wait_as(PARENT, FIRST), "taken before the one that is kept, traced {traced}");
                    if ends {
                        exit(OUTSIDER);
                        // Init takes what the outsider left.
                        assert_eq!(wait_as(1, 102), !traced);
                    } else {
                        assert!(wait_as(OUTSIDER, 102));
                    }
                    taken_at_last(false);
                });
            }
        }
    }

    /// The first thread of 102 has ended, and somebody outside traces its other one, 103, the last of the namespace to be
    /// killed. The tracer takes 103 at any moment, also between the hold in which the kill ends it and the one in which
    /// the thread itself leaves, and 102 goes all the same.
    #[test]
    fn a_tracer_takes_the_last_thread_of_a_group() {
        from_each_step(|| { wait_as(OUTSIDER, 103); }, || {
            begin(false, false, |ns| {
                vec![inside(ns, row(102, 102, FIRST)), inside(ns, traced_by(row(103, 102, 102), OUTSIDER, OUTSIDER))]
            });
            exit(102);
            exit(FIRST);
            run_the_killed(false);
            wait_as(OUTSIDER, 103);
            taken_at_last(false);
        });
    }

    /// Somebody outside traces the first process, whose end comes as the last other process is reaped. The tracer waits
    /// at any moment, and is sent SIGCHLD all the same, and before that wait finds the end. The parent hears once the
    /// tracer has waited.
    #[test]
    fn a_tracer_that_waits_early_is_sent_its_signal() {
        from_each_step(|| { wait_as(OUTSIDER, FIRST); TAKEN.set(false); }, || {
            begin(false, false, |ns| vec![inside(ns, exited(row(102, 102, FIRST), 3)), inside(ns, row(103, 103, FIRST))]);
            HEARS.set(OUTSIDER);
            {
                let mut guard = MANAGER.lock().unwrap();
                let first = guard.as_mut().unwrap().processes.remove(&ProcessId(FIRST)).unwrap();
                guard.as_mut().unwrap().processes.insert(ProcessId(FIRST), traced_by(first, OUTSIDER, OUTSIDER));
            }
            exit(FIRST);
            run_the_killed(false);
            wait_as(OUTSIDER, FIRST);
            TAKEN.set(false);
            taken_at_last(false);
        });
    }

    /// A parent that declines zombies never finds the first process, with an ended child that is reaped only as it ends.
    /// Nor does one of any other process that ends by itself or by a kill, whichever of its threads is the last, and
    /// one that does not decline them finds it from the moment on that its pidfd is readable.
    #[test]
    fn a_parent_that_declines_zombies_finds_none() {
        from_each_step(the_parent_waits, || {
            begin(false, true, |ns| vec![inside(ns, exited(row(102, 102, FIRST), 3))]);
            exit(FIRST);
        });
        for (declines, first) in [(false, FIRST), (false, THREAD), (true, FIRST), (true, THREAD)] {
            for end in [exit, kill] {
                for other in [the_parent_waits, || exit(PARENT)] {
                    from_each_step(other, || {
                        begin_in(&PidNs::FIRST, true, declines, |_| vec![]);
                        [first, FIRST, THREAD].into_iter().for_each(end);
                        taken_at_last(declines);
                    });
                }
            }
        }
    }

    /// The last other process of the namespace is reaped, and before anything else is done waitid with WNOWAIT and the
    /// pidfd tell of the end of the first. A poll while another processor holds PROCESS_MANAGER does too, then and later.
    #[test]
    fn a_pidfd_that_is_readable_stays_so() {
        begin(false, false, |ns| vec![inside(ns, exited(row(102, 102, FIRST), 3))]);
        exit_of_the_first_without_what_it_leaves();
        no_answer_goes_back();
        assert_eq!(SAID.get(), (0, false), "102 has not been reaped");
        let (child, told) = process::with_process_manager(|m| m.take_adopted()).unwrap().unwrap();
        assert_eq!(child, ProcessId(102));
        no_answer_goes_back();
        assert_eq!(SAID.get(), (1, true));
        task::process_task::wake_group_parent(told, child);
        syscall::signal::signal_survivors();
        no_answer_goes_back();
        assert_eq!(SAID.get(), (1, true));
        assert!(wait_as(PARENT, FIRST));
    }
    fn exit_of_the_first_without_what_it_leaves() {
        process::with_process_manager(|m| {
            let row = m.processes.live_row_mut(&ProcessId(FIRST)).unwrap();
            row.exit_code = Some(7);
            row.lock_owner.leave();
            assert!(m.settle_exit_children(ProcessId(FIRST), true));
            assert!(m.process_ended(ProcessId(FIRST)).is_none());
        });
    }
}

/// waitpid(2): without __WALL a wait asks only about children whose end sends
/// SIGCHLD, and with __WCLONE only about the others.
#[test]
fn a_child_of_another_exit_signal_is_waited_for_with_wclone() {
    const WCLONE: u32 = 0x8000_0000;
    const WALL: u32 = 0x4000_0000;
    let other = |id, exit_signal| Row { exit_signal, ..exited(row(id, id, 10), 1) };
    let rows = || vec![row(10, 10, 1), other(21, 0), other(22, 10), other(23, 17)];
    install(rows(), 10);
    assert_eq!(sys_waitpid(-1, 0, 0, 0), SyscallResult::Ok(23));
    assert_eq!(sys_waitpid(-1, 0, 0, 0), ECHILD);
    assert_eq!(sys_waitpid(21, 0, WCLONE, 0), SyscallResult::Ok(21));
    assert_eq!(sys_waitpid(-1, 0, WALL, 0), SyscallResult::Ok(22));
    install(rows(), 10);
    assert_eq!(sys_waitpid(23, 0, WCLONE, 0), ECHILD);
}

fn exited(mut row: Row, code: i32) -> Row { row.exit_code = Some(code); row }

/// Process 10, whose thread 11 calls, has these children; another of its
/// threads reaps 21 as the call takes PROCESS_MANAGER for the time after
/// `before` others.
fn with_rival(children: &[(u64, i32)], before: usize) {
    let mut rows = vec![row(10, 10, 1), row(11, 10, 1)];
    rows.extend(children.iter().map(|&(id, code)| exited(row(id, id, 10), code)));
    install(rows, 11);
    *RIVAL.lock().unwrap() = Some((before, 21));
}

/// A wait whose child another thread reaps first reports the next child, and
/// ECHILD only when none is left (POSIX wait: ECHILD, "no existing unwaited-for
/// child processes").
#[test]
fn a_wait_that_loses_a_child_reports_the_next() {
    let (mut status, mut usage) = (0i32, [0i64; 18]);
    let (to_status, to_usage) = (&mut status as *mut i32 as u64, &mut usage as *mut _ as u64);
    with_rival(&[(21, 1), (22, 2)], 1);
    assert_eq!(sys_waitpid(-1, to_status, 0, 0), SyscallResult::Ok(22));
    assert_eq!(status, 2 << 8);
    assert_eq!(sys_waitpid(-1, to_status, 0, 0), ECHILD);
    // Before the usage is read, and between that and the claim.
    for before in [1, 2] {
        with_rival(&[(21, 1), (22, 2)], before);
        usage = [0; 18];
        assert_eq!(sys_waitpid(-1, to_status, 0, to_usage), SyscallResult::Ok(22), "after {before} acquisitions");
        assert_eq!((usage[1], usage[3]), (3, 4));
    }
    with_rival(&[(21, 1)], 1);
    status = 77;
    assert_eq!(sys_waitpid(-1, to_status, 0, 0), ECHILD);
    assert_eq!(status, 77, "a wait that reaped nothing wrote a status");
    let mut info = [0i32; 32];
    with_rival(&[(21, 1), (22, 2)], 1);
    assert_eq!(sys_waitid(0, 0, &mut info as *mut _ as u64, WEXITED), SyscallResult::Ok(0));
    assert_eq!((info[0], info[4], info[6]), (17, 22, 2), "si_signo, si_pid, and si_status");
}

/// A process that declines zombies adopted 21, which had ended, and has not been
/// told: 21 is no child for a wait, by either call, and stays for the reap.
#[test]
fn a_wait_passes_over_a_zombie_its_process_declined() {
    let mut info = [0i32; 32];
    let to_info = &mut info as *mut _ as u64;
    for adopted in [Adopted::Unseen, Adopted::Untold, Adopted::Declined] {
        let declined = adopted == Adopted::Declined;
        let mut child = exited(row(21, 21, 10), 1);
        child.adopted = adopted;
        install(vec![row(10, 10, 1), child], 10);
        let found = |pid| if declined { ECHILD } else { SyscallResult::Ok(pid) };
        assert_eq!(sys_waitid(1, 21, to_info, WEXITED | WNOWAIT), found(0));
        assert_eq!(sys_waitpid(-1, 0, WNOHANG, 0), found(21));
        assert_eq!(MANAGER.lock().unwrap().as_ref().unwrap().get_process(ProcessId(21)).is_some(), declined);
    }
}

/// A child's change wakes every thread of its parent's process that is left,
/// however many there are.
#[test]
fn every_thread_of_the_parent_is_woken() {
    for threads in [1u64, 8, 9, 16, 21] {
        let mut rows: Vec<_> = (100..100 + threads).map(|id| row(id, 100, 1)).collect();
        rows.extend([exited(row(99, 100, 1), 0), row(300, 300, 1), exited(row(301, 301, 100), 0)]);
        install(rows, 100);
        let waiters = process::with_process_manager(|m| m.child_waiters(ProcessId(100))).unwrap();
        task::process_task::wake_child_waiters(waiters, ProcessId(301));
        assert_eq!(*WOKEN.lock().unwrap(), (1100..1100 + threads).collect::<Vec<_>>());
    }
}

/// A reap wakes the parent's other threads: what they wait for may be gone. A
/// thread that waits for the reaped child to stop had looked at it before, when
/// it had only exited, and slept. A wait that leaves the child wakes nobody.
#[test]
fn a_reap_wakes_the_other_threads() {
    let mut info = [0i32; 32];
    let to_info = &mut info as *mut _ as u64;
    for threads in [1u64, 2, 9, 12] {
        for by_waitid in [false, true] {
            let mut rows: Vec<_> = (10..10 + threads).map(|id| row(id, 10, 1)).collect();
            rows.push(exited(row(41, 41, 10), 3));
            install(rows, 10);
            assert_eq!(sys_waitid(1, 41, to_info, WEXITED | WNOWAIT), SyscallResult::Ok(0));
            assert_eq!(sys_waitid(1, 41, to_info, WUNTRACED | WNOHANG), SyscallResult::Ok(0));
            assert_eq!(*WOKEN.lock().unwrap(), [0u64; 0]);
            if by_waitid {
                assert_eq!(sys_waitid(1, 41, to_info, WEXITED), SyscallResult::Ok(0));
            } else {
                assert_eq!(sys_waitpid(41, 0, 0, 0), SyscallResult::Ok(41));
            }
            assert_eq!(*WOKEN.lock().unwrap(), (1011..1010 + threads).collect::<Vec<_>>());
            CURRENT.store(1009 + threads, Ordering::Relaxed);
            assert_eq!(sys_waitid(1, 41, to_info, WUNTRACED), ECHILD);
        }
    }
}

/// A thread made after its process has stopped is stopped too, whichever
/// thread took the stop and whichever live one makes it; one of a running
/// process is not. The stop its creator carries is all it needs: a stop marks
/// every live row, so none can hand on a stop it missed.
#[test]
fn a_new_thread_has_the_stop_of_its_process() {
    for stopper in [None, Some(20), Some(21), Some(23)] {
        for first_ended in [false, true] {
            let first = if first_ended { exited(row(20, 20, 10), 0) } else { row(20, 20, 10) };
            install(vec![row(10, 10, 1), first, row(21, 20, 10), row(23, 20, 10)], 10);
            process::with_process_manager(|m| {
                if let Some(pid) = stopper {
                    signal::delivery::stop(m, ProcessId(pid), 19, Some(pid + 1000));
                }
                for creator in m.group_rows(20) {
                    let mut new = row(22, 20, 1);
                    signal::delivery::inherit(&mut new, creator);
                    assert_eq!(new.job.stopped, stopper.map(|_| 19), "made by {:?}, stopped by {stopper:?}", creator.id);
                    assert_eq!(new.signals.thread.mirror.stopped.load(Ordering::Relaxed), stopper.is_some());
                    assert_eq!(new.signals.thread.return_work.load(Ordering::Relaxed), stopper.is_some());
                }
                let other = m.get_process(ProcessId(10)).unwrap();
                assert_eq!(other.job.stopped, None, "the stop reached another process");
            })
            .unwrap();
        }
    }
}

/// Process 21, traced by process 30 and a child of 10, ends: 30 hears first, and
/// 10 finds a child that has not ended until 30 has waited for it. When 30 has let
/// 21 go, 10 hears at once, and when 30 has ended, as soon as its traces are
/// (ptrace(2), "Death under ptrace").
#[test]
fn the_end_of_a_traced_child_is_told_to_its_tracer_and_then_to_its_parent() {
    let traced = |gone, tracer_ended| {
        let mut child = exited(row(21, 21, 10), 3);
        let tracer = process::ptrace::Tracer { process: ProcessId(30), thread: ProcessId(30), capable: false };
        let mut trace = process::ptrace::Trace::try_new(tracer, true, 0).unwrap();
        trace.gone = gone;
        child.trace = Some(trace);
        let tracer = if tracer_ended { exited(row(30, 30, 1), 0) } else { row(30, 30, 1) };
        install(vec![row(10, 10, 1), tracer, child], 10);
    };
    let mut status = 0i32;
    let to_status = &mut status as *mut i32 as u64;
    traced(false, false);
    assert_eq!(sys_waitpid(21, to_status, WNOHANG, 0), SyscallResult::Ok(0));
    CURRENT.store(1030, Ordering::Relaxed);
    assert_eq!(sys_waitpid(21, to_status, WNOHANG, 0), SyscallResult::Ok(21));
    assert_eq!((status, woken()), (3 << 8, vec![1010, 1030]));
    assert_eq!(sys_waitpid(21, to_status, WNOHANG, 0), ECHILD);
    CURRENT.store(1010, Ordering::Relaxed);
    assert_eq!(sys_waitpid(21, to_status, WNOHANG, 0), SyscallResult::Ok(21));
    for (gone, tracer_ended) in [(true, false), (false, true)] {
        traced(gone, tracer_ended);
        assert_eq!(release(), if gone { vec![] } else { vec![1010] });
        assert_eq!(sys_waitpid(21, to_status, WNOHANG, 0), SyscallResult::Ok(21));
    }
}

/// `row`, traced by `thread` of `process`.
fn traced_by(mut row: Row, process: u64, thread: u64) -> Row {
    let tracer = process::ptrace::Tracer { process: ProcessId(process), thread: ProcessId(thread), capable: false };
    row.trace = Some(process::ptrace::Trace::try_new(tracer, true, 0).unwrap());
    row
}
/// A child of 10 that has ended, traced by the first thread of `tracer`.
fn traced_and_ended(tracer: u64) -> Row { traced_by(exited(row(21, 21, 10), 3), tracer, tracer) }

/// The threads woken since this was asked last, each once.
fn woken() -> Vec<u64> {
    let mut woken = std::mem::take(&mut *WOKEN.lock().unwrap());
    woken.sort();
    woken.dedup();
    woken
}
/// What the end of a tracer's thread does in steps (`release_one`), and whom that wakes.
fn release() -> Vec<u64> {
    while let Some(ended) = process::with_process_manager(|m| {
        let (pid, _) = m.abandoned_tracee()?;
        m.end_trace(pid, TraceEnd::LetGo(0, (0, 0)))
    })
    .unwrap()
    {
        ended.settle();
    }
    woken()
}

/// Thread 31 of process 30 traces 22, a thread of 21's process, and 30 waits for it. 31 ends, and before its traces
/// are let go 22 ends too: 22 stays until then, and 30 is woken and finds nothing left (ECHILD). So it is when 22
/// runs on, or ended before its tracer.
#[test]
fn the_end_of_a_tracers_thread_wakes_the_others_whenever_the_tracee_ends() {
    for (tracee_ended, first) in [(false, false), (true, false), (true, true)] {
        let mut tracee = traced_by(row(22, 21, 21), 30, 31);
        tracee.exit_code = first.then_some(0);
        install(vec![row(10, 10, 1), row(21, 21, 10), tracee, row(30, 30, 1), row(31, 30, 1)], 30);
        if !first {
            assert_eq!(sys_waitpid(22, 0, WNOHANG, 0), SyscallResult::Ok(0));
        }
        process::with_process_manager(|m| {
            m.get_process_mut(ProcessId(31)).unwrap().exit_code = Some(0);
            if tracee_ended {
                m.get_process_mut(ProcessId(22)).unwrap().exit_code = Some(0);
                assert!(m.reap_if_unwaited(ProcessId(22)).is_none());
                assert!(m.get_process(ProcessId(22)).is_some(), "reaped with its trace");
            }
        });
        assert!(release().contains(&1030), "ended {tracee_ended}, first {first}");
        assert_eq!(sys_waitpid(22, 0, 0, 0), ECHILD);
        let left = process::with_process_manager(|m| m.get_process(ProcessId(22)).is_some()).unwrap();
        assert_eq!(left, !tracee_ended, "a thread that has ended is nobody's to wait for");
    }
}

/// 22, a thread of 21's process, executes a program and takes the number 21. Every thread of the process that traces
/// 22, and that has asked for no event, is woken, and so is the parent's. The trace goes on with the number it had.
#[test]
fn a_number_that_an_exec_takes_away_wakes_who_waits_for_it() {
    install(vec![row(10, 10, 1), row(21, 21, 10), traced_by(row(22, 21, 21), 30, 31), row(30, 30, 1), row(31, 30, 1)], 30);
    let ended = process::with_process_manager(|m| m.end_trace(ProcessId(22), TraceEnd::Renumbered)).unwrap().unwrap();
    ended.settle();
    assert_eq!(woken(), [1010, 1030, 1031]);
    process::with_process_manager(|m| {
        let trace = m.get_process(ProcessId(22)).unwrap().trace.as_ref().unwrap();
        assert_eq!((trace.gone, trace.former), (false, Some(22)));
    });
}

/// Two threads of a tracer find the same end: one takes it, the other has
/// nothing left to wait for, and the child stays for its parent.
#[test]
fn one_thread_of_a_tracer_takes_the_end_and_leaves_the_child() {
    install(vec![row(10, 10, 1), row(30, 30, 1), row(31, 30, 1), traced_and_ended(30)], 31);
    *RIVAL.lock().unwrap() = Some((1, 21));
    let mut status = 77i32;
    let to_status = &mut status as *mut i32 as u64;
    assert_eq!((sys_waitpid(21, to_status, 0, 0), status), (ECHILD, 77));
    CURRENT.store(1010, Ordering::Relaxed);
    assert_eq!((sys_waitpid(21, to_status, 0, 0), status), (SyscallResult::Ok(21), 3 << 8));
}

/// A tracer that ignores SIGCHLD, or wants no zombies, waits for a tracee all
/// the same: each of its threads is woken, one gets the end, and the parent
/// after it. When the parent itself traces, the child goes with that wait, or
/// at once when the tracer has gone without one.
#[test]
fn a_tracer_that_wants_no_zombies_hears_of_the_end() {
    let declining = |id| {
        let mut row = row(id, id, 1);
        row.signals.action.flags = signal::constants::SA_NOCLDWAIT;
        row
    };
    let mut status = 0i32;
    let to_status = &mut status as *mut i32 as u64;
    let end = || {
        let (pid, told) = process::with_process_manager(|m| {
            assert!(m.reap_if_unwaited(ProcessId(21)).is_none());
            m.take_traced_end().unwrap()
        })
        .unwrap();
        task::process_task::wake_child_waiters(told.waiters, pid);
        assert!(process::with_process_manager(|m| m.take_traced_end().is_none()).unwrap(), "told twice");
    };
    install(vec![row(10, 10, 1), declining(30), row(31, 30, 1), traced_and_ended(30)], 30);
    end();
    assert_eq!(*WOKEN.lock().unwrap(), [1030, 1031]);
    assert_eq!((sys_waitpid(21, to_status, 0, 0), status), (SyscallResult::Ok(21), 3 << 8));
    assert_eq!(sys_waitpid(21, to_status, 0, 0), ECHILD);
    CURRENT.store(1010, Ordering::Relaxed);
    assert_eq!(sys_waitpid(21, to_status, 0, 0), SyscallResult::Ok(21));

    install(vec![declining(10), traced_and_ended(10)], 10);
    end();
    assert_eq!(sys_waitpid(21, to_status, 0, 0), SyscallResult::Ok(21));
    assert_eq!(sys_waitpid(21, to_status, 0, 0), ECHILD);
    install(vec![declining(10), traced_and_ended(10)], 10);
    process::with_process_manager(|m| {
        let _ = m.end_trace(ProcessId(21), TraceEnd::LetGo(0, (0, 0)));
    });
    assert_eq!(sys_waitpid(21, to_status, 0, 0), ECHILD);
}

/// A process whose first thread has ended is still stopped as a whole, and its
/// parent's wait reports the stop once, in any of the parent's threads.
#[test]
fn a_stop_is_reported_after_the_first_thread_has_ended() {
    install(vec![row(10, 10, 1), row(11, 10, 1), exited(row(20, 20, 10), 0), row(21, 20, 10)], 11);
    let stop = |m: &mut Manager| signal::delivery::stop(m, ProcessId(21), 20, Some(1021));
    process::with_process_manager(stop).unwrap();
    assert_eq!(*WOKEN.lock().unwrap(), [1010, 1011]);
    let mut status = 0i32;
    let to_status = &mut status as *mut i32 as u64;
    assert_eq!(sys_waitpid(20, to_status, WUNTRACED | 1, 0), SyscallResult::Ok(20));
    assert_eq!(status, 20 << 8 | 0x7f);
    assert_eq!(sys_waitpid(20, to_status, WUNTRACED | 1, 0), SyscallResult::Ok(0));
}
'''

waiters = block(manager, "pub(crate) struct ChildWaiters {") + "\n" + block(manager, "impl ChildWaiters {")
for name, text in {
    "ADOPTED": "#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]\n" + block(process, "pub enum Adopted"),
    "MEMBERS": "#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]\n" + block(process, "pub enum Members"),
    "REAPER": block(process, "pub fn select_child_reaper("),
    "ANCESTOR": block(manager[manager.index("impl ProcessRowMap for"):], "fn reaper_ancestor("),
    "RELEASE_ONE": block(ptrace_calls, "fn release_one("),
    "SURVIVORS": "\n".join(block(signals, "fn " + name + "(") for name in ("signal_survivors", "send_while_asked", "send_to_survivors"))
                 .replace("fn signal_survivors", "pub fn signal_survivors")
                 + "\n" + signals[threadless:signals.index("\n\n", threadless)],
    "JOB": process[job_start:process.index("/// Where the row sits", job_start)],
    "MANAGER": "\n".join(block(manager, "fn " + name + "(") for name in MANAGER).replace("super::ptrace::", "ptrace::"),
    "LIFE": block(read("syscall/pidfd.rs"), "fn life("),
    "PUBLISHED": "\n".join(block(read("task/thread.rs"), f"pub fn {name}(&self)") for name in ("mark_exited", "exited", "mark_reaped", "reaped")),
    "ROW": block(process, "pub fn held_by_stop(") + block(process, "pub fn note_trace("),
    "PTRACE": ptrace,
    "GROUP_EXITED": block(manager, "struct GroupExited {"),
    "TRACE_END": block(manager, "enum TraceEnd {"),
    "TRACE_ENDED": block(manager, "struct TraceEnded {").replace("super::ptrace::", "crate::process::ptrace::"),
    "SETTLE": block(ptrace_calls, "impl TraceEnded {"),
    "WAKE_PARENT": block(process_task, "fn wake_group_parent("),
    # The fields are private to manager.rs, which holds the walk that fills them.
    "WAITERS": waiters.replace("    group: u64", "    pub group: u64").replace("    threads: [", "    pub threads: [")
                      .replace("    count: usize", "    pub count: usize").replace("    last: Proc", "    pub last: Proc")
                      .replace("    const ROOM", "    pub const ROOM"),
    "WAKE": block(process_task, "fn wake_child_waiters("),
    "CHILD_STATUS": block(read("signal/types.rs"), "fn child_exit_code_status("),
    "NOTIFICATION": block(delivery, "struct JobNotification {"),
    "DELIVERY": "\n".join(block(delivery, "fn " + name + "(") for name in DELIVERY)
                         .replace("fn child_exit_info", "pub fn child_exit_info"),
    "WAIT": wait.replace("log::", "crate::log::"),
    "NAMESPACES": host_namespaces.MODULES + host_namespaces.FS_MODULE,
    "PROCESS": host_namespaces.PROCESS,
    "ROOT": str(ROOT),
}.items():
    harness = harness.replace("@@" + name + "@@", text)

with tempfile.TemporaryDirectory(prefix="breenix-child-wait-") as tmp:
    test, binary = Path(tmp) / "child_wait.rs", Path(tmp) / "child_wait"
    test.write_text(harness, encoding="utf-8")
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, env=dict(os.environ), check=True)
    subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]], check=True)
