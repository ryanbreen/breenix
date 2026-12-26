#!/usr/bin/env python3
"""Run production group-child and credential logic against explicit process-row shims."""
from pathlib import Path
import subprocess
import tempfile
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
reaper = process[process.index("pub struct ReaperState"):process.index("/// Process state")]
handlers = (ROOT / "kernel/src/syscall/handlers.rs").read_text()
methods = "\n".join(item(manager, "fn " + name + "(") for name in (
    "wait_children", "thread_group_peer_ids", "reparent_children_to_init",
    "settle_exit_children", "mark_parent_ended", "take_parent_death", "iter_processes_mut", "iter_processes",
    "credentials_after_exec", "exec_credentials_hold",
)).replace("super::credentials::", "credentials::")
row_map = "\n".join(item(manager, signature) for signature in (
    "trait ProcessRowMap", "impl ProcessRowMap for",
))
change = item(handlers, "fn change_credentials(")
survivors = item((ROOT / "kernel/src/syscall/signal.rs").read_text(), "pub(crate) fn signal_survivors(")
harness = r'''
#![feature(allocator_api)]
extern crate alloc;
use alloc::vec::Vec;
use std::collections::BTreeMap;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct ProcessId(u64);
impl ProcessId {
    pub fn new(id: u64) -> Self { Self(id) }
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
pub mod fs {
    #[path = "ATTRS_PATH"]
    pub mod attrs;
}
#[path = "CREDENTIALS_PATH"]
pub mod credentials;
pub struct Process {
    pub reaper: ReaperState,
    pub thread_group_id: Option<u64>,
    pub children: ChildList,
    pub parent: Option<ProcessId>,
    pub exit_started: bool,
    pub group_end_status: Option<i32>,
    pub tombstone: bool,
    pub terminated: bool,
    pub cred: credentials::ProcessCredentials,
    pub cwd: SharedDirs,
    pub published_identity: std::cell::Cell<(u32, u32, u32)>,
}
impl Process {
    fn is_terminated(&self) -> bool { self.terminated || self.tombstone }
    fn is_tombstone(&self) -> bool { self.tombstone }
    // This harness has no signal mirror; retain the published credential identity.
    fn publish_identity(&self) {
        self.published_identity.set((self.cred.uid, self.cred.euid, self.cred.suid));
    }
}
ROW_MAP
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
        assert_eq!(tid, 7);
        self.processes.live_row(&ProcessId(10)).map(|r| (ProcessId(10), r))
    }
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
        reaper: ReaperState::try_new_process().unwrap(),
        thread_group_id: Some(group),
        children,
        parent: Some(ProcessId(1)),
        exit_started: false,
        group_end_status: None,
        tombstone: false,
        terminated: false,
        cred: credentials::ProcessCredentials::root(),
        cwd: SharedDirs::new(),
        published_identity: std::cell::Cell::new((0, 0, 0)),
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
pub mod task {
    pub mod scheduler { pub fn current_thread_id() -> Option<u64> { Some(7) } }
    pub mod thread {
        #[derive(Default)]
        pub struct ThreadSignals { pub signalling_survivors: std::sync::atomic::AtomicBool }
        pub fn share_current_thread_signals() -> Option<std::sync::Arc<ThreadSignals>> {
            static CURRENT: std::sync::OnceLock<std::sync::Arc<ThreadSignals>> = std::sync::OnceLock::new();
            Some(CURRENT.get_or_init(Default::default).clone())
        }
    }
}
pub mod signal { pub mod constants { pub const SI_USER: i32 = 0; } }
/// The senders of what an exit owes, with a SIGKILL that ends its process at once, on
/// the stack of the sender, as `kill_process_now` does.
mod survivors {
    use crate::{process::with_process_manager, ProcessId, ProcessRowMap};
    use std::cell::Cell;
    thread_local!(static DEPTH: Cell<u32> = const { Cell::new(0) });
    thread_local!(static DEEPEST: Cell<u32> = const { Cell::new(0) });
    struct SigInfo;
    impl SigInfo { fn sender(_: i32, _: u32, _: u32) -> Self { Self } }
    enum Sender { Kernel }
    fn signal_orphaned_groups() {}
    fn send_signal_to_process(pid: ProcessId, sig: u32, Sender::Kernel: Sender, _: SigInfo) {
        assert_eq!(sig, 9);
        DEPTH.set(DEPTH.get() + 1);
        DEEPEST.set(DEEPEST.get().max(DEPTH.get()));
        exit(pid);
        DEPTH.set(DEPTH.get() - 1);
    }
    fn exit(pid: ProcessId) {
        with_process_manager(|manager| {
            manager.processes.live_row_mut(&pid).unwrap().terminated = true;
            manager.settle_exit_children(pid, true)
        });
        signal_survivors();
    }
SURVIVORS
    /// A chain of processes, each of which asked for SIGKILL at its parent's end.
    #[test]
    fn a_chain_that_dies_with_its_first_process_takes_the_stack_of_one_exit() {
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
    pub use crate::credentials;
    pub fn manager() -> std::sync::MutexGuard<'static, Option<crate::Manager>> {
        static STATE: std::sync::Mutex<Option<crate::Manager>> = std::sync::Mutex::new(None);
        STATE.lock().unwrap()
    }
    pub fn with_process_manager<R>(f: impl FnOnce(&mut crate::Manager) -> R) -> Option<R> {
        manager().as_mut().map(f)
    }
}
pub mod syscall {
    pub mod errno { pub const EINTR: i32 = 4; pub const EINVAL: i32 = 22; pub const EPERM: i32 = 1; pub const ESRCH: i32 = 3; pub const ECHILD: i32 = 10; pub const ENOMEM: i32 = 12; }
    #[derive(Debug, PartialEq)]
    pub enum SyscallResult { Ok(u64), Err(u64) }
    pub mod handlers {
        use super::SyscallResult;
        use crate::ProcessRowMap;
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
            assert_eq!(change_credentials(|c| c.setresgid(8, u32::MAX, u32::MAX)), SyscallResult::Ok(0));
            assert_eq!(wish.death_signal(), 15, "the effective IDs are the same");
            assert_eq!(change_credentials(|c| c.setgid(1000)), SyscallResult::Ok(0));
            assert_eq!(wish.death_signal(), 0);
            assert_eq!(change_credentials(|c| c.setuid(1000)), SyscallResult::Ok(0));
            for pid in [10, 11] {
                let state = crate::process::manager();
                let c = &state.as_ref().unwrap().processes.live_row(&crate::ProcessId(pid)).unwrap().cred;
                assert_eq!((c.uid, c.euid, c.gid, c.egid), (1000, 1000, 1000, 1000));
                assert_eq!(c.no_new_privs, pid == 11);
                assert_eq!(state.as_ref().unwrap().processes.live_row(&crate::ProcessId(pid)).unwrap().published_identity.get(), (1000, 1000, 1000));
            }
            assert_eq!(change_credentials(|c| c.setuid(0)), SyscallResult::Err(1));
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
    assert_eq!(m.wait_children(ProcessId(11), false).unwrap(), [ProcessId(11), ProcessId(20), ProcessId(21)]);
    assert_eq!(m.wait_children(ProcessId(11), true).unwrap(), [ProcessId(21)]);
}
#[test]
fn children_remain_in_group_when_spawning_thread_exits() {
    let mut m = manager();
    m.processes.live_row_mut(&ProcessId(10)).unwrap().terminated = true;
    m.settle_exit_children(ProcessId(10), true);
    assert_eq!(m.processes.live_row(&ProcessId(20)).unwrap().parent, Some(ProcessId(11)));
    assert_ne!(m.processes.live_row(&ProcessId(11)).unwrap().parent, Some(ProcessId(11)));
    assert!(m.wait_children(ProcessId(11), true).unwrap().contains(&ProcessId(20)));
    m.processes.live_row_mut(&ProcessId(11)).unwrap().terminated = true;
    m.settle_exit_children(ProcessId(11), true);
    assert_eq!(m.processes.live_row(&ProcessId(20)).unwrap().parent, Some(ProcessId(1)));
}
/// Rows 10 and 11 are one process's threads and share their context, as CLONE_FS
/// threads do. Only a live row of another process that shares it withholds
/// the identity, whichever thread asks.
#[test]
fn only_an_outside_sharer_withholds_a_set_id_identity() {
    let set_id = credentials::ExecIdentity { uid: Some(7), gid: Some(8) };
    let ids = |m: &Manager, pid: u64, image| m.credentials_after_exec(ProcessId(pid), image)
        .map(|c| [c.uid, c.euid, c.suid, c.gid, c.egid, c.sgid]);
    let mut m = manager();
    let shared = m.processes.live_row(&ProcessId(10)).unwrap().cwd.share();
    m.processes.live_row_mut(&ProcessId(11)).unwrap().cwd = shared;
    for pid in [10, 11] {
        m.processes.live_row_mut(&ProcessId(pid)).unwrap().cred.setuid(5).unwrap();
    }
    let gained = Some([5, 7, 7, 0, 8, 8]);
    let kept = Some([5, 5, 5, 0, 0, 0]);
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
    assert_eq!(ids(&m, 10, set_id), None);
    assert_eq!(ids(&m, 99, set_id), None);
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
    m.processes.live_row_mut(&ProcessId(10)).unwrap().cred.uid = 5;
    m.processes.live_row_mut(&ProcessId(11)).unwrap().cred.uid = 5;
    m.processes.live_row_mut(&ProcessId(10)).unwrap().terminated = true;
    assert!(m.settle_exit_children(ProcessId(10), true));
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), 15, 10, 5)));
    assert_eq!(m.take_parent_death(), None, "no thread of the parent, and no child of another thread");
    // A second pass over the same exit owes nothing more.
    assert!(!m.settle_exit_children(ProcessId(10), true));
    // The setting stays, and the thread that adopted 20 ends with its own child.
    m.processes.live_row_mut(&ProcessId(11)).unwrap().terminated = true;
    assert!(m.settle_exit_children(ProcessId(11), true));
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), 15, 10, 5)));
    assert_eq!(m.take_parent_death(), Some((ProcessId(21), 9, 10, 5)));
    assert_eq!(m.take_parent_death(), None);
    // A child that ended first, or that asks for nothing, gets nothing.
    let mut m = manager();
    want(&m, 20, 15);
    m.processes.live_row_mut(&ProcessId(20)).unwrap().terminated = true;
    assert!(!m.settle_exit_children(ProcessId(10), true));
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
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), 15, 10, 0)));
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
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), 40, 10, 0)));
    assert_eq!(m.take_parent_death(), Some((ProcessId(20), 41, 30, 0)));
    assert_eq!(m.take_parent_death(), None);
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
'''
for key, text in {
    "CHILD_LIST_PATH": str(ROOT / "kernel/src/process/child_list.rs"),
    "CREDENTIALS_PATH": str(ROOT / "kernel/src/process/credentials.rs"),
    "ATTRS_PATH": str(ROOT / "kernel/src/fs/attrs.rs"),
    "METHODS": methods,
    "ROW_MAP": row_map,
    "CHANGE": change,
    "SURVIVORS": survivors,
    "REAPER_STATE": reaper,
}.items():
    harness = harness.replace(key, text)
with tempfile.TemporaryDirectory(prefix="breenix-process-group-") as tmp:
    test = Path(tmp) / "tests.rs"
    test.write_text(harness)
    binary = Path(tmp) / "tests"
    subprocess.run(["rustc", "--edition=2021", "--test", "-Dwarnings", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    subprocess.run([str(binary), "--test-threads=1"], check=True)
