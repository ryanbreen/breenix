#!/usr/bin/env python3
"""E1-13b: run the exit path's production bookkeeping on the host.

The group kill (`signal::delivery::terminate_thread_group_peers`) and an exit's
handling of its children (reparenting, the orphaned process groups) cannot
return an error, so they must not allocate (E1 plan, E1-13b). The functions
are copied out of kernel/src/process/manager.rs, process.rs and
signal/delivery.rs as they are and compiled against stand-in rows, with an
allocator that refuses every allocation while an exit runs. An allocation left
on the exit path aborts the test binary, which is a red result. The group kill
is also driven while rows of the group are created, exit and are reaped
between its kills: each row live when the walk reaches it is killed once, and
a row created during the walk is killed too. An orphaned group's signals are
still owed after the members the exit found are removed (the row removal is
copied too), when a member forked into the group in between, and when the last
row carrying them changes group. A group that has ended is not signalled when
its number is used again (the reap is copied too).

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import os
import sys
import subprocess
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


def function(source, name):
    return block(source, "fn " + name + "(")


def between(source, start, end):
    begin = source.index(start)
    return source[begin:source.index(end, begin)]


manager = (ROOT / "kernel/src/process/manager.rs").read_text()
process = (ROOT / "kernel/src/process/process.rs").read_text()
delivery = (ROOT / "kernel/src/signal/delivery.rs").read_text()
child_list = ROOT / "kernel/src/process/child_list.rs"

MANAGER_FNS = [
    "get_process", "get_process_mut", "thread_group_peer_ids", "reparent_children_to_init",
    "process_group_is_orphaned", "take_row_unconditionally",
    "reap_row", "remove_row_joined", "iter_processes_mut",
    "first_of", "first_has_members", "is_ended_first", "end_namespace", "take_namespace_end",
]
# The exit path's own functions, which E1-13b replaced: the parent tree has the
# list-building forms, this tree the walks (GLUE below calls whichever exists).
for name in ["thread_group_peers", "groups_orphaned_by_exit", "settle_exit_children",
             "mark_groups_orphaned_by_exit", "take_orphaned_group", "group_rows", "group_rows_mut",
             "thread_group_of", "mark_group_peers_for_exit", "next_group_peer_to_end",
             "hand_on_orphan_hangup", "set_process_group", "has_job_parent", "exit_cut_job_parent",
             "mark_orphan_hangup", "mark_parent_ended", "mark_adopted", "declines_zombies", "parent_of_process",
             "surviving_thread", "publish_end", "publish_end_of_first", "decide_zombie", "has_tracer", "held_for_tracer", "traces",
             "leader_waits_for_group", "group_has_other_live_rows"]:
    if "fn " + name + "(" in manager:
        MANAGER_FNS.append(name)
DELIVERY_FNS = ["terminate_thread_group_peers"]
for name in ["mark_thread_group_peers", "mark_group_peer"]:
    if "fn " + name + "(" in delivery:
        DELIVERY_FNS.append(name)

row_map = block(manager, "trait ProcessRowMap {") + "\n" + block(
    manager, "impl ProcessRowMap for Rows<ProcessId, Process> {").replace("Rows<", "BTreeMap<") + "\n" + block(
    manager, "pub(crate) enum ReapOutcome {")
methods = "\n".join(function(manager, name) for name in MANAGER_FNS).replace("super::ptrace::", "ptrace::")
signals = "\n".join(function(delivery, name) for name in DELIVERY_FNS)
# ptrace(2)'s states, without their own tests, which tools/process-needs-host-tests runs.
ptrace = (ROOT / "kernel/src/process/ptrace.rs").read_text().split("#[cfg(test)]")[0]
reaper = between(process, "pub struct ReaperState", "/// How far the end of a PID namespace has come")
job = between(process, "/// A stop or continue a parent has not yet collected", "/// Where the row sits")
members = between(process, "/// How far the end of a PID namespace has come", "/// Process state")
has_child_list = child_list.exists()
children_mod = f'#[path = "{child_list}"]\npub mod child_list;\npub use child_list::ChildList;' if has_child_list else \
    "pub type ChildList = Vec<ProcessId>;"

harness = r'''
#![feature(allocator_api)]
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]
extern crate alloc;
use alloc::vec::Vec;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

thread_local! {
    /// While set, this thread's allocations are refused.
    static REFUSING: Cell<bool> = const { Cell::new(false) };
    /// Allocations refused on this thread.
    static REFUSED: Cell<usize> = const { Cell::new(0) };
}

struct Refusing;

unsafe impl GlobalAlloc for Refusing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSING.try_with(Cell::get).unwrap_or(false) {
            let _ = REFUSED.try_with(|n| n.set(n.get() + 1));
            return core::ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Refusing = Refusing;

/// Run `f` with every allocation on this thread refused.
fn refusing<T>(f: impl FnOnce() -> T) -> T {
    REFUSING.with(|on| on.set(true));
    let out = f();
    REFUSING.with(|on| on.set(false));
    out
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct ProcessId(u64);
impl ProcessId {
    pub const fn new(id: u64) -> Self { ProcessId(id) }
    pub fn as_u64(self) -> u64 { self.0 }
}

pub mod task {
    pub mod fallible {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct NoMemory;
        pub fn push_reserved<T>(buffer: &mut Vec<T>, value: T) {
            assert!(buffer.len() < buffer.capacity(), "push past the room reserved for it");
            buffer.push(value);
        }
    }
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> { Some(crate::CURRENT_THREAD) }
    }
    pub mod exit_tally {
        pub fn withdraw_start() {}
    }
    pub mod process_task {
        pub fn note_process_row_removed() {}
    }
}

@@NAMESPACES@@
@@CHILDREN_MOD@@

@@REAPER_STATE@@

pub mod sync {
    /// Each test has its rows to itself, and the standard Mutex may ask for memory.
    pub struct SpinLock<T>(std::cell::RefCell<T>);
    impl<T> SpinLock<T> {
        pub const fn new(value: T) -> Self { Self(std::cell::RefCell::new(value)) }
        pub fn lock(&self) -> std::cell::RefMut<'_, T> { self.0.borrow_mut() }
    }
}

@@JOB@@
@@MEMBERS@@

pub const SIGKILL: u32 = 9;
pub const CURRENT_THREAD: u64 = 1000;

pub struct Thread { pub id: u64 }
#[derive(Default)]
pub struct Signals { pub pending: u64 }
impl Signals {
    pub fn set_pending(&mut self, sig: u32) { self.pending |= 1 << (sig - 1); }
    pub fn get_handler(&self, _sig: u32) -> &Action { &Action { flags: 0 } }
}
/// What SIGCHLD does: the rows here accept zombies.
pub struct Action { pub flags: u64 }
impl Action { pub fn is_ignore(&self) -> bool { false } }
pub mod signal {
    pub mod constants {
        pub const SIGTRAP: u32 = 5;
        pub const TRAP_BRKPT: i32 = 1;
        pub const TRAP_TRACE: i32 = 2;
        pub const TRAP_HWBKPT: i32 = 4;
        pub const SIGCHLD: u32 = 17;
        pub const SA_NOCLDWAIT: u64 = 2;
    }
}

pub struct Row {
    pub id: ProcessId,
    pub parent: Option<ProcessId>,
    pub children: ChildList,
    pub thread_group_id: Option<u64>,
    pub exit_signal: u8,
    pub pgid: ProcessId,
    pub sid: ProcessId,
    pub job: JobControl,
    pub reaper: ReaperState,
    pub exit_started: bool,
    pub terminated: bool,
    pub tombstone: bool,
    pub killed_by_exec: bool,
    pub group_end_status: Option<i32>,
    pub adopted: Adopted,
    pub end_signalled: bool,
    pub exit_code: Option<i32>,
    pub main_thread: Option<Thread>,
    pub signals: Signals,
    pub cpu: CpuAccount,
    pub lock_owner: Count,
    pub trace: Option<Box<ptrace::Trace<ProcessId>>>,
    pub cred: Cred,
    pub pid_ns: PidNs,
    pub members: Members,
}
pub struct Cred { pub uid: Kuid }
impl Cred { pub fn leave(&mut self) {} }
impl Default for Cred { fn default() -> Self { Self { uid: Kuid::ROOT } } }
/// A CPU account with nothing on it (the reap's credit is not what is tested).
#[derive(Default)]
pub struct CpuAccount { pub finished: Totals, pub waited: Totals, ended: Cell<bool> }
/// How many of a process's threads have not ended (`LockOwner::live_rows`).
pub struct Count(Cell<usize>);
impl Count { pub fn live_rows(&self) -> usize { self.0.get() } }
/// Resource usage with nothing on it, and its totals.
pub struct Usage;
impl Usage { pub fn merge(&mut self, _: Usage) {} }
#[derive(Default)]
pub struct Totals;
impl Totals {
    pub fn read(&self) -> Usage { Usage }
    pub fn add(&self, _: Usage) {}
}
impl CpuAccount {
    pub fn mark_exited(&self) { self.ended.set(true); }
    pub fn exited(&self) -> bool { self.ended.get() }
    pub fn mark_reaped(&self) {}
    pub fn ticks(&self) -> u64 { 0 }
    pub fn children_ticks(&self) -> u64 { 0 }
    pub fn split_ns(&self) -> (u64, u64) { (0, 0) }
    pub fn children_split_ns(&self) -> (u64, u64) { (0, 0) }
    pub fn add_children(&self, _ticks: u64) {}
    pub fn add_children_ns(&self, _user: u64, _system: u64) {}
}
#[macro_export]
macro_rules! trace_count { ($($t:tt)*) => {}; }
#[macro_export]
macro_rules! trace_count_add { ($($t:tt)*) => {}; }
impl Row {
    fn is_terminated(&self) -> bool { self.terminated || self.tombstone }
    fn is_tombstone(&self) -> bool { self.tombstone }
    fn thread_group(&self) -> ProcessId { self.thread_group_id.map_or(self.id, ProcessId) }
    fn sends_sigchld(&self) -> bool { u32::from(self.exit_signal) == signal::constants::SIGCHLD }
    fn is_non_leader_thread(&self) -> bool { self.thread_group_id.is_some_and(|group| group != self.id.0) }
    /// As `Process::claim_reap`: a terminated row not yet reaped becomes a
    /// tombstone. The resources of the rows here never retire, so a reaped row
    /// stays in the table as a tombstone.
    fn claim_reap(&mut self, _reaper: ProcessId, _status: i32) -> bool {
        if self.tombstone || !self.is_terminated() { return false; }
        self.tombstone = true;
        true
    }
    fn is_reaped(&self) -> bool { self.tombstone }
    fn is_retired(&self) -> bool { false }
    fn ledger_settled(&self) -> bool { true }
    fn publish_identity(&self) {}
    fn restate_exit_status(&mut self, exit_code: i32) {
        if self.terminated { self.exit_code = Some(exit_code); }
    }
}
pub type Process = Row;

@@ROW_MAP@@

/// ptrace(2)'s states: no row here is traced.
pub mod ptrace {
@@PTRACE@@
}

pub struct Manager { processes: BTreeMap<ProcessId, Row>, designated_init: Option<ProcessId> }
impl Manager {
@@METHODS@@
    // Who is sent the signal of an end is in tests/child_wait_host.py.
    fn signal_end(&mut self, _: ProcessId) -> Option<u64> { None }
    fn signal_tracer(&mut self, _: ProcessId) -> Option<u64> { None }
}

pub mod tracing { pub mod providers { pub mod teardown {
    pub fn record_init_reparent(_: usize, _: bool) {}
    pub fn record_init_designation_retired() {}
} } }

thread_local! {
    static MANAGER: RefCell<Option<Manager>> = const { RefCell::new(None) };
    /// The kills the group kill made, in order (room reserved by the test).
    static KILLS: RefCell<Vec<ProcessId>> = const { RefCell::new(Vec::new()) };
    /// Run after each kill, with the process manager released.
    static AFTER_KILL: RefCell<Option<Box<dyn FnMut(ProcessId)>>> = const { RefCell::new(None) };
}

pub mod process {
    pub use crate::ProcessId;
@@PROCESS@@    pub type ProcessManager = crate::Manager;
    pub fn with_process_manager<T>(f: impl FnOnce(&mut crate::Manager) -> T) -> Option<T> {
        crate::MANAGER.with(|m| m.borrow_mut().as_mut().map(f))
    }
}

@@FS@@
pub mod syscall {
#[path = "@@ERRNO@@"]
pub mod errno;
pub mod pidfd {
    thread_local! {
        /// How often who polls a pidfd was told to look.
        pub static TOLD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    pub fn ended_or_reaped() { TOLD.set(TOLD.get() + 1); }
}
pub mod signal {
    /// The kill ends the row (a stand-in for the scheduler's teardown).
    pub fn kill_process_now(peer: crate::ProcessId, _exit_code: i32, _claim: Option<bool>) {
        crate::KILLS.with(|kills| crate::task::fallible::push_reserved(&mut kills.borrow_mut(), peer));
        crate::process::with_process_manager(|m| {
            if let Some(row) = m.processes.get_mut(&peer) { row.terminated = true; }
        });
        let hook = crate::AFTER_KILL.with(|hook| hook.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook(peer);
            crate::AFTER_KILL.with(|slot| *slot.borrow_mut() = Some(hook));
        }
    }
} }

@@SIGNALS@@

fn row(id: u64, group: u64, parent: u64, pgid: u64, sid: u64) -> Row {
    Row {
        id: ProcessId(id), parent: Some(ProcessId(parent)), children: ChildList::default(),
        thread_group_id: Some(group), exit_signal: signal::constants::SIGCHLD as u8, pgid: ProcessId(pgid), sid: ProcessId(sid), job: JobControl::default(),
        reaper: ReaperState::try_new_process().unwrap(), exit_started: false, terminated: false, tombstone: false,
        killed_by_exec: false, group_end_status: None, adopted: Adopted::Settled, end_signalled: false, exit_code: None,
        main_thread: Some(Thread { id }), signals: Signals::default(), cpu: CpuAccount::default(), lock_owner: Count(Cell::new(1)), trace: None,
        cred: Cred::default(), pid_ns: PidNs::FIRST, members: Members::Free,
    }
}

fn install(rows: Vec<Row>, init: u64) {
    let processes = rows.into_iter().map(|row| (row.id, row)).collect();
    MANAGER.with(|m| *m.borrow_mut() = Some(Manager { processes, designated_init: Some(ProcessId(init)) }));
    KILLS.with(|kills| { kills.borrow_mut().clear(); kills.borrow_mut().reserve(16); });
    AFTER_KILL.with(|hook| *hook.borrow_mut() = None);
}

fn with_rows<T>(f: impl FnOnce(&mut BTreeMap<ProcessId, Row>) -> T) -> T {
    process::with_process_manager(|m| f(&mut m.processes)).unwrap()
}

fn kills() -> Vec<u64> { KILLS.with(|kills| kills.borrow().iter().map(|p| p.0).collect()) }

@@GLUE@@

/// Whoever reaps a process, its adopter included, tells who polls a pidfd for it.
/// A reap that finds nothing to take does not.
#[test]
fn each_reaping_tells_who_polls_a_pidfd() {
    use syscall::pidfd::TOLD;
    install(vec![row(1, 1, 0, 1, 1), row(20, 20, 1, 20, 20)], 1);
    let reap = || process::with_process_manager(|m| {
        matches!(m.reap_row(ProcessId(20), ProcessId(1), 0), ReapOutcome::Claimed(_))
    }).unwrap();
    let before = TOLD.get();
    assert!(!reap(), "a live process was reaped");
    assert_eq!(TOLD.get(), before);
    with_rows(|rows| rows.get_mut(&ProcessId(20)).unwrap().terminated = true);
    assert!(reap());
    assert_eq!(TOLD.get(), before + 1);
    assert!(!reap(), "a process was reaped twice");
    assert_eq!(TOLD.get(), before + 1);
}

/// The group kill meets rows created, exiting and reaped between its kills:
/// a row created during the walk is killed, a row that exited or was reaped
/// before the walk reached it is not, and no row is killed twice.
#[test]
fn group_kill_meets_rows_created_exiting_and_reaped_during_the_walk() {
    let mut rows = vec![row(1, 1, 0, 1, 1)];
    for id in [10, 11, 12, 13, 14] {
        rows.push(row(id, 10, 1, 10, 10));
    }
    rows[1].main_thread = Some(Thread { id: CURRENT_THREAD });
    install(rows, 1);
    AFTER_KILL.with(|hook| *hook.borrow_mut() = Some(Box::new(|killed: ProcessId| {
        if killed.0 != 11 { return; }
        with_rows(|rows| {
            // A thread created during the walk (PIDs are never reused, so it
            // has the highest one), a peer that exits on its own, and one
            // that exits and is reaped.
            rows.insert(ProcessId(15), row(15, 10, 1, 10, 10));
            rows.get_mut(&ProcessId(13)).unwrap().terminated = true;
            rows.remove(&ProcessId(14));
        });
    })));
    terminate_thread_group_peers(ProcessId(10), 7);
    assert_eq!(kills(), [11, 12, 15], "the walk's kills");
    with_rows(|rows| {
        for (pid, row) in rows.iter().filter(|(pid, _)| pid.0 >= 11) {
            assert!(row.is_terminated(), "{pid:?} outlived the group kill");
        }
    });
}

/// An exit with every allocation refused completes: its children go to init,
/// whose list has no spare room, the process group the exit leaves orphaned
/// with a stopped member is found once, a child that asked for it is owed its
/// signal, and the group kill ends each peer.
#[test]
fn an_exit_with_every_allocation_refused_completes() {
    // Process 20 (session 5, parent 5) exits. Its children 21 and 22 are in
    // group 21, which 20 kept connected to the session: after the exit their
    // parent is init, so group 21 is orphaned, and 21 is stopped.
    let mut rows = vec![row(1, 1, 0, 1, 1), row(2, 2, 1, 1, 1), row(5, 5, 1, 5, 5), row(20, 20, 5, 20, 5)];
    rows.push(row(21, 21, 20, 21, 5));
    rows.push(row(22, 22, 20, 21, 5));
    rows[4].job.stopped = Some(19);
    // Thread group 30: the exiting thread 30 and its peers 31 and 32.
    for id in [30, 31, 32] {
        rows.push(row(id, 30, 1, 30, 30));
    }
    install(rows, 1);
    with_rows(|rows| {
        add_children(rows, 1, &[2]);
        add_children(rows, 20, &[21, 22]);
        rows[&ProcessId(22)].reaper.set_death_signal(15);
        rows.get_mut(&ProcessId(20)).unwrap().terminated = true;
    });
    let mut groups = Vec::with_capacity(4);
    REFUSED.with(|n| n.set(0));
    refusing(|| {
        exit_children(ProcessId(20), &mut groups);
        terminate_thread_group_peers(ProcessId(30), 9);
    });
    assert_eq!(REFUSED.with(Cell::get), 0, "the exit asked for memory");
    assert_eq!(groups, [ProcessId(21)], "the orphaned groups");
    with_rows(|rows| {
        let init: Vec<u64> = rows[&ProcessId(1)].children.iter().map(|p| p.0).collect();
        assert_eq!(init, [2, 21, 22], "init's children");
        assert_eq!(rows[&ProcessId(21)].parent, Some(ProcessId(1)));
        assert_eq!(rows[&ProcessId(22)].parent, Some(ProcessId(1)));
        assert!(rows[&ProcessId(20)].children.iter().next().is_none());
        assert_eq!(rows[&ProcessId(22)].reaper.take_parent_death(), Some((15, ProcessId(20), Kuid::ROOT)));
    });
    let mut killed = kills();
    killed.sort();
    assert_eq!(killed, [31, 32], "the group kill's kills");
}

/// pid_namespaces(7): the first process of a PID namespace adopts what is orphaned in it,
/// a process that entered from outside included, and its own end is the others' end: no
/// process is made there any more, they are to be sent SIGKILL once, and it is not waited
/// for until each of them has been.
#[test]
fn a_pid_namespace_ends_with_its_first_process() {
    let inside = PidNs::new(&PidNs::FIRST, UserNs::FIRST, 4026532000, None).unwrap();
    // 20, made by 5, is the first process of the namespace, 21 its child, and 22 that one's.
    // 23 is in it too, and its parent, 5, is not.
    let mut rows = vec![row(1, 1, 0, 1, 1), row(5, 5, 1, 5, 5), row(20, 20, 5, 20, 5), row(21, 21, 20, 20, 5)];
    rows.push(row(22, 22, 21, 20, 5));
    rows.push(row(23, 23, 5, 20, 5));
    for (row, number) in rows[2..].iter_mut().zip(1u32..) {
        inside.enter(row.id, &[number], &|_| false).unwrap();
        row.pid_ns = inside.clone();
    }
    install(rows, 1);
    with_rows(|rows| {
        add_children(rows, 5, &[20, 23]);
        add_children(rows, 20, &[21]);
        add_children(rows, 21, &[22]);
        rows.get_mut(&ProcessId(21)).unwrap().terminated = true;
    });
    let mut groups = Vec::with_capacity(4);
    let end = |id: u64, groups: &mut Vec<ProcessId>| {
        with_rows(|rows| {
            let row = rows.get_mut(&ProcessId(id)).unwrap();
            row.terminated = true;
            row.lock_owner.0.set(0);
        });
        refusing(|| exit_children(ProcessId(id), groups));
    };
    end(21, &mut groups);
    with_rows(|rows| assert_eq!(rows[&ProcessId(22)].parent, Some(ProcessId(20)), "the orphan went outside"));
    assert!(!inside.ended());
    end(20, &mut groups);
    assert!(inside.ended() && inside.enter(ProcessId(30), &[], &|_| false).is_err());
    let ask = |f: fn(&mut Manager) -> bool| process::with_process_manager(f).unwrap();
    assert!(ask(|m| m.take_namespace_end().is_some()) && !ask(|m| m.take_namespace_end().is_some()));
    assert!(ask(|m| m.leader_waits_for_group(ProcessId(20))));
    // The parent of 21 and 22 is 20 itself, and that of 23 is outside.
    for (member, parent) in [(21, 20), (22, 20), (23, 5)] {
        with_rows(|rows| rows.get_mut(&ProcessId(member)).unwrap().terminated = true);
        assert!(ask(|m| m.leader_waits_for_group(ProcessId(20))), "{member} has not been reaped");
        let reaped = process::with_process_manager(|m| m.reap_row(ProcessId(member), ProcessId(parent), 0)).unwrap();
        assert!(matches!(reaped, ReapOutcome::Claimed(_)));
    }
    assert!(!ask(|m| m.leader_waits_for_group(ProcessId(20))));
}

/// Which exits orphan a stopped group (POSIX, "Orphaned Process Group" and
/// _exit). In session 5, shell 5 is the parent of 20, which leads group 20 and
/// is the parent of 21; init is the parent of the stopped rows 22 and 23.
#[test]
fn an_exit_signals_only_the_stopped_groups_it_orphans() {
    // The parent of 21, 21's group, 22's group, 23's group, and the row that
    // exits; then the groups the exit orphans.
    let found = |parent, group, group_22, group_23, exiting: u64| {
        let mut rows = vec![row(1, 1, 0, 1, 1), row(5, 5, 1, 5, 5), row(20, 20, 5, 20, 5)];
        rows.push(row(21, 21, parent, group, 5));
        rows.push(row(22, 22, 1, group_22, 5));
        rows.push(row(23, 23, 1, group_23, 5));
        for stopped in &mut rows[3..] { stopped.job.stopped = Some(19); }
        install(rows, 1);
        with_rows(|rows| {
            add_children(rows, parent, &[21]);
            rows.get_mut(&ProcessId(exiting)).unwrap().terminated = true;
        });
        let mut groups = Vec::with_capacity(4);
        exit_children(ProcessId(exiting), &mut groups);
        assert!(!exit_finds_orphaned_groups(ProcessId(exiting)), "a second exit pass found a group");
        groups.iter().map(|group| group.0).collect::<Vec<_>>()
    };
    // 20 was the last member of group 20 with the shell as its parent.
    assert_eq!(found(20, 20, 22, 23, 20), [20]);
    // Its child 21 was what kept group 21, which 22 is in too.
    assert_eq!(found(20, 21, 21, 23, 20), [21]);
    // Both at once; group 23 was orphaned before, and is left alone.
    assert_eq!(found(20, 21, 20, 23, 20), [20, 21]);
    // 21 is still the shell's child, so group 20 has a job parent.
    assert_eq!(found(5, 20, 22, 23, 20), [0u64; 0]);
}

/// An orphaned group's SIGHUP and SIGCONT are still owed when every member
/// the exit found has gone before they are sent: after PROCESS_MANAGER is
/// released, a member forks a child into the group, then the members the exit
/// found exit and their rows are removed. The group is still taken, once.
#[test]
fn an_orphaned_group_is_signalled_after_its_found_members_are_removed() {
    // As above: 20 exits, leaving group 21 (members 21, stopped, and 22)
    // orphaned in session 5.
    let mut rows = vec![row(1, 1, 0, 1, 1), row(5, 5, 1, 5, 5), row(20, 20, 5, 20, 5)];
    rows.push(row(21, 21, 20, 21, 5));
    rows.push(row(22, 22, 20, 21, 5));
    rows[3].job.stopped = Some(19);
    install(rows, 1);
    with_rows(|rows| {
        add_children(rows, 20, &[21, 22]);
        rows.get_mut(&ProcessId(20)).unwrap().terminated = true;
    });
    assert!(exit_finds_orphaned_groups(ProcessId(20)), "the exit found no orphaned group");
    // 22 forks 23 into group 21 (a fork publishes the row as built), then 21
    // and 22 exit and are reaped.
    with_rows(|rows| { rows.insert(ProcessId(23), row(23, 23, 22, 21, 5)); });
    process::with_process_manager(|m| {
        for pid in [21, 22] {
            m.processes.get_mut(&ProcessId(pid)).unwrap().terminated = true;
            drop(m.take_row_unconditionally(ProcessId(pid)));
        }
    });
    assert_eq!(next_orphaned_group(), Some(ProcessId(21)), "group 21's signals were lost");
    assert_eq!(next_orphaned_group(), None, "a group was taken twice");
}

/// End `pid` and remove its row, as the join does once it is reaped and retired.
fn end_and_remove(pid: u64) {
    process::with_process_manager(|m| {
        m.processes.get_mut(&ProcessId(pid)).unwrap().terminated = true;
        drop(m.take_row_unconditionally(ProcessId(pid)));
    });
}

/// Both of an exit's orphaned groups keep their signals when the last row
/// carrying one group's mark joins the other group and the other group's last
/// marked row is then removed (review of 61b2195a6).
#[test]
fn a_group_keeps_its_signals_when_its_last_carrier_changes_group() {
    // 20 exits, leaving groups 21 (21, stopped, and 22) and 40 (40, stopped)
    // orphaned in session 5.
    let mut rows = vec![row(1, 1, 0, 1, 1), row(5, 5, 1, 5, 5), row(20, 20, 5, 20, 5)];
    rows.push(row(21, 21, 20, 21, 5));
    rows.push(row(22, 22, 20, 21, 5));
    rows.push(row(40, 40, 20, 40, 5));
    rows[3].job.stopped = Some(19);
    rows[5].job.stopped = Some(19);
    install(rows, 1);
    with_rows(|rows| {
        add_children(rows, 20, &[21, 22, 40]);
        rows.get_mut(&ProcessId(20)).unwrap().terminated = true;
    });
    assert!(exit_finds_orphaned_groups(ProcessId(20)), "the exit found no orphaned group");
    // 22 forks 23 into group 21 and 21 is removed, so 22 is the last row
    // carrying group 21's mark. 22 joins group 40 (setpgid), and 40 is removed.
    with_rows(|rows| { rows.insert(ProcessId(23), row(23, 23, 22, 21, 5)); });
    end_and_remove(21);
    process::with_process_manager(|m| join_group(m, 22, 40));
    end_and_remove(40);
    let mut taken = Vec::with_capacity(4);
    while let Some(pgid) = next_orphaned_group() {
        task::fallible::push_reserved(&mut taken, pgid.0);
    }
    taken.sort();
    assert_eq!(taken, [21, 40], "the groups signalled");
}

/// A group that has ended is not sent the signals an exit owed it when a new
/// group takes its number: the member the exit marked is reaped, the group's
/// other row is a tombstone, and the former leader then makes group 21 again
/// (review of 61b2195a6).
#[test]
fn a_new_group_with_an_ended_groups_number_is_not_signalled() {
    // 20 exits. Its child 21 has left group 21 for group 5; group 21 holds 22,
    // stopped, and the tombstone 24. Group 21 is left orphaned.
    let mut rows = vec![row(1, 1, 0, 1, 1), row(5, 5, 1, 5, 5), row(20, 20, 5, 20, 5)];
    rows.push(row(21, 21, 20, 5, 5));
    rows.push(row(22, 22, 20, 21, 5));
    rows.push(row(24, 24, 1, 21, 5));
    rows[4].job.stopped = Some(19);
    rows[5].tombstone = true;
    install(rows, 1);
    with_rows(|rows| {
        add_children(rows, 20, &[21, 22]);
        rows.get_mut(&ProcessId(20)).unwrap().terminated = true;
    });
    assert!(exit_finds_orphaned_groups(ProcessId(20)), "the exit found no orphaned group");
    // 22 is killed and reaped, which ends group 21; then 21 calls setpgid(0, 0).
    process::with_process_manager(|m| {
        m.processes.get_mut(&ProcessId(22)).unwrap().terminated = true;
        assert!(matches!(m.reap_row(ProcessId(22), ProcessId(1), 9), ReapOutcome::Claimed(None)));
        join_group(m, 21, 21);
    });
    assert_eq!(next_orphaned_group(), None, "the new group 21 was sent the ended group's signals");
}
'''

# How each tree runs an exit's children step and adds a child (the parent
# tree's forms are the process_task exit path's: take the list, reparent,
# then ask for the orphaned groups).
if "fn settle_exit_children(" in manager:
    glue = r'''
fn exit_children(pid: ProcessId, groups: &mut Vec<ProcessId>) {
    let orphaned = process::with_process_manager(|m| m.settle_exit_children(pid, true)).unwrap();
    if orphaned {
        while let Some(pgid) = process::with_process_manager(|m| m.take_orphaned_group()).flatten() {
            task::fallible::push_reserved(groups, pgid);
        }
    }
}
fn add_children(rows: &mut BTreeMap<ProcessId, Row>, parent: u64, children: &[u64]) {
    let list = &mut rows.get_mut(&ProcessId(parent)).unwrap().children;
    for &child in children {
        list.try_reserve_one().unwrap();
        list.push_reserved(ProcessId(child));
    }
}
fn exit_finds_orphaned_groups(pid: ProcessId) -> bool {
    process::with_process_manager(|m| m.settle_exit_children(pid, true)).unwrap()
}
fn next_orphaned_group() -> Option<ProcessId> {
    process::with_process_manager(|m| m.take_orphaned_group()).flatten()
}
'''
else:
    glue = r'''
fn exit_children(pid: ProcessId, groups: &mut Vec<ProcessId>) {
    let found = process::with_process_manager(|m| {
        let children = core::mem::take(&mut m.processes.get_mut(&pid).unwrap().children);
        m.reparent_children_to_init(pid, &children);
        m.groups_orphaned_by_exit(pid, &children)
    }).unwrap();
    for pgid in found {
        task::fallible::push_reserved(groups, pgid);
    }
}
fn add_children(rows: &mut BTreeMap<ProcessId, Row>, parent: u64, children: &[u64]) {
    let list = &mut rows.get_mut(&ProcessId(parent)).unwrap().children;
    list.extend(children.iter().map(|&child| ProcessId(child)));
    list.shrink_to_fit();
}
thread_local! {
    /// The groups the exit found, sent after PROCESS_MANAGER is released.
    static FOUND: RefCell<Vec<ProcessId>> = const { RefCell::new(Vec::new()) };
}
fn exit_finds_orphaned_groups(pid: ProcessId) -> bool {
    let mut found = Vec::with_capacity(4);
    exit_children(pid, &mut found);
    found.reverse();
    let any = !found.is_empty();
    FOUND.with(|groups| *groups.borrow_mut() = found);
    any
}
fn next_orphaned_group() -> Option<ProcessId> {
    FOUND.with(|groups| groups.borrow_mut().pop())
}
'''

# How each tree moves a process into a process group (setpgid, setsid): this
# tree's manager method, or the parent tree's loop in syscall/session.rs, which
# sets each row's pgid.
if "fn set_process_group(" in manager:
    session = (ROOT / "kernel/src/syscall/session.rs").read_text()
    for name in ["sys_setpgid", "sys_setsid"]:
        body = function(session, name)
        assert "set_process_group(" in body and "row.pgid =" not in body, \
            name + " does not move its rows through ProcessManager::set_process_group"
    glue += r'''
fn join_group(m: &mut Manager, group: u64, pgid: u64) {
    m.set_process_group(group, ProcessId(pgid), None);
}
'''
else:
    glue += r'''
fn join_group(m: &mut Manager, group: u64, pgid: u64) {
    for (_, row) in m.iter_processes_mut() {
        if row.thread_group_id.unwrap_or(row.id.as_u64()) == group {
            row.pgid = ProcessId(pgid);
            row.publish_identity();
        }
    }
}
'''

harness = (harness.replace("@@CHILDREN_MOD@@", children_mod).replace("@@REAPER_STATE@@", reaper).replace("@@JOB@@", job)
           .replace("@@ROW_MAP@@", row_map).replace("@@METHODS@@", methods).replace("@@SIGNALS@@", signals)
           .replace("@@GLUE@@", glue).replace("@@PTRACE@@", ptrace).replace("@@MEMBERS@@", members)
           .replace("@@NAMESPACES@@", host_namespaces.MODULES).replace("@@PROCESS@@", host_namespaces.PROCESS)
           .replace("@@FS@@", host_namespaces.FS_MODULE).replace("@@ERRNO@@", str(ROOT / "kernel/src/syscall/errno.rs")))

with tempfile.TemporaryDirectory(prefix="breenix-exit-walk-") as tmp:
    test = Path(tmp) / "exit_walk.rs"
    test.write_text(harness)
    binary = Path(tmp) / "exit_walk"
    env = dict(os.environ, CARGO_BUILD_JOBS="4")
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, env=env, check=True)
    subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]], check=True)
