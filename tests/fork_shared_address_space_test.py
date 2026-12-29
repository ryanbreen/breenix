"""Drive fork preparation (`begin_fork`) with modeled process rows.

E2.8 moved the address space into a shared `AddressSpace` that each CLONE_VM
row holds; its row count, not an owner-row hand-off, keeps the space alive
(`tools/pagetable-host-tests`). This fixture keeps driving `begin_fork`
itself: a worker forks through its own reference to the shared space, with
its own thread and process state, and E1-13's fallible copies refuse the fork
before anything is claimed.
"""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def method(source, first, following):
    start = source.index(f"fn {first}(")
    end = source.index(f"\n    }}", start) + len("\n    }")
    assert end < source.index(f"fn {following}(", end)
    return source[start:end]


HARNESS = r'''
extern crate alloc;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ProcessId(u64);
impl ProcessId {
    fn as_u64(self) -> u64 { self.0 }
}

#[derive(Default)]
struct Process {
    main_thread: Option<Thread>,
    address_space: Option<Arc<memory::address_space::AddressSpace>>,
    name: String,
    entry_point: u64,
    exe: Option<String>,
    cmdline: Option<String>,
    cmdline_area: u64,
    parent: Option<ProcessId>,
    pgid: u64,
    cwd: Cwd,
    namespaces: Namespaces,
    fd_table: Fds,
    clear_child_tid: Option<u64>,
    exit_reclaim_room: Option<task::process_task::ReclaimRoom>,
    exit_signal: u8,
    vfork: Option<u64>,
}
impl Process {
    // The production constructor is fallible (E1-13); the stand-in is not.
    fn try_fork_child(_: ProcessId, name: String, entry_point: u64, _: &Self, fd_table: Fds) -> Result<Self, ()> {
        Ok(Self { name, entry_point, fd_table, ..Self::default() })
    }
}
/// The number of the process's mount namespace.
#[derive(Default)]
struct Namespaces(u64);
impl Namespaces {
    fn ipc(&self) {}
    fn enter(&mut self, fresh: &u64, _: &Cwd) { self.0 = *fresh; }
}
#[derive(Default)]
struct Cwd(u64);
impl Cwd {
    fn share(&self) -> Self { Self(self.0) }
    fn try_copy(&self) -> Result<Self, ()> { Ok(Self(self.0)) }
}
#[derive(Default)]
struct Fds(u64);
impl Fds {
    fn share(&self) -> Self { Self(self.0) }
    fn try_empty() -> Result<Self, i32> { Ok(Self::default()) }
}

// The stand-in thread is its name. Production copies it fallibly (E1-13);
// a thread named "refused" models a refused copy.
#[derive(Debug, PartialEq)]
struct Thread(String);
impl Thread {
    fn try_clone(&self) -> Result<Self, ()> {
        if self.0 == "refused" { Err(()) } else { Ok(Thread(self.0.clone())) }
    }
}

struct ProcessPageTable(u64);
impl ProcessPageTable {
    fn address_space(&self) -> u64 { self.0 }
}
struct ProcessManager { processes: BTreeMap<ProcessId, Process>, allocated: u64 }
trait LiveRow {
    fn live_row(&self, pid: &ProcessId) -> Option<&Process>;
}
impl LiveRow for BTreeMap<ProcessId, Process> {
    fn live_row(&self, pid: &ProcessId) -> Option<&Process> { self.get(pid) }
}

struct SharedUndo(Option<((), ProcessId)>);
// The fields end_fork_copy and the copy read, which this fixture does not
// compile, are checked through the value begin_fork returns.
#[allow(dead_code)]
struct ForkCopy {
    parent_pid: ProcessId, child_pid: ProcessId, parent_thread: Thread,
    child_process: Process,
    child_mapping: Option<memory::address_space::Mapping>, child_stack: (u64, u64),
    child_page_table: Box<ProcessPageTable>,
    parent_space: Arc<memory::address_space::AddressSpace>,
    claim: memory::fork_copy::CopyClaim, undo: SharedUndo,
    asked: Asked,
}
#[allow(dead_code)]
struct Asked { child_set_tid: Option<u64>, clear_handlers: bool, beside: bool, event: Option<u32>, pidfd: Option<u64> }
mod memory {
    pub mod process_memory { pub type UnpublishedPageTable = Box<crate::ProcessPageTable>; }
    pub mod address_space {
        pub struct Mapping;
        pub struct AddressSpace(pub u64);
        impl AddressSpace {
            pub fn root(&self) -> u64 { self.0 }
        }
    }
    // Compile the real claim module. This fixture drives its fork path.
    #[allow(dead_code)]
    #[path = FORK_COPY_PATH]
    pub(crate) mod fork_copy;
}
mod task { pub mod scheduler {
    pub const MAX_CPUS: usize = 1;
    pub fn current_cpu() -> usize { 0 }
}
    // The room on the reclaim queue a fork's child row carries (E1-13c).
    pub mod process_task { pub struct ReclaimRoom; }
}
mod syscall {
    pub mod clone {
        #[derive(Default)]
        pub struct ForkClone {
            pub share_fs: bool, pub share_files: bool,
            pub share_undo: bool, pub child_clear_tid: Option<u64>,
            pub child_set_tid: Option<u64>,
            pub namespaces: Option<u64>,
            pub number: Option<crate::ProcessId>,
            pub exit_signal: u8, pub vfork: Option<u64>,
            pub clear_handlers: bool, pub beside: bool, pub event: Option<u32>, pub pidfd: Option<u64>,
        }
    }
    pub mod exec {
        pub fn copy_string(name: &str) -> Result<String, ()> { Ok(name.to_owned()) }
    }
}
mod ipc {
    pub mod fd { pub(crate) type FdTable = crate::Fds; }
    pub mod sysv {
        pub fn share_undo(_: &(), _: crate::ProcessId, _: crate::ProcessId) -> Result<(), ()> { Ok(()) }
    }
}
mod tty { pub mod ctty {
    pub fn inherit(_: &mut crate::Process, _: &crate::Process) {}
} }
mod tracing { pub mod providers { pub mod process {
    pub fn trace_fork_entry(_: u32) {}
} } }

fn shared(root: u64) -> Arc<memory::address_space::AddressSpace> {
    Arc::new(memory::address_space::AddressSpace(root))
}

#[test]
fn worker_forks_through_its_shared_address_space_with_its_own_context() {
    let root = 0x1000;
    let owner = ProcessId(11);
    let worker = ProcessId(12);
    let space = shared(root);
    let mut manager = ProcessManager { allocated: 0, processes: BTreeMap::from([
        (owner, Process {
            main_thread: Some(Thread("owner context".to_owned())),
            address_space: Some(space.clone()),
            ..Process::default()
        }),
        (worker, Process {
            main_thread: Some(Thread("worker context".to_owned())),
            address_space: Some(space.clone()),
            cwd: Cwd(6),
            fd_table: Fds(7),
            name: "worker".to_owned(),
            ..Process::default()
        }),
    ]) };
    let flags = syscall::clone::ForkClone {
        share_files: true, child_set_tid: Some(0x7000), namespaces: Some(3), exit_signal: 10, vfork: Some(5), ..Default::default()
    };
    let room = Some(task::process_task::ReclaimRoom);
    let fork = manager.begin_fork(worker, Box::new(ProcessPageTable(0x2000)), &flags, room)
        .expect("fork must reach the worker's shared address space");
    assert!(fork.child_process.exit_reclaim_room.is_some(), "the child row lost its reclaim room");
    assert_eq!(fork.parent_pid, worker);
    assert_eq!(fork.parent_thread, Thread("worker context".to_owned()));
    assert_eq!(fork.child_process.parent, Some(worker));
    assert_eq!(fork.child_process.name, "worker");
    assert_eq!(fork.child_process.cwd.0, 6);
    assert_eq!(fork.child_process.namespaces.0, 3);
    assert_eq!(fork.child_process.fd_table.0, 7);
    assert!(Arc::ptr_eq(&fork.parent_space, &space));
    assert!(fork.child_mapping.is_none());
    assert_eq!(fork.asked.child_set_tid, Some(0x7000));
    assert_eq!((fork.child_process.exit_signal, fork.child_process.vfork), (10, Some(5)));
    assert!(memory::fork_copy::claimed(root));
    assert!(memory::fork_copy::forming(fork.child_page_table.0));
    assert_eq!(fork.child_pid, ProcessId(20));
    assert!(fork.undo.0.is_none());
    drop(fork.claim);
    assert!(!memory::fork_copy::claimed(root));
}

#[test]
fn single_owner_forks_its_own_address_space() {
    let root = 0x1000;
    let owner = ProcessId(11);
    let space = shared(root);
    let mut manager = ProcessManager { allocated: 0, processes: BTreeMap::from([
        (owner, Process {
            main_thread: Some(Thread("owner context".to_owned())),
            address_space: Some(space.clone()),
            cwd: Cwd(3),
            fd_table: Fds(4),
            ..Process::default()
        }),
    ]) };
    // clone3's set_tid: the number is the caller's choice.
    let flags = syscall::clone::ForkClone { number: Some(ProcessId(77)), ..Default::default() };
    let fork = manager.begin_fork(owner, Box::new(ProcessPageTable(0x2000)), &flags, None)
        .expect("a single owner can fork");
    assert_eq!((fork.child_pid, manager.allocated), (ProcessId(77), 0));
    assert_eq!(fork.parent_pid, owner);
    assert_eq!(fork.parent_thread, Thread("owner context".to_owned()));
    assert_eq!(fork.child_process.parent, Some(owner));
    assert_eq!(fork.child_process.cwd.0, 3);
    // Without CLONE_FILES the child starts with its own empty table.
    assert_eq!(fork.child_process.fd_table.0, 0);
    assert!(Arc::ptr_eq(&fork.parent_space, &space));
    assert_eq!(fork.asked.child_set_tid, None);
    assert!(memory::fork_copy::claimed(root));
}

#[test]
fn a_row_without_an_address_space_is_refused_before_a_claim() {
    let child_root = 0x2000;
    let worker = ProcessId(12);
    let mut manager = ProcessManager { allocated: 0, processes: BTreeMap::from([
        (worker, Process {
            main_thread: Some(Thread("worker context".to_owned())),
            ..Process::default()
        }),
    ]) };
    let result = manager.begin_fork(
        worker, Box::new(ProcessPageTable(child_root)), &Default::default(), None,
    );
    assert_eq!(result.err(), Some("Parent process has no page table"));
    assert_eq!(manager.allocated, 0);
    assert!(!memory::fork_copy::forming(child_root));
}

#[test]
fn a_refused_thread_copy_fails_the_fork_before_a_pid_or_claim() {
    let root = 0x1000;
    let child_root = 0x2000;
    let worker = ProcessId(12);
    let mut manager = ProcessManager { allocated: 0, processes: BTreeMap::from([
        (worker, Process {
            main_thread: Some(Thread("refused".to_owned())),
            address_space: Some(shared(root)),
            ..Process::default()
        }),
    ]) };
    let result = manager.begin_fork(
        worker, Box::new(ProcessPageTable(child_root)), &Default::default(), None,
    );
    assert_eq!(result.err(), Some("fork allocation failed"));
    assert_eq!(manager.allocated, 0);
    assert!(!memory::fork_copy::claimed(root));
    assert!(!memory::fork_copy::forming(child_root));
}
'''


class SharedAddressSpaceFork(unittest.TestCase):
    def test_begin_fork(self):
        source = (ROOT / "kernel/src/process/manager.rs").read_text()
        begin_fork = method(source, "begin_fork", "end_fork_copy")
        fork_copy = ROOT / "kernel/src/memory/fork_copy.rs"
        with tempfile.TemporaryDirectory(prefix="breenix-fork-host-") as temp:
            path = Path(temp) / "fork.rs"
            path.write_text(HARNESS.replace("FORK_COPY_PATH", json.dumps(str(fork_copy))) + f"""
impl ProcessManager {{
    fn allocate_ordinary_pid(&mut self) -> ProcessId {{ self.allocated += 1; ProcessId(20) }}
    {begin_fork}
}}
""")
            binary = path.with_suffix("")
            subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "--test", path, "-o", binary],
                           cwd=ROOT, check=True, timeout=30)
            # Serialize the tests because the scheduler stub returns CPU 0.
            subprocess.run([binary, "--test-threads=1"], check=True, timeout=10)


if __name__ == "__main__":
    unittest.main()
