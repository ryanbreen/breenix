//! The syscall implementation with a small process table, one row per thread.
#![feature(allocator_api)]
extern crate alloc;
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
#[path = "../../../kernel/src/syscall/ioprio.rs"]
mod ioprio;
use crate::fs::attrs::Kuid;
use ioprio::{sys_ioprio_get as get, sys_ioprio_set as set};
use process::*;
#[derive(Debug, PartialEq)]
pub enum SyscallResult {
    Ok(u64),
    Err(u64),
}
mod task {
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> {
            Some(41)
        }
    }
}
#[allow(dead_code)]
#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[path = "../../test-support/namespaces.rs"]
mod namespaces;
mod fs {
    pub use crate::attrs;
}
mod irq_safe_mutex {
    pub type IrqSafeMutex<T> = spin::Mutex<T>;
}
mod syscall {
    pub use crate::errno;
}
mod process {
    pub use crate::capability;
    pub use crate::namespaces::{pid_ns, user_ns};
    use crate::attrs::Kuid;
    pub const RESERVED_INIT_PID: u64 = 1;
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct ProcessId(pub u64);
    impl ProcessId {
        pub const fn new(id: u64) -> Self {
            Self(id)
        }
        pub const fn as_u64(self) -> u64 {
            self.0
        }
    }
    pub struct Credentials {
        pub uid: Kuid,
        pub euid: Kuid,
        pub user_ns: user_ns::UserNs,
    }
    impl Credentials {
        /// User 0 of this fixture has each capability.
        pub fn has(&self, _capability: u32, _over: user_ns::Over<'_>) -> bool {
            self.euid == Kuid::ROOT
        }
    }
    pub struct Process {
        pub id: ProcessId,
        pub tid: u64,
        pub cred: Credentials,
        pub pid_ns: pid_ns::PidNs,
        pub pgid: ProcessId,
        pub nice: i8,
        pub ioprio: u16,
        pub zombie: bool,
    }
    impl Process {
        pub fn is_terminated(&self) -> bool {
            self.zombie
        }
        pub fn is_unpublished(&self) -> bool {
            false
        }
    }
    pub struct ProcessManager(pub Vec<Process>);
    impl ProcessManager {
        pub fn iter_processes(&self) -> impl Iterator<Item = (ProcessId, &Process)> {
            self.0.iter().map(|p| (p.id, p))
        }
        pub fn iter_processes_mut(&mut self) -> impl Iterator<Item = (ProcessId, &mut Process)> {
            self.0.iter_mut().map(|p| (p.id, p))
        }
        pub fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Process)> {
            self.iter_processes().find(|(_, p)| p.tid == tid)
        }
    }
    static TABLE: spin::Mutex<Option<ProcessManager>> = spin::Mutex::new(None);
    pub fn manager() -> spin::MutexGuard<'static, Option<ProcessManager>> {
        TABLE.lock()
    }
}

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn fixture() -> std::sync::MutexGuard<'static, ()> {
    let lock = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // tools/bcapture/ioprio.txt, selectors and raw values from the probe.
    let row = |id, uid, euid| Process {
        id: ProcessId(id),
        tid: id + 40,
        cred: Credentials { uid: attrs::Kuid::stored(uid), euid: attrs::Kuid::stored(euid), user_ns: Default::default() },
        pid_ns: Default::default(),
        pgid: ProcessId(11),
        nice: 0,
        ioprio: 0,
        zombie: false,
    };
    *manager() = Some(ProcessManager(vec![
        row(1, 10, 20),
        row(2, 20, 30),
        row(3, 30, 20),
    ]));
    lock
}

#[test]
fn selectors_ownership_and_priority() {
    use SyscallResult::{Err, Ok};
    let _guard = fixture();
    assert_eq!(get(1, 0), Ok(0));
    assert_eq!(get(2, 0), Ok(16388));
    assert_eq!(set(1, 0, 16390), Ok(0));
    assert_eq!(set(1, 2, 16385), Ok(0));
    assert_eq!(get(1, 2), Ok(16385));
    assert_eq!(get(2, 11), Ok(16385));
    assert_eq!(get(3, 20), Ok(16385));
    assert_eq!(set(1, 3, 16387), Err(errno::EPERM as u64));
    assert_eq!(set(2, 0, 16387), Err(errno::EPERM as u64));
    assert_eq!(get(1, 1), Ok(16390));
    assert_eq!(get(1, 3), Ok(0));
    assert_eq!(set(1, 0, 8192), Err(errno::EPERM as u64));
    // PR #3881's black-box probe: ionice -c 3 sends 24583 (idle, data 7).
    for value in [24583, 24577, 24584] {
        assert_eq!(set(1, 0, value), Ok(0));
        assert_eq!(get(1, 0), Ok(value));
    }
    for value in [1, 32768] {
        assert_eq!(set(1, 0, value), Err(errno::EINVAL as u64));
    }
    // No bit above the value's 16 counts (Linux 6.12).
    assert_eq!((set(1, 0, 65536), get(1, 0)), (Ok(0), Ok(0)));
    assert_eq!(get(4, 0), Err(errno::EINVAL as u64));
    assert_eq!(set(1, 99, 0), Err(errno::ESRCH as u64));
    assert_eq!(get(3, 99), Err(errno::ESRCH as u64));
    manager().as_mut().unwrap().0[0].cred.euid = Kuid::stored(0);
    assert_eq!(set(2, 11, 24576), Ok(0));
    assert_eq!(get(1, 3), Ok(24576));
    assert_eq!(set(3, 30, 8199), Ok(0));
    assert_eq!(get(2, 0), Ok(8199));
    assert_eq!(set(1, 3, 0), Ok(0));
    assert_eq!(get(2, 0), Ok(16388));
}

// tools/bcapture/ioprio.txt, follow-up probe (no capabilities).
#[test]
fn raw_class_data() {
    use SyscallResult::{Err, Ok};
    let _guard = fixture();
    for raw in [16392, 16400, 16401, 24575] {
        assert_eq!(set(1, 0, raw), Ok(0));
        assert_eq!(get(1, 0), Ok(raw));
    }
    assert_eq!(set(1, 0, 8200), Err(errno::EPERM as u64));
}

/// A value without a class can have other data. As on Linux 6.12, a question for a
/// group or a user then has the priority that the nice value gives, and one for the
/// thread has the value as it is.
#[test]
fn a_value_without_a_class_ranks_by_the_nice_value() {
    use SyscallResult::Ok;
    let _guard = fixture();
    for (nice, effective) in [(0, 16388), (7, 16389), (19, 16391)] {
        for raw in [0, 8, 16, 8184] {
            manager().as_mut().unwrap().0[0].nice = nice;
            assert_eq!(set(1, 0, raw), Ok(0));
            assert_eq!((get(1, 0), get(3, 10)), (Ok(raw), Ok(effective)), "nice {nice}, value {raw}");
        }
    }
    // The best of its group is another's.
    assert_eq!(get(2, 0), Ok(16388));
}

#[test]
fn realtime_permission_precedes_lookup() {
    let _guard = fixture();
    assert_eq!(set(1, 99, 8192), SyscallResult::Err(errno::EPERM as u64));
}

/// Each thread here has another scheduler ID than its row's number, as after an
/// exec that gave it its process's number: programs reach it by the number only.
#[test]
fn a_scheduler_id_names_nothing() {
    use SyscallResult::{Err, Ok};
    let _guard = fixture();
    // 41 is the caller's own scheduler ID.
    for id in [41, 42, 43] {
        assert_eq!((set(1, id, 16391), get(1, id)), (Err(errno::ESRCH as u64), Err(errno::ESRCH as u64)));
    }
    // It can be the number of another thread.
    manager().as_mut().unwrap().0[1].id = ProcessId(41);
    assert_eq!(set(1, 41, 16391), Ok(0));
    assert_eq!((get(1, 0), get(1, 41)), (Ok(0), Ok(16391)));
}

#[test]
fn zombie_has_no_live_priority() {
    use SyscallResult::Ok;
    let _guard = fixture();
    assert_eq!(set(1, 2, 16385), Ok(0));
    manager().as_mut().unwrap().0[1].zombie = true;
    assert_eq!(get(1, 2), Ok(0));
    assert_eq!(set(1, 2, 16390), Ok(0));
    assert_eq!(get(1, 2), Ok(0));
}
