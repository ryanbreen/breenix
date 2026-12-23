// The syscall and queue admission are compiled from their production bodies.
// Only scheduler/process access and the unused descriptor I/O methods are stubbed.
use crate::allocation::with_budget;
use crate::fs::permissions::Credentials;
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::IpcFile;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::mq_store::{self as store, Channel, MqAttr, NameTable, Usage};
use crate::process::{self, Dirs, Ids, Manager, Process};
use crate::syscall::errno::{EACCES, EEXIST, EINVAL, ENOENT, ENOMEM, EPERM, ESRCH};
use crate::task::waitqueue::WaitQueueHead;
use std::sync::{
    atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering},
    Arc,
};

/// The initial IPC namespace's names.
pub struct Ipc;

impl Ipc {
    pub fn queues(&self) -> &'static IrqSafeMutex<admission::QueueNames> {
        &admission::MQ_NAMES
    }
}

pub fn initial() -> Ipc {
    Ipc
}

#[derive(Debug)]
pub struct MqNotify;

fn realtime_ns() -> i64 {
    0
}

// Queue I/O is outside this fixture's admission path.
#[allow(dead_code)]
mod admission {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/mq_admission.rs"));

    impl IpcFile for MqFile {
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) {}
        fn read(&self, _: u64, _: usize) -> Result<u64, u64> {
            unreachable!()
        }
        fn write(&self, _: &[u8], _: bool) -> Result<u64, u64> {
            unreachable!()
        }
    }

    /// MQ_NAMES and MQ_USAGE are shared by the tests of this module.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn caller_process() -> Process {
        Process {
            cred: Ids {
                uid: 42,
                gid: 42,
                euid: 0,
                egid: 0,
                groups: Arc::new(Vec::new()),
            },
            cwd: Dirs { umask: 0 },
            limits: process::limits::Limits,
            fd_table: crate::fd::FdTable::empty(),
            namespaces: process::Namespaces,
        }
    }

    // The /dev/mqueue listing, compiled from its production body.
    mod directory {
        use super::*;
        use crate::devfs_entries::MQUEUE_DIRECTORY_INO;
        use crate::ipc::object::DirentBatch;
        use crate::syscall::fs::Stat;

        fn fill_directory(_: &mut Stat) {}

        include!(concat!(env!("OUT_DIR"), "/mq_directory.rs"));

        /// getdents(2) lists no ENOMEM, so listing /dev/mqueue must not
        /// allocate: with a budget of 0 allocations it still returns the 3
        /// records `.`, `..` and the one queue, then 0 at the end.
        #[test]
        fn listing_the_queues_allocates_nothing() {
            let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            *MQ_NAMES.lock() = NameTable::new();
            *MQ_USAGE.lock() = Usage::new();
            process::MANAGER.set(Some(Manager(caller_process())));
            let name = b"listed-without-memory";
            calls::open_descriptor(name, O_CREAT | O_EXCL | O_RDWR, 0o600, None, O_RDWR).unwrap();
            let dir = MqDirectory { position: AtomicU64::new(0) };
            let mut bytes = [0u8; 4096];
            let listed = with_budget(0, || dir.getdents(bytes.as_mut_ptr() as u64, bytes.len()));
            let n = listed.expect("getdents with no memory") as usize;
            let records = &bytes[..n];
            let has = |name: &[u8]| records.windows(name.len()).any(|w| w == name);
            assert!(has(b".\0") && has(b"..\0") && has(b"listed-without-memory\0"), "{records:?}");
            let end = with_budget(0, || dir.getdents(bytes.as_mut_ptr() as u64, bytes.len()));
            assert_eq!(end, Ok(0));
            unlink(name, &Credentials::current(false).unwrap()).unwrap();
            process::MANAGER.set(None);
        }
    }

    #[test]
    fn failed_mq_open_never_links_a_queue_or_consumes_a_descriptor() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let name = b"alloc-sweep";
        let mut failures = 0;
        let mut violations = Vec::new();
        for n in 0..16 {
            *MQ_NAMES.lock() = NameTable::new();
            *MQ_USAGE.lock() = Usage::new();
            process::MANAGER.set(Some(Manager(caller_process())));
            let opened = with_budget(n, || {
                calls::open_descriptor(name, O_CREAT | O_EXCL | O_RDWR, 0o600, None, O_RDWR)
            });
            match opened {
                Err(error) => {
                    if MQ_NAMES.lock().get(name).is_some() {
                        violations.push((n, "left a linked name", error));
                        unlink(name, &Credentials::current(false).unwrap()).unwrap();
                    }
                    assert_eq!(MQ_USAGE.lock().queues(), 0);
                    assert_eq!(MQ_USAGE.lock().charged(42), 0);
                    process::with_process_manager(|m| {
                        assert_eq!(m.0.fd_table.open_fd_count(), 0);
                        let fd = m.0.fd_table.try_reserve_slot().unwrap();
                        assert_eq!(fd, 0);
                        m.0.fd_table.release_reserved(fd);
                    })
                    .unwrap();
                    if error != ENOMEM as u64 {
                        violations.push((n, "wrong errno", error));
                    }
                    failures += 1;
                }
                Ok(fd) => {
                    assert_eq!(fd, 0);
                    assert!(MQ_NAMES.lock().get(name).is_some());
                    unlink(name, &Credentials::current(false).unwrap()).unwrap();
                    process::MANAGER.set(None);
                    assert_eq!(MQ_USAGE.lock().queues(), 0);
                    break;
                }
            }
        }
        assert!(violations.is_empty(), "{violations:?}");
        assert!(
            (5..16).contains(&failures),
            "failed allocations before success: {failures}"
        );
    }
}
