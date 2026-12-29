//! The production capget and capset (`kernel/src/syscall/capability.rs`) over
//! a process table of explicit rows, for the numbers their `pid` can hold.
use crate::capability::{Capabilities, Data, Header, Sets, VERSION_3};
use crate::capability_calls::{sys_capget, sys_capset};
use crate::errno::{EPERM, ESRCH};
use crate::SyscallResult;
use std::cell::Cell;
use std::sync::{Mutex, MutexGuard};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ProcessId(u64);
impl ProcessId {
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

pub struct Cred {
    pub capabilities: Capabilities,
    pub no_new_privs: bool,
}

/// One thread's row: its number, and the scheduler's ID of the thread.
pub struct Process {
    id: ProcessId,
    tid: u64,
    pub cred: Cred,
}
impl Process {
    /// capset changes what the thread publishes.
    pub fn publish_identity(&self) {
        PUBLISHED.set(self.cred.capabilities.effective());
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
thread_local! {
    static CALLER: Cell<u64> = const { Cell::new(0) };
    static PUBLISHED: Cell<u64> = const { Cell::new(0) };
}

pub fn manager() -> MutexGuard<'static, Option<ProcessManager>> {
    TABLE.lock().unwrap()
}

pub fn current_thread_id() -> Option<u64> {
    Some(CALLER.get())
}

/// The numbers are the first PID namespace's: a row's own.
pub struct Numbers;
impl Numbers {
    pub fn process(&self, number: u64) -> ProcessId {
        ProcessId(number)
    }
}

pub fn current_pid_ns() -> Numbers {
    Numbers
}

const ROOT: u32 = 0;
const USER: u32 = 1000;

/// capget on `pid` by thread `caller`.
fn capget(caller: u64, pid: i32) -> Result<Sets, u64> {
    CALLER.set(caller);
    let header = Header { version: VERSION_3, pid };
    let mut data = [Data::default(); 2];
    match sys_capget(&header as *const Header as u64, data.as_mut_ptr() as u64) {
        SyscallResult::Ok(_) => Ok(crate::capability::from_data(&data)),
        SyscallResult::Err(errno) => Err(errno),
    }
}

/// capset of `sets` on `pid` by thread `caller`.
fn capset(caller: u64, pid: i32, sets: Sets) -> Result<(), u64> {
    CALLER.set(caller);
    let header = Header { version: VERSION_3, pid };
    match sys_capset(&header as *const Header as u64, sets.to_data().as_ptr() as u64) {
        SyscallResult::Ok(_) => Ok(()),
        SyscallResult::Err(errno) => Err(errno),
    }
}

/// What a process of user `id` holds, as root's child that changed its IDs.
fn of(id: u32) -> Capabilities {
    Capabilities::ROOT.after_ids([true; 3], [id == ROOT; 3])
}

/// A table after an exec by the second thread of process 42, number 43, which
/// gave it the process's number. A test holds the guard while it uses the
/// table, which capset changes.
#[must_use]
fn after_exec() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let one = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let row = |id, tid, user| Process {
        id: ProcessId(id),
        tid,
        cred: Cred { capabilities: of(user), no_new_privs: false },
    };
    *manager() = Some(ProcessManager(vec![
        row(41, 41, ROOT),
        row(42, 43, USER),
        row(44, 44, ROOT),
    ]));
    one
}

/// K50: a row's number names its thread for each caller. The number that a
/// thread had before its exec, which the scheduler still has for it, names none.
#[test]
fn k50_capget_finds_a_thread_by_its_rows_number_only() {
    let _table = after_exec();
    let (root, user) = (of(ROOT).sets(), of(USER).sets());
    for (caller, own) in [(41, root), (43, user), (44, root)] {
        for (pid, want) in [(0, own), (41, root), (42, user), (44, root)] {
            assert_eq!(capget(caller, pid), Ok(want), "thread {caller} asking about {pid}");
        }
        for gone in [43, 99] {
            assert_eq!(capget(caller, gone), Err(ESRCH as u64), "thread {caller} asking about {gone}");
        }
    }
}

/// K50: capset acts on the caller alone, which 0 and its own number name.
/// Another target is EPERM.
#[test]
fn k50_capset_takes_the_callers_own_number_only() {
    let _table = after_exec();
    let (root, user) = (of(ROOT).sets(), of(USER).sets());
    for (caller, number, own) in [(41, 41, root), (43, 42, user), (44, 44, root)] {
        for pid in [0, number] {
            assert_eq!(capset(caller, pid, own), Ok(()), "thread {caller} naming itself as {pid}");
        }
    }
    // The caller's own sets change, and the thread publishes them.
    let one = Sets { effective: 1 << 5, permitted: 1 << 5, inheritable: 0 };
    assert_eq!(capset(41, 41, one), Ok(()));
    assert_eq!((capget(41, 41), capget(41, 42), PUBLISHED.get()), (Ok(one), Ok(user), 1 << 5));
    assert_eq!(capset(41, 0, root), Err(EPERM as u64), "what is gone stays gone");
    for (caller, pid, own) in [(43, 43, user), (43, 41, user), (44, 41, root), (44, -1, root), (44, 99, root)] {
        assert_eq!(capset(caller, pid, own), Err(EPERM as u64), "thread {caller} naming {pid}");
    }
}
