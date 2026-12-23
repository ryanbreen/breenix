//! The production capget and capset (`kernel/src/syscall/capability.rs`) over
//! a process table of explicit rows, for the numbers their `pid` can hold.
use crate::capability::{Data, Header, Sets, VERSION_3};
use crate::capability_calls::{sys_capget, sys_capset};
use crate::errno::{EPERM, ESRCH};
use crate::SyscallResult;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ProcessId(u64);
impl ProcessId {
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

pub struct Cred {
    pub uid: u32,
    pub euid: u32,
    pub suid: u32,
    pub no_new_privs: bool,
}
impl Cred {
    pub fn privileged(&self) -> bool {
        self.euid == 0
    }
}

/// One thread's row: its number in the table, its process's ID, and its thread ID.
pub struct Process {
    id: ProcessId,
    group: u64,
    tid: u64,
    pub cred: Cred,
}
impl Process {
    pub fn is_non_leader_thread(&self) -> bool {
        self.group != self.id.0
    }
}

pub struct ProcessManager(Vec<Process>);
impl ProcessManager {
    pub fn get_process(&self, pid: ProcessId) -> Option<&Process> {
        self.0.iter().find(|row| row.id == pid)
    }
    pub fn get_process_mut(&mut self, pid: ProcessId) -> Option<&mut Process> {
        self.0.iter_mut().find(|row| row.id == pid)
    }
    pub fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Process)> {
        self.0.iter().find(|row| row.tid == tid).map(|row| (row.id, row))
    }
}

static TABLE: Mutex<Option<ProcessManager>> = Mutex::new(None);
static CALLER: AtomicU64 = AtomicU64::new(0);

pub fn manager() -> MutexGuard<'static, Option<ProcessManager>> {
    TABLE.lock().unwrap()
}

pub fn current_thread_id() -> Option<u64> {
    Some(CALLER.load(Ordering::Relaxed))
}

const ROOT: u32 = 0;
const USER: u32 = 1000;

/// capget on `pid` by thread `caller`.
fn capget(caller: u64, pid: i32) -> Result<Sets, u64> {
    CALLER.store(caller, Ordering::Relaxed);
    let header = Header { version: VERSION_3, pid };
    let mut data = [Data::default(); 2];
    match sys_capget(&header as *const Header as u64, data.as_mut_ptr() as u64) {
        SyscallResult::Ok(_) => Ok(crate::capability::from_data(&data)),
        SyscallResult::Err(errno) => Err(errno),
    }
}

/// capset of `sets` on `pid` by thread `caller`.
fn capset(caller: u64, pid: i32, sets: Sets) -> Result<(), u64> {
    CALLER.store(caller, Ordering::Relaxed);
    let header = Header { version: VERSION_3, pid };
    match sys_capset(&header as *const Header as u64, sets.to_data().as_ptr() as u64) {
        SyscallResult::Ok(_) => Ok(()),
        SyscallResult::Err(errno) => Err(errno),
    }
}

/// K50: a process ID names its process for each caller, also for one whose
/// own thread ID is the same number; a thread ID works where no process has
/// the number.
#[test]
fn k50_a_process_id_names_its_process_whatever_the_callers_thread_id() {
    let row = |id, group, tid, user| Process {
        id: ProcessId(id),
        group,
        tid,
        cred: Cred { uid: user, euid: user, suid: user, no_new_privs: false },
    };
    *manager() = Some(ProcessManager(vec![
        // A root process whose thread ID is its child's process ID, and that child.
        row(41, 41, 42, ROOT),
        row(42, 42, 60, USER),
        // A user's second thread: 43 is only its row's number, and no process ID.
        // It is also a root process's thread ID.
        row(43, 42, 61, USER),
        row(44, 44, 43, ROOT),
    ]));
    let (root, user) = (Sets::of([ROOT; 3]), Sets::of([USER; 3]));
    for caller in [42, 60, 61, 43] {
        for (pid, want) in [(41, root), (42, user), (43, root), (44, root), (60, user), (61, user)] {
            assert_eq!(capget(caller, pid), Ok(want), "thread {caller} asking about {pid}");
        }
        assert_eq!(capget(caller, 99), Err(ESRCH as u64));
    }
    for (caller, own) in [(42, root), (60, user), (61, user), (43, root)] {
        assert_eq!(capget(caller, 0), Ok(own), "thread {caller} asking about itself");
    }

    // capset's `pid` means the same, and any but the caller is EPERM.
    assert_eq!(capset(42, 0, root), Ok(()));
    assert_eq!(capset(42, 41, root), Ok(()));
    assert_eq!(capset(42, 42, root), Err(EPERM as u64));
    assert_eq!(capset(43, 43, root), Ok(()));
    assert_eq!(capset(60, 60, user), Ok(()));
    assert_eq!(capset(61, 42, user), Err(EPERM as u64));
    for pid in [-1, 99] {
        assert_eq!(capset(42, pid, root), Err(EPERM as u64), "{pid}");
    }
}
