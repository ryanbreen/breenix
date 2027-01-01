#!/usr/bin/env python3
"""Run production group-child and credential logic against explicit process-row shims."""
from pathlib import Path
import subprocess
import tempfile

import host_namespaces

ROOT = Path(__file__).resolve().parents[1]
def item(source, signature):
    start = source.index(signature)
    brace = source.index("{", start)
    depth = 1
    pos = brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]
manager = (ROOT / "kernel/src/process/manager.rs").read_text()
process = (ROOT / "kernel/src/process/process.rs").read_text()
reaper = process[process.index("pub struct ReaperState"):process.index("/// Process state")]  # and `Members`
handlers = (ROOT / "kernel/src/syscall/handlers.rs").read_text()
methods = "\n".join(item(manager, "fn " + name + "(") for name in (
    "wait_children", "thread_group_peer_ids", "reparent_children_to_init",
    "settle_exit_children", "mark_parent_ended", "take_parent_death", "iter_processes_mut", "iter_processes",
    "credentials_after_exec", "exec_credentials_hold",
    "thread_group_of", "leader_waits_for_group", "group_has_other_live_rows",
    "mark_adopted", "take_adopted", "report_exit", "signal_end", "reap_if_unwaited", "declines_zombies", "queue_end_signal", "parent_of_process",
    "surviving_thread", "traces", "has_tracer", "held_for_tracer",
    "first_of", "first_has_members", "is_ended_first", "end_namespace", "take_namespace_end",
)).replace("super::credentials::", "credentials::").replace("super::ptrace::", "ptrace::").replace("super::process::", "")
# ptrace(2)'s states, without their own tests, which tools/process-needs-host-tests runs.
ptrace = (ROOT / "kernel/src/process/ptrace.rs").read_text().split("#[cfg(test)]")[0]
row_map = "\n".join(item(manager, signature) for signature in (
    "trait ProcessRowMap", "impl ProcessRowMap for", "pub(crate) struct GroupExited", "pub(crate) enum ReapOutcome",
)).replace("Rows<", "BTreeMap<")
change = item(handlers, "fn change_credentials(")
signals = (ROOT / "kernel/src/syscall/signal.rs").read_text()
survivors = "\n".join(item(signals, signature) for signature in (
    "pub(crate) fn signal_survivors(", "fn send_while_asked(", "fn send_to_survivors(",
))
sched = (ROOT / "kernel/src/syscall/sched.rs").read_text()
thread = (ROOT / "kernel/src/task/thread.rs").read_text()
policy = item(thread, "pub struct SchedPolicy") + "\n" + item(thread, "impl SchedPolicy")
limits = (ROOT / "kernel/src/process/limits.rs").read_text()
limits = "\n".join(line for line in limits.splitlines() if line.startswith(("pub const NICE:", "pub const RTPRIO:")))
permission = "static POLICY_CHANGE: crate::sync::SpinLock<()> = crate::sync::SpinLock::new(());\n" + "\n".join(
    item(sched, signature) for signature in ("fn target(", "fn thread_arg(", "fn apply("))
threadless = signals.index("static THREADLESS_ASKS")
survivors += "\n" + signals[threadless:signals.index("\n\n", threadless)]
harness = r'''
#![feature(allocator_api)]
extern crate alloc;
use alloc::vec::Vec;
use std::collections::BTreeMap;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct ProcessId(u64);
impl ProcessId {
    pub const fn new(id: u64) -> Self { Self(id) }
    pub fn as_u64(self) -> u64 { self.0 }
}
#[path = "CHILD_LIST_PATH"]
mod child_list;
use child_list::ChildList;
REAPER_STATE
pub mod sync {
    pub struct SpinLock<T>(std::sync::Mutex<T>);
    impl<T> SpinLock<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    }
}
NAMESPACES#[path = "CREDENTIALS_PATH"]
pub mod credentials;
#[allow(dead_code)]
pub mod ptrace {
PTRACE_STATES
}
pub struct Process {
    /// The process's number, whichever of its threads the row is.
    pub id: ProcessId,
    pub cpu: Account,
    pub trace: Option<Box<ptrace::Trace<ProcessId>>>,
    pub reaper: ReaperState,
    pub thread_group_id: Option<u64>,
    pub exit_signal: u8,
    pub children: ChildList,
    pub parent: Option<ProcessId>,
    pub exit_started: bool,
    pub group_end_status: Option<i32>,
    pub tombstone: bool,
    pub terminated: bool,
    pub adopted: Adopted,
    pub end_signalled: bool,
    pub job: Job,
    pub exit_code: Option<i32>,
    pub cred: credentials::ProcessCredentials,
    pub cwd: SharedDirs,
    pub published_identity: std::cell::Cell<(u32, u32, u32)>,
    pub pgid: ProcessId,
    pub nice: i8,
    pub limits: process::limits::Limits,
    pub main_thread: Option<task::thread::Thread>,
    pub signals: task::thread::Signals,
    pub pid_ns: PidNs,
    pub members: Members,
}
/// Whether the process has ended (`CpuAccount::exited`).
#[derive(Default)]
pub struct Account(std::cell::Cell<bool>);
impl Account { fn exited(&self) -> bool { self.0.get() } }
impl Process {
    fn is_terminated(&self) -> bool { self.terminated || self.tombstone }
    fn is_tombstone(&self) -> bool { self.tombstone }
    fn thread_group(&self) -> ProcessId { ProcessId(self.thread_group_id.unwrap()) }
    fn is_non_leader_thread(&self) -> bool { self.pgid.0 >= THREADS }
    // This harness has no signal mirror; retain the published credential identity.
    fn publish_identity(&self) {
        let shown = |id: Kuid| UserNs::FIRST.uid(id);
        self.published_identity.set((shown(self.cred.uid), shown(self.cred.euid), shown(self.cred.suid)));
    }
}
ROW_MAP
/// Whether there is a stop or a continue to report.
#[derive(Default)]
pub struct Job { report: Option<()> }
/// A row that is no process's first thread has its own number, plus this, as its group.
const THREADS: u64 = 1000;
/// The threads to wake, here the process that they belong to.
#[derive(Debug, PartialEq)]
pub struct ChildWaiters(u64);
thread_local! {
    /// The processes sent SIGCHLD, each with the child, and those whose waits were woken.
    static TOLD: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
    static WOKEN: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The children that were reaped as their parent was told of them.
    static REAPED: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}
/// The file-system context of a row, released when it ends (`SharedWorkingDir`).
pub struct SharedDirs(Option<std::sync::Arc<()>>);
impl SharedDirs {
    fn new() -> Self { Self(Some(Default::default())) }
    fn share(&self) -> Self { Self(self.0.clone()) }
    fn same_as(&self, other: &Self) -> bool {
        matches!((&self.0, &other.0), (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b))
    }
}
/// What exec prepared: only the identity its image confers and the result.
struct PreparedExecImage { image: credentials::ExecIdentity, cred: credentials::ProcessCredentials }
pub struct Manager { processes: BTreeMap<ProcessId, Process>, designated_init: Option<ProcessId> }
impl Manager {
    fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Process)> {
        let row = ProcessId(if tid == 7 { 10 } else { tid });
        self.processes.live_row(&row).map(|r| (row, r))
    }
    fn find_thread_numbered(&self, ProcessId(number): ProcessId) -> Option<(u64, &Process)> {
        self.find_process_by_thread(number).map(|(_, row)| (number, row))
    }
    fn find_process_by_thread_mut(&mut self, tid: u64) -> Option<(ProcessId, &mut Process)> {
        let row = ProcessId(if tid == 7 { 10 } else { tid });
        self.processes.live_row_mut(&row).map(|r| (row, r))
    }
    fn queue_process_signal(&mut self, to: ProcessId, sig: u32, child: u64) -> Option<u64> {
        assert_eq!(sig, signal::constants::SIGCHLD);
        TOLD.with_borrow_mut(|told| told.push((to.0, child)));
        Some(to.0)
    }
    fn signal_wake(&self, _: ProcessId, _: u32) -> Option<u64> { None }
    fn child_waiters(&self, parent: ProcessId) -> Option<ChildWaiters> { Some(ChildWaiters(parent.0)) }
    fn reap_row(&mut self, child: ProcessId, _: ProcessId, _: i32) -> ReapOutcome {
        if !self.processes.live_row(&child).is_some_and(Process::is_terminated) { return ReapOutcome::Refused; }
        ReapOutcome::Claimed(self.processes.remove(&child))
    }
    fn get_process(&self, pid: ProcessId) -> Option<&Process> { self.processes.live_row(&pid) }
    // Job-control signaling is outside this fixture's child-list and identity cases.
    fn mark_groups_orphaned_by_exit(&mut self, _: ProcessId, _: &ChildList) -> bool { false }
METHODS
}
fn row(group: u64, child_ids: &[u64]) -> Process {
    let mut children = ChildList::new();
    for &pid in child_ids {
        children.try_reserve_one().unwrap();
        children.push_reserved(ProcessId(pid));
    }
    Process {
        id: ProcessId(group),
        cpu: Account::default(),
        trace: None,
        reaper: ReaperState::try_new_process().unwrap(),
        thread_group_id: Some(group),
        exit_signal: signal::constants::SIGCHLD as u8,
        children,
        parent: Some(ProcessId(1)),
        exit_started: false,
        group_end_status: None,
        tombstone: false,
        terminated: false,
        adopted: Adopted::Settled,
        end_signalled: false,
        job: Job::default(),
        exit_code: None,
        cred: credentials::ProcessCredentials::root(),
        cwd: SharedDirs::new(),
        published_identity: std::cell::Cell::new((0, 0, 0)),
        pgid: ProcessId(group),
        nice: 0,
        limits: Default::default(),
        main_thread: None,
        signals: Default::default(),
        pid_ns: PidNs::FIRST,
        members: Members::Free,
    }
}
fn manager() -> Manager {
    let mut rows = BTreeMap::new();
    rows.insert(ProcessId(1), row(1, &[]));
    rows.insert(ProcessId(10), row(10, &[11, 20]));
    rows.insert(ProcessId(11), row(10, &[21]));
    rows.insert(ProcessId(20), row(20, &[]));
    rows.insert(ProcessId(21), row(21, &[]));
    rows.insert(ProcessId(30), row(30, &[31]));
    Manager { processes: rows, designated_init: Some(ProcessId(1)) }
}
pub mod tracing { pub mod providers { pub mod teardown {
    pub fn record_init_reparent(_: usize, _: bool) {}
} } }
pub fn arch_without_interrupts<T>(f: impl FnOnce() -> T) -> T { f() }
pub mod per_cpu {
    thread_local!(pub static HOLDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
    pub fn preemption_hold() { HOLDS.set(HOLDS.get() + 1); }
    pub fn preemption_release() { HOLDS.set(HOLDS.get() - 1); }
}
pub mod task {
    pub mod process_task {
        pub(crate) fn wake_group_parent(exited: crate::GroupExited, child: crate::ProcessId) {
            assert!(crate::process::manager().is_some(), "PROCESS_MANAGER is free");
            let parent = exited.waiters.unwrap().0;
            assert!(exited.signal_wake.is_none_or(|told| told == parent));
            if exited.reaped.is_some() { crate::REAPED.with_borrow_mut(|reaped| reaped.push(child.0)); }
            crate::WOKEN.with_borrow_mut(|woken| woken.push((parent, child.0)));
        }
    }
    pub mod scheduler {
        pub const MAX_CPUS: usize = 8;
        pub fn current_thread_id() -> Option<u64> { Some(7) }
        pub fn current_cpu() -> usize {
            assert_ne!(crate::per_cpu::HOLDS.get(), 0, "the CPU can change");
            3
        }
        // Each thread has the policy that its last change gave it.
        thread_local!(static POLICY: std::cell::Cell<super::thread::SchedPolicy> =
            const { std::cell::Cell::new(super::thread::SchedPolicy::DEFAULT) });
        pub fn sched_policy(_: u64) -> Option<super::thread::SchedPolicy> { Some(POLICY.get()) }
        pub fn set_sched_policy(_: u64, to: super::thread::SchedPolicy) -> bool { POLICY.set(to); true }
        pub fn note_nice(_: i8) {}
    }
    pub mod thread {
        #[derive(Clone, Copy)]
POLICY
        pub struct Thread { pub id: u64, pub sched: SchedPolicy }
        #[derive(Default)]
        pub struct Signals { pub thread: Own, pub sigchld: Action }
        impl Signals { pub fn get_handler(&self, _: u32) -> &Action { &self.sigchld } }
        /// What SIGCHLD does.
        #[derive(Default)]
        pub struct Action { pub ignore: bool, pub flags: u64 }
        impl Action { pub fn is_ignore(&self) -> bool { self.ignore } }
        #[derive(Default)]
        pub struct Own { pub usage: Usage }
        #[derive(Default)]
        pub struct Usage(std::cell::Cell<i8>);
        impl Usage { pub fn set_nice(&self, nice: i8) { self.0.set(nice) } }
        #[derive(Default)]
        pub struct ThreadSignals { pub survivor_asks: std::sync::atomic::AtomicU32 }
        // An idle CPU runs no thread.
        thread_local!(pub static IDLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        pub fn share_current_thread_signals() -> Option<std::sync::Arc<ThreadSignals>> {
            static CURRENT: std::sync::OnceLock<std::sync::Arc<ThreadSignals>> = std::sync::OnceLock::new();
            (!IDLE.get()).then(|| CURRENT.get_or_init(Default::default).clone())
        }
    }
}
/// The system's allocator, which refuses this thread memory while `REFUSED` is set.
struct Memory;
thread_local!(static REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
unsafe impl std::alloc::GlobalAlloc for Memory {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if REFUSED.get() { std::ptr::null_mut() } else { std::alloc::System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: std::alloc::Layout) { std::alloc::System.dealloc(at, layout) }
}
#[global_allocator]
static MEMORY: Memory = Memory;
pub mod signal {
    pub mod constants { pub const SI_USER: i32 = 0; pub const SIGKILL: u32 = 9; pub const SIGTRAP: u32 = 5; pub const TRAP_BRKPT: i32 = 1; pub const TRAP_TRACE: i32 = 2; pub const TRAP_HWBKPT: i32 = 4; pub const SIGCHLD: u32 = 17; pub const SA_NOCLDWAIT: u64 = 2; pub const NSIG: u32 = 64; }
    /// Here the child's number.
    pub type SigInfo = u64;
    pub mod origin { pub type Origin = super::SigInfo; }
    pub mod delivery { pub fn child_exit_info(row: &crate::Process) -> u64 { row.pgid.0 } }
}
/// The senders of what an exit owes, with a SIGKILL that ends its process at once, on
/// the stack of the sender, as `kill_process_now` does.
mod survivors {
    use crate::{process::with_process_manager, ProcessId, ProcessRowMap};
    use crate::signal::constants::{SIGKILL, SI_USER};
    use std::cell::Cell;
    thread_local!(static DEPTH: Cell<u32> = const { Cell::new(0) });
    thread_local!(static DEEPEST: Cell<u32> = const { Cell::new(0) });
    struct SigInfo;
    impl SigInfo { fn kernel() -> Self { Self } }
    #[allow(dead_code)]
    enum Origin { From { code: i32, process: ProcessId, user: crate::Kuid, word: u64 }, Kernel }
    impl From<SigInfo> for Origin { fn from(_: SigInfo) -> Self { Self::Kernel } }
    enum Sender { Kernel }
    fn signal_orphaned_groups() {}
    fn send_signal_to_process(pid: ProcessId, sig: u32, Sender::Kernel: &Sender, _: Origin) {
        assert_eq!(sig, 9);
        DEPTH.set(DEPTH.get() + 1);
        DEEPEST.set(DEEPEST.get().max(DEPTH.get()));
        exit(pid);
        DEPTH.set(DEPTH.get() - 1);
    }
    fn send_signal_to_each(member: impl Fn(&crate::Process) -> bool, sig: u32, sender: &Sender, _: Origin) {
        let all = |m: &mut crate::Manager| m.processes.iter().filter(|(_, row)| member(row)).map(|(&pid, _)| pid).collect::<Vec<_>>();
        for pid in with_process_manager(all).unwrap() {
            send_signal_to_process(pid, sig, sender, SigInfo::kernel().into());
        }
    }
    /// A process that adopts a child which has ended is told as its parent was: a wait
    /// it is asleep in ends, it gets SIGCHLD, and a parent that declines zombies reaps.
    /// Another thread of the same process can be asleep in a wait for its own children,
    /// so it is woken and no more, as is whoever adopts a stopped child. A child that
    /// still runs is nothing to tell.
    #[test]
    fn who_adopts_a_child_with_something_to_report_is_told() {
        let told = || (crate::TOLD.take(), crate::WOKEN.take(), crate::REAPED.take());
        for (subreaper, ignore, flags) in [(30, false, 0), (30, true, 0), (30, false, 2), (1, true, 0), (1, false, 0)] {
            let declines = ignore || flags != 0;
            let mut manager = crate::manager();
            for thread in [10, 11] {
                manager.processes.live_row_mut(&ProcessId(thread)).unwrap().parent = Some(ProcessId(30));
            }
            manager.processes.live_row(&ProcessId(30)).unwrap().reaper.set_subreaper(subreaper == 30);
            let action = &mut manager.processes.live_row_mut(&ProcessId(subreaper)).unwrap().signals.sigchld;
            (action.ignore, action.flags) = (ignore, flags);
            let ended = manager.processes.live_row_mut(&ProcessId(20)).unwrap();
            ended.terminated = true;
            ended.cpu.0.set(true);
            // 11 is a thread of process 10 and the parent of 21, which has a thread, 22,
            // that runs on, and of 23, which has stopped.
            manager.processes.live_row_mut(&ProcessId(11)).unwrap().pgid = ProcessId(crate::THREADS + 11);
            manager.processes.live_row_mut(&ProcessId(21)).unwrap().terminated = true;
            manager.processes.insert(ProcessId(22), crate::row(21, &[]));
            let mut stopped = crate::row(23, &[]);
            stopped.job.report = Some(());
            manager.processes.insert(ProcessId(23), stopped);
            let children = &mut manager.processes.live_row_mut(&ProcessId(11)).unwrap().children;
            children.try_reserve_one().unwrap();
            children.push_reserved(ProcessId(23));
            *crate::process::manager() = Some(manager);
            exit(ProcessId(10));
            assert_eq!(told(), (vec![], vec![(11, 20)], vec![]), "another thread of the parent has it now");

            let owed = end(ProcessId(11));
            assert_eq!(owed, Some(true));
            {
                // From the first moment, a wait passes over what the parent declined.
                let mut state = crate::process::manager();
                let rows = &mut state.as_mut().unwrap().processes;
                let adopted = rows.live_row(&ProcessId(20)).unwrap().adopted;
                assert_eq!(adopted == crate::Adopted::Declined, declines);
                // It stays declined when SIGCHLD gets another action meanwhile.
                rows.live_row_mut(&ProcessId(subreaper)).unwrap().signals.sigchld = Default::default();
            }
            signal_survivors();
            let reaped = if declines { vec![20] } else { vec![] };
            assert_eq!(told(), (vec![(subreaper, 20)], vec![(subreaper, 20), (subreaper, 23)], reaped));
            let state = crate::process::manager();
            let rows = &state.as_ref().unwrap().processes;
            assert_eq!(rows.live_row(&ProcessId(20)).is_some(), !declines);
            assert_eq!(rows.live_row(&ProcessId(subreaper)).unwrap().children.iter().any(|&id| id.0 == 20), !declines);
            assert!(rows.values().all(|row| row.adopted == crate::Adopted::Settled));
        }
    }
    fn end(pid: ProcessId) -> Option<bool> {
        with_process_manager(|manager| {
            manager.processes.live_row_mut(&pid).unwrap().terminated = true;
            manager.settle_exit_children(pid, true)
        })
    }
    fn exit(pid: ProcessId) {
        if end(pid) == Some(true) { signal_survivors(); }
    }
SURVIVORS
    /// A thread has an interrupt whose return ends another CPU's process, 500, just after
    /// any one of the looks at what is owed, the last one included. The child of that
    /// process gets its SIGKILL all the same.
    #[test]
    fn an_exit_that_interrupts_the_sender_is_answered() {
        for idle in [false, true] {
            crate::task::thread::IDLE.set(idle);
            let mut interrupted = 0;
            for look in 1.. {
                let mut manager = crate::manager();
                for (pid, child) in [(400, 401), (500, 501)] {
                    manager.processes.insert(ProcessId(pid), crate::row(pid, &[child]));
                    manager.processes.insert(ProcessId(child), crate::row(child, &[]));
                    manager.processes.live_row(&ProcessId(child)).unwrap().reaper.set_death_signal(9);
                }
                *crate::process::manager() = Some(manager);
                crate::process::AFTER_LOOK.set(Some((look, || exit(ProcessId(500)))));
                exit(ProcessId(400));
                if crate::process::AFTER_LOOK.take().is_some() {
                    break;
                }
                interrupted = look;
                let state = crate::process::manager();
                for child in [401, 501] {
                    assert!(state.as_ref().unwrap().processes.live_row(&ProcessId(child)).unwrap().terminated,
                        "{child} got no signal, with the interrupt after look {look}, idle {idle}");
                }
            }
            // The exits of 400 and 401, and a look that finds 401 and one that finds nothing.
            assert!(interrupted >= 4, "{interrupted}");
        }
        crate::task::thread::IDLE.set(false);
        assert_eq!(crate::per_cpu::HOLDS.get(), 0);
    }
    /// A chain of processes, each of which asked for SIGKILL at its parent's end, on a
    /// thread and on a CPU without one.
    #[test]
    fn a_chain_that_dies_with_its_first_process_takes_the_stack_of_one_exit() {
        for idle in [false, true] {
            crate::task::thread::IDLE.set(idle);
            end_a_chain();
        }
        crate::task::thread::IDLE.set(false);
    }
    fn end_a_chain() {
        let chain = 100..400;
        let mut manager = crate::manager();
        for pid in chain.clone() {
            let next: &[u64] = if pid + 1 < chain.end { &[pid + 1] } else { &[] };
            manager.processes.insert(ProcessId(pid), crate::row(pid, next));
            manager.processes.live_row(&ProcessId(pid)).unwrap().reaper.set_death_signal(9);
        }
        *crate::process::manager() = Some(manager);
        // The second time, the thread is not taken to be sending still.
        for first in [350, 100] {
            exit(ProcessId(first));
            let state = crate::process::manager();
            for pid in chain.clone() {
                let ended = state.as_ref().unwrap().processes.live_row(&ProcessId(pid)).unwrap().terminated;
                assert_eq!(ended, pid >= first, "process {pid} after {first}");
            }
            assert_eq!(DEEPEST.get(), 1);
            drop(state);
            if first == 350 {
                let mut state = crate::process::manager();
                let row = state.as_mut().unwrap().processes.live_row_mut(&ProcessId(349)).unwrap();
                row.children = Default::default();
            }
        }
    }
}
pub mod process {
PROCESS_MODULES    pub use crate::{credentials, Manager as ProcessManager, Process, ProcessId};
    pub mod limits {
LIMITS
        pub struct Rlimit { pub soft: u64 }
        #[derive(Default)]
        pub struct Limits(pub [u64; 16]);
        impl Limits { pub fn get(&self, which: usize) -> Rlimit { Rlimit { soft: self.0[which] } } }
    }
    pub fn manager() -> std::sync::MutexGuard<'static, Option<crate::Manager>> {
        static STATE: std::sync::Mutex<Option<crate::Manager>> = std::sync::Mutex::new(None);
        STATE.lock().unwrap()
    }
    // What an interrupt does after so many more looks at the process table.
    thread_local!(pub static AFTER_LOOK: std::cell::Cell<Option<(u32, fn())>> = const { std::cell::Cell::new(None) });
    pub fn with_process_manager<R>(f: impl FnOnce(&mut crate::Manager) -> R) -> Option<R> {
        let found = manager().as_mut().map(f);
        match AFTER_LOOK.take() {
            Some((1, interrupt)) => interrupt(),
            Some((more, interrupt)) => AFTER_LOOK.set(Some((more - 1, interrupt))),
            None => (),
        }
        found
    }
}
pub mod syscall {
    #[allow(dead_code)]
    #[path = "ERRNO_PATH"]
    pub mod errno;
    #[path = "PRIORITY_PATH"]
    pub mod priority;
    #[allow(dead_code)]
    #[path = "SCHED_ATTR_PATH"]
    pub mod sched_attr;
    pub mod futex { pub fn pi_priority_changed(_: u64) {} }
    mod sched {
        use super::errno::{EINVAL, EPERM, ESRCH};
        use super::{sched_attr, SyscallResult};
        use crate::task::thread::SchedPolicy;
        use crate::process::user_ns::Over;
        use crate::{Kuid, ProcessId, ProcessRowMap};
        const RT_PRIORITY_MIN: i32 = 1;
        const RT_PRIORITY_MAX: i32 = 99;
PERMISSION
        /// Processes 10, the caller, and 20 of one user, 20 at nice 10, with these limits.
        fn pair(which: usize, caller: u64, target: u64) {
            let mut manager = crate::manager();
            for (pid, limit) in [(10, caller), (20, target)] {
                let row = manager.processes.live_row_mut(&ProcessId(pid)).unwrap();
                row.cred.setuid(Kuid::stored(1000)).unwrap();
                row.limits.0[which] = limit;
                row.nice = 10;
            }
            *crate::process::manager() = Some(manager);
        }
        fn nice() -> i8 { crate::process::manager().as_ref().unwrap().get_process(ProcessId(20)).unwrap().nice }
        /// RLIMIT_NICE of the process that a call names is 20 less the lowest nice value that it
        /// may get without CAP_SYS_NICE. The caller's own does not matter.
        #[test]
        fn the_targets_limit_bounds_its_nice_value() {
            use crate::process::limits::NICE;
            let setpriority = |nice: i64| super::priority::sys_setpriority(0, 20, nice as u64);
            let setattr = |nice| apply(20, Some(0), None, 0, Some(nice));
            for (caller, target, lowest) in [(0, 25, -5), (u64::MAX, 0, 10), (40, 12, 8), (0, 40, -20), (0, u64::MAX, -20)] {
                for wanted in -20..=19i8 {
                    let may = wanted >= lowest;
                    pair(NICE, caller, target);
                    let (done, result) = if may { (SyscallResult::Ok(0), wanted) } else { (SyscallResult::Err(13), 10) };
                    assert_eq!((setpriority(wanted.into()), nice()), (done, result), "{caller} {target} {wanted}");
                    pair(NICE, caller, target);
                    assert_eq!((setattr(wanted), nice()), (if may { Ok(0) } else { Err(1) }, result), "{caller} {target} {wanted}");
                }
            }
            // With the capability no limit counts.
            pair(NICE, 0, 0);
            crate::process::manager().as_mut().unwrap().processes.live_row_mut(&ProcessId(10)).unwrap().cred =
                crate::credentials::ProcessCredentials::root();
            assert_eq!((setpriority(-20), nice()), (SyscallResult::Ok(0), -20));
        }
        /// setpriority(2): a process of another user is refused with EPERM whatever its limit
        /// is, and the caller's effective ID has to be the target's real or effective one.
        #[test]
        fn a_process_of_another_user_keeps_its_nice_value() {
            for (caller, target, may) in [((5, 5), (1000, 1000), false), ((1000, 5), (1000, 1000), false),
                ((5, 1000), (1000, 7), true), ((5, 1000), (7, 1000), true)] {
                pair(crate::process::limits::NICE, u64::MAX, u64::MAX);
                let mut state = crate::process::manager();
                for (pid, (real, effective)) in [(10, caller), (20, target)] {
                    let cred = &mut state.as_mut().unwrap().processes.live_row_mut(&ProcessId(pid)).unwrap().cred;
                    (cred.uid, cred.euid) = (Kuid::stored(real), Kuid::stored(effective));
                }
                drop(state);
                let (done, result) = if may { (SyscallResult::Ok(0), 5) } else { (SyscallResult::Err(1), 10) };
                assert_eq!((super::priority::sys_setpriority(0, 20, 5), nice()), (done, result), "{caller:?} {target:?}");
            }
        }
        /// RLIMIT_RTPRIO of the thread that a call names bounds its real-time priority.
        #[test]
        fn the_targets_limit_bounds_its_real_time_priority() {
            for (caller, target, highest) in [(0, 20, 20), (20, 0, 0), (99, 5, 5), (0, 99, 99)] {
                for wanted in 1..=99 {
                    pair(crate::process::limits::RTPRIO, caller, target);
                    crate::task::scheduler::set_sched_policy(20, SchedPolicy::DEFAULT);
                    let expected = if wanted <= highest { Ok(0) } else { Err(1) };
                    assert_eq!(apply(20, Some(1), None, wanted, None), expected, "{caller} {target} {wanted}");
                }
            }
        }
    }
    #[derive(Debug, PartialEq)]
    pub enum SyscallResult { Ok(u64), Err(u64) }
    pub mod handlers {
        use super::SyscallResult;
        use crate::{Kgid, Kuid, ProcessRowMap};
CHANGE
        #[test]
        fn credentials_commit_to_siblings_and_refusal_preserves_identity() {
            *crate::process::manager() = Some(crate::manager());
            // no_new_privs belongs to the thread that set it (prctl(2)): a sibling's
            // set-ID call neither clears it nor spreads the caller's.
            crate::process::manager().as_mut().unwrap().processes.live_row_mut(&crate::ProcessId(11)).unwrap().cred.no_new_privs = true;
            let wish = crate::process::manager().as_ref().unwrap().processes.live_row(&crate::ProcessId(10)).unwrap()
                .reaper.share_thread();
            wish.set_death_signal(15);
            assert_eq!(change_credentials(|c| c.setresgid([Some(Kgid::stored(8)), None, None])), SyscallResult::Ok(0));
            assert_eq!(wish.death_signal(), 15, "the effective IDs are the same");
            assert_eq!(change_credentials(|c| c.setgid(Kgid::stored(1000))), SyscallResult::Ok(0));
            assert_eq!(wish.death_signal(), 0);
            assert_eq!(change_credentials(|c| c.setuid(Kuid::stored(1000))), SyscallResult::Ok(0));
            for pid in [10, 11] {
                let state = crate::process::manager();
                let c = &state.as_ref().unwrap().processes.live_row(&crate::ProcessId(pid)).unwrap().cred;
                assert_eq!([c.uid, c.euid], [Kuid::stored(1000); 2]);
                assert_eq!([c.gid, c.egid], [Kgid::stored(1000); 2]);
                assert_eq!(c.no_new_privs, pid == 11);
                assert_eq!(state.as_ref().unwrap().processes.live_row(&crate::ProcessId(pid)).unwrap().published_identity.get(), (1000, 1000, 1000));
            }
            assert_eq!(change_credentials(|c| c.setuid(Kuid::ROOT)), SyscallResult::Err(1));
            let state = crate::process::manager();
            assert_eq!(state.as_ref().unwrap().processes.live_row(&crate::ProcessId(11)).unwrap().cred.euid, 1000);
            assert_eq!(state.as_ref().unwrap().processes.live_row(&crate::ProcessId(30)).unwrap().cred.euid, 0);
        }
    }
}
#[test]
fn waits_include_sibling_children_and_respect_wnothread() {
    let mut m = manager();
    m.processes.live_row_mut(&ProcessId(10)).unwrap().terminated = true;
    assert_eq!(m.wait_children(ProcessId(11), false).unwrap().collect::<Vec<_>>(), [ProcessId(11), ProcessId(20), ProcessId(21)]);
    assert_eq!(m.wait_children(ProcessId(11), true).unwrap().collect::<Vec<_>>(), [ProcessId(21)]);
}
/// A subreaper is found above a process that a second thread made, although the
/// thread that made that one has been reaped: 40 is the child of thread 11 of
/// process 10, whose own parent is 30.
#[test]
fn a_subreaper_is_found_past_a_thread_whose_maker_is_gone() {
    let mut m = manager();
    m.processes.live_row_mut(&ProcessId(10)).unwrap().parent = Some(ProcessId(30));
    m.processes.live_row_mut(&ProcessId(11)).unwrap().parent = Some(ProcessId(12));
    m.processes.live_row(&ProcessId(30)).unwrap().reaper.set_subreaper(true);
    let mut made = row(40, &[41]);
    made.parent = Some(ProcessId(11));
    m.processes.insert(ProcessId(40), made);
    m.processes.insert(ProcessId(41), row(41, &[]));
    // Its first thread may have ended too.
    for ended in [false, true] {
        m.processes.live_row_mut(&ProcessId(10)).unwrap().terminated = ended;
        let mut children = ChildList::new();
        children.try_reserve_one().unwrap();
        children.push_reserved(ProcessId(41));
        assert_eq!(m.reparent_children_to_init(ProcessId(40), &children), Some(ProcessId(30)));
        assert_eq!(m.processes.live_row(&ProcessId(41)).unwrap().parent, Some(ProcessId(30)));
    }
}
#[test]
fn children_remain_in_group_when_spawning_thread_exits() {
    let mut m = manager();
    m.processes.live_row_mut(&ProcessId(10)).unwrap().terminated = true;
    m.settle_exit_children(ProcessId(10), true);
    assert_eq!(m.processes.live_row(&ProcessId(20)).unwrap().parent, Some(ProcessId(11)));
    assert_ne!(m.processes.live_row(&ProcessId(11)).unwrap().parent, Some(ProcessId(11)));
    assert!(m.wait_children(ProcessId(11), true).unwrap().any(|child| child == ProcessId(20)));
    m.processes.live_row_mut(&ProcessId(11)).unwrap().terminated = true;
    m.settle_exit_children(ProcessId(11), true);
    assert_eq!(m.processes.live_row(&ProcessId(20)).unwrap().parent, Some(ProcessId(1)));
}
/// A set-user-ID program that a traced process starts gains its owner only from a
/// tracer that had CAP_SYS_PTRACE when it attached, or that has let it go
/// (ptrace(2), "Tracing"; execve(2)).
#[test]
fn a_traced_program_gains_no_rights_that_its_tracer_may_not_have() {
    let set_id = credentials::ExecIdentity { uid: Some(Kuid::ROOT), gid: Some(Kgid::ROOT), ..Default::default() };
    let mut m = manager();
    m.processes.live_row_mut(&ProcessId(20)).unwrap().cred.setuid(Kuid::stored(5)).unwrap();
    for (capable, gone, euid) in [(false, false, 5), (true, false, 0), (false, true, 0)] {
        let tracer = ptrace::Tracer { process: ProcessId(30), thread: ProcessId(30), capable };
        let mut trace = ptrace::Trace::try_new(tracer, true, 0).unwrap();
        trace.gone = gone;
        m.processes.live_row_mut(&ProcessId(20)).unwrap().trace = Some(trace);
        let cred = m.credentials_after_exec(ProcessId(20), set_id).unwrap();
        assert_eq!((cred.uid, cred.euid), (Kuid::stored(5), Kuid::stored(euid)), "capable {capable}, let go {gone}");
    }
}
/// Rows 10 and 11 are one process's threads and share their context, as CLONE_FS
/// threads do. Only a live row of another process that shares it withholds
/// the identity, whichever thread asks.
#[test]
fn only_an_outside_sharer_withholds_a_set_id_identity() {
    let set_id = credentials::ExecIdentity { uid: Some(Kuid::stored(7)), gid: Some(Kgid::stored(8)), ..Default::default() };
    let ids = |m: &Manager, pid: u64, image| m.credentials_after_exec(ProcessId(pid), image)
        .map(|c| [c.uid.number(), c.euid.number(), c.suid.number(), c.gid.number(), c.egid.number(), c.sgid.number()]);
    let mut m = manager();
    let shared = m.processes.live_row(&ProcessId(10)).unwrap().cwd.share();
    m.processes.live_row_mut(&ProcessId(11)).unwrap().cwd = shared;
    for pid in [10, 11] {
        m.processes.live_row_mut(&ProcessId(pid)).unwrap().cred.setuid(Kuid::stored(5)).unwrap();
    }
    let gained = Ok([5, 7, 7, 0, 8, 8]);
    let kept = Ok([5, 5, 5, 0, 0, 0]);
    for pid in [10, 11] {
        assert_eq!(ids(&m, pid, set_id), gained, "its own threads are no outside sharers");
    }
    // A leader's row may name no group: its own ID is the group's.
    m.processes.live_row_mut(&ProcessId(10)).unwrap().thread_group_id = None;
    assert_eq!(ids(&m, 11, set_id), gained);
    assert_eq!(ids(&m, 10, set_id), gained);

    let outside = m.processes.live_row(&ProcessId(10)).unwrap().cwd.share();
    m.processes.live_row_mut(&ProcessId(30)).unwrap().cwd = outside;
    let prepared = |m: &Manager| PreparedExecImage {
        image: set_id, cred: m.credentials_after_exec(ProcessId(10), set_id).unwrap(),
    };
    let while_shared = prepared(&m);
    for pid in [10, 11] {
        assert_eq!(ids(&m, pid, set_id), kept, "process 30 shares the context");
        assert_eq!(ids(&m, pid, Default::default()), kept);
    }
    assert_eq!(m.exec_credentials_hold(ProcessId(10), &while_shared, false), Some(true));
    // The sharer exits: a new exec gains the identity, and one past its kill
    // may still commit what it prepared.
    m.processes.live_row_mut(&ProcessId(30)).unwrap().terminated = true;
    assert_eq!(ids(&m, 10, set_id), gained);
    assert_eq!(m.exec_credentials_hold(ProcessId(10), &while_shared, false), Some(false));
    assert_eq!(m.exec_credentials_hold(ProcessId(10), &while_shared, true), Some(true));
    // One that arrives after the image was prepared is never accepted.
    let alone = prepared(&m);
    m.processes.live_row_mut(&ProcessId(30)).unwrap().terminated = false;
    for past_kill in [false, true] {
        assert_eq!(m.exec_credentials_hold(ProcessId(10), &alone, past_kill), Some(false));
    }
    // A released context is shared with nobody, and a missing row has no answer.
    m.processes.live_row_mut(&ProcessId(30)).unwrap().cwd = SharedDirs(None);
    m.processes.live_row_mut(&ProcessId(10)).unwrap().cwd = SharedDirs(None);
    assert_eq!(ids(&m, 10, set_id), gained);
    m.processes.live_row_mut(&ProcessId(10)).unwrap().tombstone = true;
    assert_eq!(ids(&m, 10, set_id), Err(crate::syscall::errno::ESRCH));
    assert_eq!(ids(&m, 99, set_id), Err(crate::syscall::errno::ESRCH));
    assert_eq!(m.exec_credentials_hold(ProcessId(99), &alone, true), None);
}
/// PR_SET_PDEATHSIG(2const): the signal comes when the thread that made the child
/// ends, again when an adopter does, and names the process that ended.
#[test]
fn a_child_is_signalled_at_the_end_of_each_parent_it_has() {
    let mut m = manager();
    let want = |m: &Manager, pid: u64, signal| m.processes.live_row(&ProcessId(pid)).unwrap().reaper.set_death_signal(signal);
    want(&m, 20, 15);
    want(&m, 21, 9);
    // Rows 10 and 11 are threads of one process, and 11 is on the list of 10.
    let share = m.processes.live_row(&ProcessId(10)).unwrap().reaper.share_thread();
    m.processes.live_row_mut(&ProcessId(11)).unwrap().reaper = share;
    want(&m, 10, 3);
    m.processes.live_row_mut(&ProcessId(10)).unwrap().cred.uid = Kuid::stored(5);
    m.processes.live_row_mut(&ProcessId(11)).unwrap().cred.uid = Kuid::stored(5);
    m.processes.live_row_mut(&ProcessId(10)).unwrap().terminated = true;
    assert!(m.settle_exit_children(ProcessId(10), true));
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), (15, ProcessId(10), Kuid::stored(5)))));
    assert_eq!(m.take_parent_death(), None, "no thread of the parent, and no child of another thread");
    // A second pass over the same exit owes nothing more.
    assert!(!m.settle_exit_children(ProcessId(10), true));
    // The setting stays, and the thread that adopted 20 ends with its own child.
    m.processes.live_row_mut(&ProcessId(11)).unwrap().terminated = true;
    assert!(m.settle_exit_children(ProcessId(11), true));
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), (15, ProcessId(10), Kuid::stored(5)))));
    assert_eq!(m.take_parent_death(), Some((ProcessId(21), (9, ProcessId(10), Kuid::stored(5)))));
    assert_eq!(m.take_parent_death(), None);
    // A child that ended first, or that asks for nothing, gets nothing.
    let mut m = manager();
    want(&m, 20, 15);
    m.processes.live_row_mut(&ProcessId(20)).unwrap().terminated = true;
    m.settle_exit_children(ProcessId(10), true);
    assert_eq!(m.take_parent_death(), None);
    // A process whose first thread has ended runs on in another one, and the signal
    // names the process.
    let mut m = manager();
    let peer = m.processes.live_row(&ProcessId(20)).unwrap().reaper.share_thread();
    let mut thread = row(20, &[]);
    thread.reaper = peer;
    m.processes.insert(ProcessId(22), thread);
    want(&m, 20, 15);
    m.processes.live_row_mut(&ProcessId(20)).unwrap().terminated = true;
    assert!(m.settle_exit_children(ProcessId(10), true));
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), (15, ProcessId(10), Kuid::stored(0)))));
    assert_eq!(m.take_parent_death(), None);
    // Two parents end before anybody sends. Each owes the signal that was asked for
    // at its end, whatever the child asks for afterwards.
    let mut m = manager();
    m.processes.live_row_mut(&ProcessId(10)).unwrap().parent = Some(ProcessId(30));
    m.processes.live_row(&ProcessId(30)).unwrap().reaper.set_subreaper(true);
    want(&m, 20, 40);
    for (parent, next) in [(10, 41), (30, 0)] {
        for thread in [parent, parent + 1] {
            m.processes.live_row_mut(&ProcessId(thread)).into_iter().for_each(|row| row.terminated = true);
        }
        assert!(m.settle_exit_children(ProcessId(parent), true));
        want(&m, 20, next);
    }
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), (40, ProcessId(10), Kuid::stored(0)))));
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), (41, ProcessId(30), Kuid::stored(0)))));
    assert_eq!(m.take_parent_death(), None);
}
/// Without memory a signal for a parent's end is owed all the same, and names no parent.
#[test]
fn no_signal_for_a_parents_end_is_lost_without_memory() {
    let child = ReaperState::try_new_process().unwrap();
    let ends = |parent, signal| {
        child.set_death_signal(signal);
        child.parent_ended(ProcessId(parent), Kuid::stored(5));
    };
    assert_eq!(child.take_parent_death(), None); // The lock of the shim takes memory once.
    REFUSED.set(true);
    // A real-time signal comes as often as it is owed, and a standard one once.
    for (parent, signal) in [(10, 15), (11, 9), (12, 64), (13, 1), (14, 9), (15, 64), (16, 64)] {
        ends(parent, signal);
    }
    let owed: [_; 7] = std::array::from_fn(|_| child.take_parent_death());
    REFUSED.set(false);
    let owed_by = |signal, parent, user| Some((signal, ProcessId(parent), Kuid::stored(user)));
    assert_eq!(owed, [owed_by(15, 10, 5), owed_by(1, 0, 0), owed_by(9, 0, 0), owed_by(64, 0, 0), owed_by(64, 0, 0), owed_by(64, 0, 0), None]);
    // With memory each has its parent again.
    ends(20, 9);
    ends(21, 9);
    assert_eq!([(); 3].map(|()| child.take_parent_death()), [owed_by(9, 20, 5), owed_by(9, 21, 5), None]);
}
#[test]
fn orphans_go_to_nearest_live_subreaper_and_then_init() {
    for (nearest_exiting, nearest_tombstone) in [(false, false), (true, false), (false, true)] {
        let mut m = manager();
        m.processes.live_row_mut(&ProcessId(30)).unwrap().parent = Some(ProcessId(20));
        m.processes.live_row_mut(&ProcessId(20)).unwrap().parent = Some(ProcessId(10));
        m.processes.live_row_mut(&ProcessId(20)).unwrap().reaper.set_subreaper(true);
        m.processes.live_row_mut(&ProcessId(10)).unwrap().reaper.set_subreaper(true);
        let nearest = m.processes.row_including_tombstones_mut(&ProcessId(20)).unwrap();
        nearest.exit_started = nearest_exiting;
        nearest.tombstone = nearest_tombstone;
        m.processes.insert(ProcessId(31), row(31, &[]));
        m.settle_exit_children(ProcessId(30), true);
        let target = ProcessId(if nearest_exiting || nearest_tombstone { 10 } else { 20 });
        assert_eq!(m.processes.live_row(&ProcessId(31)).unwrap().parent, Some(target));
        assert!(m.processes.live_row(&target).unwrap().children.contains(&ProcessId(31)));
        assert!(!m.processes.live_row(&ProcessId(1)).unwrap().children.contains(&ProcessId(31)));
    }
}
/// The parent of a process is that of its first thread. The last thread to end was made
/// by one whose row is gone.
#[test]
fn the_last_threads_orphans_find_the_subreaper_above_the_process() {
    let mut m = manager();
    m.processes.live_row_mut(&ProcessId(10)).unwrap().parent = Some(ProcessId(30));
    m.processes.live_row_mut(&ProcessId(10)).unwrap().terminated = true;
    m.processes.live_row_mut(&ProcessId(11)).unwrap().parent = Some(ProcessId(12));
    m.processes.live_row(&ProcessId(30)).unwrap().reaper.set_subreaper(true);
    m.settle_exit_children(ProcessId(11), true);
    assert_eq!(m.processes.live_row(&ProcessId(21)).unwrap().parent, Some(ProcessId(30)));
}
/// A thread of the subreaper is on its way out and still has its children when one of
/// them ends. The orphans go to a thread that stays, not past the process. Rows 10 and
/// 11 are the subreaper, below another one, 30.
#[test]
fn a_subreaper_adopts_while_the_thread_that_forked_ends() {
    for (forked, stays) in [(11, Some(10)), (10, Some(11)), (11, None)] {
        for ended in [false, true] {
            let mut m = manager();
            m.processes.live_row_mut(&ProcessId(10)).unwrap().parent = Some(ProcessId(30));
            m.processes.live_row_mut(&ProcessId(11)).unwrap().parent = Some(ProcessId(10));
            let share = m.processes.live_row(&ProcessId(10)).unwrap().reaper.share_thread();
            m.processes.live_row_mut(&ProcessId(11)).unwrap().reaper = share;
            for subreaper in [10, 30] {
                m.processes.live_row(&ProcessId(subreaper)).unwrap().reaper.set_subreaper(true);
            }
            for thread in [10, 11] {
                let row = m.processes.live_row_mut(&ProcessId(thread)).unwrap();
                row.exit_started = Some(thread) != stays;
                row.terminated = ended && thread == forked;
            }
            m.processes.insert(ProcessId(40), row(40, &[41]));
            m.processes.live_row_mut(&ProcessId(40)).unwrap().parent = Some(ProcessId(forked));
            m.processes.insert(ProcessId(41), row(41, &[]));
            m.settle_exit_children(ProcessId(40), true);
            let adopter = ProcessId(stays.unwrap_or(30));
            assert_eq!(m.processes.live_row(&ProcessId(41)).unwrap().parent, Some(adopter));
            assert!(m.processes.live_row(&adopter).unwrap().children.contains(&ProcessId(41)));
        }
    }
}
'''
for key, text in {
    "CHILD_LIST_PATH": str(ROOT / "kernel/src/process/child_list.rs"),
    "NAMESPACES": host_namespaces.MODULES + host_namespaces.FS_MODULE,
    "PROCESS_MODULES": host_namespaces.PROCESS,
    "CREDENTIALS_PATH": str(ROOT / "kernel/src/process/credentials.rs"),
    "ERRNO_PATH": str(ROOT / "kernel/src/syscall/errno.rs"),
    "PRIORITY_PATH": str(ROOT / "kernel/src/syscall/priority.rs"),
    "SCHED_ATTR_PATH": str(ROOT / "kernel/src/syscall/sched_attr.rs"),
    "LIMITS": limits,
    "\nPOLICY\n": "\n" + policy + "\n",
    "METHODS": methods,
    "ROW_MAP": row_map,
    "CHANGE": change,
    "PERMISSION": permission,
    "PTRACE_STATES": ptrace,
    "SURVIVORS": survivors.replace("super::ptrace::release_one()", "false"),  # No row that ends here traces another.
    "REAPER_STATE": reaper,
}.items():
    harness = harness.replace(key, text)
with tempfile.TemporaryDirectory(prefix="breenix-process-group-") as tmp:
    test = Path(tmp) / "tests.rs"
    test.write_text(harness)
    binary = Path(tmp) / "tests"
    subprocess.run(["rustc", "--edition=2021", "--test", "-Dwarnings", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    subprocess.run([str(binary), "--test-threads=1"], check=True)
