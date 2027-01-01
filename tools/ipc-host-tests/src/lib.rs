//! Host execution of production IPC logic with scheduler/user-copy shims.
#![cfg(test)]
#![feature(allocator_api)]
extern crate alloc;
use attrs::{Kgid, Kuid};

#[path = "../../test-support/masked.rs"]
mod masked;

pub mod console {
    pub mod vt {
        // Console contract 1.1.
        pub const VT_COUNT: usize = 8;
    }
}

#[test]
fn spare_counts_the_description_until_the_last_io_or_rights_reference() {
    use fd::{FdKind, FileDescriptor, vt_open_mask};
    use fs::devfs::DeviceType;
    let open = || FileDescriptor::try_opened(FdKind::Device(DeviceType::Vt(7)), 2).unwrap();
    let busy = || vt_open_mask() & (1 << 7) != 0;
    for rights_last in [false, true] {
        let entry = open();
        let other = open();
        let read = entry.open_description();
        let rights = FileDescriptor::try_counted_copies([Ok(&entry)].into_iter()).unwrap();
        drop(entry);
        drop(other);
        assert!(busy());
        if rights_last {
            drop(read);
            assert!(busy());
            drop(rights);
        } else {
            drop(rights);
            assert!(busy());
            drop(read);
        }
        assert!(!busy());
    }
}

#[test]
fn virtual_directory_survives_descriptor_snapshot() {
    use fd::{FdKind, FileDescriptor};
    let proc = FdKind::ProcfsDirectory {
        path: "/proc/1".into(), inode: 10, owner: (Kuid::stored(1), Kgid::stored(2)),
    };
    for (kind, path) in [
        (proc, "/proc/1"),
        (FdKind::DevfsDirectory, "/dev"),
        (FdKind::DevptsDirectory, "/dev/pts"),
    ] {
        let entry = FileDescriptor::try_opened(kind, 0).unwrap();
        let copy = entry.try_snapshot().unwrap();
        assert_eq!(copy.kind.virtual_directory(), Some(path));
        // Its position is the description's, so a copy is where the original is.
        assert!(std::sync::Arc::ptr_eq(&copy.open_description(), &entry.open_description()));
    }
}

#[test]
fn path_descriptor_has_no_data_access() {
    let entry = fd::FileDescriptor::try_opened(
        fd::FdKind::DevfsDirectory, 0x200000 | fd_flags::O_CLOEXEC,
    ).unwrap();
    assert!(!entry.readable() && !entry.writable());
    assert_eq!(entry.status_flags(), 0x200000);
    assert_eq!(entry.flags, fd_flags::FD_CLOEXEC);
}

mod path_io {
    use crate::fd::{FdKind, FdTable, FileDescriptor};
    use crate::{fd_flags, syscall_errno};
    const EBADF: u64 = syscall_errno::EBADF as u64;
    include!(concat!(env!("OUT_DIR"), "/fd_state.rs"));

    #[test]
    fn path_descriptor_ioctl_and_poll() {
        let mut table = FdTable::new();
        let path = FileDescriptor::try_opened(
            FdKind::DevfsDirectory, fd_flags::O_PATH,
        ).unwrap();
        let fd = table.alloc_with_entry(path).unwrap();
        assert!(table.get(fd).is_some());
        assert!(fd_state(&table, 0).is_ok());
        assert_eq!(fd_state(&table, fd as u64).err(), Some(EBADF));
        // One look says what the descriptor is and whether it can read (TIOCSCTTY).
        for (flags, readable) in [(0, true), (1, false), (2, true)] {
            let entry = FileDescriptor::try_opened(FdKind::DevfsDirectory, flags).unwrap();
            let fd = table.alloc_with_entry(entry).unwrap();
            assert!(matches!(fd_state(&table, fd as u64), Ok((FdKind::DevfsDirectory, false, read)) if read == readable));
        }
        // poll translates a missing snapshot into POLLNVAL, even for events=0.
        let batch = table.poll_snapshots([fd, 0].into_iter()).unwrap();
        assert!(batch[0].is_none() && batch[1].is_some());
    }
}

#[test]
fn flock_rejects_path_only_directory() {
    let open = |flags| {
        fd::FileDescriptor::try_opened(fd::FdKind::DevfsDirectory, flags).unwrap()
    };
    assert!(open(0).flock_description().is_ok());
    assert_eq!(open(fd_flags::O_PATH).flock_description().err(), Some(syscall_errno::EBADF));
}

// The block fixture only uses the storage-ready boot intent.
#[allow(dead_code)]
#[path = "../../../kernel/src/boot/intent.rs"]
pub mod intent;
pub mod boot {
    pub use crate::intent;
}
pub mod irq_safe_mutex {
    pub use crate::masked::IrqSpinLock as IrqSafeMutex;
}
pub use masked::without_interrupts as arch_without_interrupts;
pub use ext2::Ext2Inode;
pub use syscall::SyscallResult;
include!(concat!(env!("OUT_DIR"), "/ipc_numbers.rs"));
#[path = "../../ext2-host-tests/src/block.rs"]
pub mod block;
#[path = "../../ext2-host-tests/src/breenfs.rs"]
pub mod checksums;
#[path = "../../ext2-host-tests/src/ext2.rs"]
pub mod ext2;
#[path = "../../../kernel/src/fs/permissions.rs"]
pub mod permissions;
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[path = "../../../kernel/src/fs/errno.rs"]
pub mod fs_errno;
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
#[path = "../../../kernel/src/syscall/held_open.rs"]
pub mod syscall_held_open;
// `fs/namei` and `sys_rename`, which read and move the names, are not here.
#[allow(dead_code)]
use fs::vfs::{SetAttr, Timestamp};
#[path = "../../../kernel/src/fs/vfs/attributes.rs"]
pub mod attributes;
#[path = "../../../kernel/src/fs/vfs/held_names.rs"]
pub mod held_names;
pub mod names {
    pub const PATH_MAX: usize = 4096;
}
// The production mount state an open description holds (`FileDescriptor::mount`);
// the table's lookups have their own tests in vfs-host-tests.
#[allow(dead_code)]
#[path = "../../../kernel/src/fs/vfs/mount_table.rs"]
pub mod mount_table;
// The production procfs content a descriptor holds (`FdKind::ProcfsFile`);
// the descriptor tests open no report, so its slots go unused here.
#[allow(dead_code)]
#[path = "../../../kernel/src/fs/procfs/report.rs"]
pub mod procfs_report;
#[path = "../../test-support/notify.rs"]
pub mod notify;
#[path = "../../test-support/sleep_mutex.rs"]
pub mod sleep_mutex;
#[path = "../../../kernel/src/fs/vfs/fiemap.rs"]
pub mod fiemap;
pub mod fs {
    pub use crate::notify;
    pub use crate::checksums as breenfs;
    pub mod procfs {
        pub use crate::procfs_report::Content;
        #[derive(Clone, Copy, Debug)]
        pub enum ProcEntryType {
            Text,
            /// What it tells of went after the first text, said with this errno.
            Gone(i32),
        }
        impl ProcEntryType {
            pub fn is_table_of_mounts_or_swaps(&self) -> bool { false }
            pub fn size(&self) -> Option<u64> { None }
        }
        std::thread_local! {
            /// The texts made so far. The second and the later ones tell their number.
            pub static TEXTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        pub fn open_entry(entry: ProcEntryType, read: bool, _: &crate::process::pid_ns::PidNs) -> Result<Content, i32> {
            TEXTS.set(TEXTS.get() + 1);
            match entry {
                ProcEntryType::Gone(errno) if TEXTS.get() > 1 => Err(errno),
                ProcEntryType::Gone(_) => Content::bytes(b"text".to_vec()),
                ProcEntryType::Text if !read => Content::bytes(Vec::new()),
                ProcEntryType::Text if TEXTS.get() == 1 => Content::bytes(b"text".to_vec()),
                ProcEntryType::Text => Content::bytes(format!("text {}", TEXTS.get()).into_bytes()),
            }
        }
    }
    pub use crate::attrs;
    pub use crate::fs_errno as errno;
    pub use crate::permissions;
    pub mod ext2 {
        pub use crate::ext2::*;
    }
    pub mod devfs {
        #[derive(Clone, Copy, Debug)]
        pub enum DeviceType {
            Null,
            Console,
            Tty,
            /// The terminal in the foreground.
            Tty0,
            Vt(u8),
            /// A terminal logged in to this user.
            Owned(u32),
        }
        impl DeviceType {
            pub fn attrs(&self) -> crate::attrs::InodeAttrs {
                let (mode, uid) = match self {
                    Self::Null => (0o666, 0),
                    Self::Console | Self::Tty | Self::Tty0 | Self::Vt(_) => (0o600, 0),
                    Self::Owned(uid) => (0o620, *uid),
                };
                crate::attrs::InodeAttrs::new(0o020000 | mode, uid, 0)
            }
            pub fn is_writable(&self) -> bool {
                true
            }
            pub fn terminal(self) -> Option<u8> {
                match self { Self::Vt(n) => Some(n), _ => None }
            }
        }
    }
    pub mod flock {
        pub struct FileLocks;
        impl FileLocks {
            pub(crate) fn close(&self, _: *const crate::fd::OpenFileDescription) {}
        }
    }
    pub mod locks {
        pub fn release_closed(_: u64, _: &crate::fd::FdKind) {}
    }
    pub mod vfs {
        pub use crate::{attributes, fiemap, held_names, mount_table};
        #[derive(Clone, Copy, Debug)]
        pub struct Timestamp;
        #[derive(Clone, Copy, Debug, Default)]
        pub struct SetAttr {
            pub expected: Option<crate::attrs::InodeAttrs>,
            pub mode: Option<u16>,
            pub uid: Option<crate::attrs::Kuid>,
            pub gid: Option<crate::attrs::Kgid>,
            pub atime: Option<Timestamp>,
            pub mtime: Option<Timestamp>,
        }
        pub mod file {
            pub struct OpenFile;
            impl OpenFile {
                pub fn closed(&self, _: bool) {}
            }
            #[derive(Clone, Copy)]
            pub struct ListingEnd;
        }
        #[derive(Debug)]
        pub struct VNode {
            pub mount: usize,
            pub ino: u64,
            pub incarnation: u64,
            pub filesystem: OneInode,
        }
        /// A filesystem stand-in: getattr returns these attributes.
        #[derive(Debug)]
        pub struct OneInode {
            pub attrs: crate::attrs::InodeAttrs,
        }
        impl OneInode {
            pub fn getattr(&self, _: u64) -> Result<&Self, crate::fs_errno::Errno> {
                Ok(self)
            }
        }
        /// The ACL fetch `held_open` makes: the stand-in filesystem stores no ACLs.
        pub mod acl {
            pub fn of_vnode(
                _: &super::VNode,
                _: crate::attrs::InodeAttrs,
                _: &crate::permissions::Credentials,
            ) -> Option<crate::attrs::posix_acl::Acl> {
                None
            }
        }
        /// The fields of a getattr reply that the parent-directory checks read.
        pub struct NodeAttrs {
            pub attrs: crate::attrs::InodeAttrs,
            pub nlink: u64,
            pub flags: u32,
        }
    }
}
#[path = "../../../kernel/src/syscall/ipc.rs"]
pub mod dispatch;
#[path = "../../../kernel/src/ipc/object.rs"]
pub mod object;
#[path = "../../../kernel/src/ipc/wait.rs"]
pub mod wait;

#[path = "../../../kernel/src/syscall/mqueue.rs"]
pub mod mqueue;
#[path = "../../../kernel/src/syscall/sysv.rs"]
pub mod sysv;

pub mod ipc {
    pub use crate::{fd, fd_flags, fifo, object, pipe};
    pub mod poll {
        use super::fd::{FdKind, FileDescriptor};
        include!(concat!(env!("OUT_DIR"), "/poll_files.rs"));
        #[allow(dead_code)]
        pub enum Wakes {
            By(&'static crate::task::waitqueue::WaitQueue),
            Never,
            Unannounced,
        }
        pub fn device_wakes(device: crate::fs::devfs::DeviceType) -> Wakes {
            use crate::fs::devfs::DeviceType;
            match device {
                DeviceType::Null => Wakes::Never,
                DeviceType::Tty0 => Wakes::By(FOREGROUND.get().unwrap()),
                _ => Wakes::By(&super::stdin::INPUT_READERS),
            }
        }
        std::thread_local! {
            /// The readers of the terminal in the foreground.
            pub static FOREGROUND: std::cell::Cell<Option<&'static crate::task::waitqueue::WaitQueue>> =
                const { std::cell::Cell::new(None) };
            /// What another thread does once the next look is over.
            pub static AFTER_LOOK: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
            pub static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        pub fn poll_fd(file: &FileDescriptor, events: i16) -> i16 {
            LOOKS.set(LOOKS.get() + 1);
            let ready = look(file, events);
            if let Some(other) = AFTER_LOOK.take() {
                other();
            }
            ready
        }
    }
    pub mod stdin {
        use crate::task::waitqueue::WaitQueue;
        pub static INPUT_READERS: std::sync::LazyLock<WaitQueue> = std::sync::LazyLock::new(WaitQueue::new);
    }
    pub use crate::sleep_mutex;
    /// The initial IPC namespace, the one each of the host's processes is in.
    pub mod namespace {
        pub use crate::mq_allocation::initial as current;
    }
    /// The message queue calls as `mqueue::dispatch` reaches them. Each records
    /// its name and arguments, so a test sees which call a number routes to and
    /// how its registers were narrowed to Linux's argument types.
    pub mod mqueue {
        use crate::SyscallResult;
        use std::cell::RefCell;
        use std::string::String;
        use std::vec::Vec;
        std::thread_local! {
            pub static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        }
        fn record(call: String) -> SyscallResult {
            CALLS.with(|calls| calls.borrow_mut().push(call));
            SyscallResult::Ok(0)
        }
        pub fn sys_mq_open(name: u64, oflag: u32, mode: u32, attr: u64) -> SyscallResult {
            record(format!("mq_open {name:#x} {oflag:o} {mode:o} {attr:#x}"))
        }
        pub fn sys_mq_unlink(name: u64) -> SyscallResult {
            record(format!("mq_unlink {name:#x}"))
        }
        pub fn sys_mq_timedsend(mqd: i32, msg: u64, len: u64, prio: u32, ts: u64) -> SyscallResult {
            record(format!("mq_timedsend {mqd} {msg:#x} {len} {prio} {ts:#x}"))
        }
        pub fn sys_mq_timedreceive(mqd: i32, msg: u64, len: u64, prio: u64, ts: u64) -> SyscallResult {
            record(format!("mq_timedreceive {mqd} {msg:#x} {len} {prio:#x} {ts:#x}"))
        }
        pub fn sys_mq_notify(mqd: i32, sevp: u64) -> SyscallResult {
            record(format!("mq_notify {mqd} {sevp:#x}"))
        }
        pub fn sys_mq_getsetattr(mqd: i32, new: u64, old: u64) -> SyscallResult {
            record(format!("mq_getsetattr {mqd} {new:#x} {old:#x}"))
        }
    }
    /// The System V calls as `sysv::dispatch` reaches them. Each records its name
    /// and arguments, so a test sees which call a number routes to and how its
    /// registers were narrowed to Linux's argument types.
    pub mod sysv {
        use crate::SyscallResult;
        use std::cell::RefCell;
        use std::string::String;
        use std::vec::Vec;
        std::thread_local! {
            pub static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        }
        fn record(call: String) -> SyscallResult {
            CALLS.with(|calls| calls.borrow_mut().push(call));
            SyscallResult::Ok(0)
        }
        pub mod msg {
            use super::record;
            use crate::SyscallResult;
            pub fn sys_msgget(key: i32, flags: u32) -> SyscallResult {
                record(format!("msgget {key} {flags:o}"))
            }
            pub fn sys_msgsnd(id: i32, msgp: u64, msgsz: u64, flags: u32) -> SyscallResult {
                record(format!("msgsnd {id} {msgp:#x} {msgsz} {flags:o}"))
            }
            pub fn sys_msgrcv(id: i32, msgp: u64, msgsz: u64, msgtyp: i64, flags: u32) -> SyscallResult {
                record(format!("msgrcv {id} {msgp:#x} {msgsz} {msgtyp} {flags:o}"))
            }
            pub fn sys_msgctl(id: i32, cmd: u32, buf: u64) -> SyscallResult {
                record(format!("msgctl {id} {cmd} {buf:#x}"))
            }
        }
        pub mod sem {
            use super::record;
            use crate::SyscallResult;
            pub fn sys_semget(key: i32, nsems: i32, flags: u32) -> SyscallResult {
                record(format!("semget {key} {nsems} {flags:o}"))
            }
            pub fn sys_semtimedop(id: i32, sops: u64, nsops: u64, timeout: u64) -> SyscallResult {
                record(format!("semtimedop {id} {sops:#x} {nsops} {timeout:#x}"))
            }
            pub fn sys_semctl(id: i32, num: i32, cmd: u32, arg: u64) -> SyscallResult {
                record(format!("semctl {id} {num} {cmd} {arg:#x}"))
            }
        }
        pub mod shm {
            use super::record;
            use crate::SyscallResult;
            pub fn sys_shmget(key: i32, size: u64, flags: u32) -> SyscallResult {
                record(format!("shmget {key} {size} {flags:o}"))
            }
            pub fn sys_shmat(id: i32, addr: u64, flags: u32) -> SyscallResult {
                record(format!("shmat {id} {addr:#x} {flags:o}"))
            }
            pub fn sys_shmdt(addr: u64) -> SyscallResult {
                record(format!("shmdt {addr:#x}"))
            }
            pub fn sys_shmctl(id: i32, cmd: u32, buf: u64) -> SyscallResult {
                record(format!("shmctl {id} {cmd} {buf:#x}"))
            }
        }
    }
}
// The paths in this module start here, not in a directory of its name.
#[path = "."]
pub mod syscall {
    #[path = "../../../kernel/src/syscall/epoll.rs"]
    pub mod epoll;
    #[path = "../../../kernel/src/syscall/plain_data.rs"]
    pub mod plain_data;
    #[allow(dead_code)]
    #[path = "../../../kernel/src/syscall/staging.rs"]
    pub mod staging;
    #[path = "../../../kernel/src/syscall/older_layout.rs"]
    mod older_layout;
    /// getdents(2), utimes(2), and ustat(2): the layouts that the manual pages give.
    #[test]
    fn the_older_calls_have_their_own_layouts() {
        let names: [&[u8]; 4] = [b".", b"seven77", b"eight888", b"a name of some length"];
        let mut records = Vec::new();
        for (at, name) in names.iter().enumerate() {
            staging::append_dirent64(&mut records, 100 + at as u64, at as i64 + 1, 4 + at as u8, name, 0).unwrap();
        }
        assert!(older_layout::dirents(&mut records));
        let mut rest = &records[..];
        for (at, name) in names.iter().enumerate() {
            assert_eq!(rest[..8], (100 + at as u64).to_ne_bytes());
            assert_eq!(rest[8..16], (at as i64 + 1).to_ne_bytes());
            let length = u16::from_ne_bytes([rest[16], rest[17]]) as usize;
            assert_eq!((length % 8, &rest[18..18 + name.len()], rest[18 + name.len()]), (0, *name, 0));
            assert_eq!(rest[length - 1], 4 + at as u8, "the type is the last byte");
            rest = &rest[length..];
        }
        assert!(rest.is_empty());
        // What another thread can make of the buffer meanwhile ends the call.
        for bad in [0u16, 19, 4096] {
            records[16..18].copy_from_slice(&bad.to_ne_bytes());
            assert!(!older_layout::dirents(&mut records));
        }
        assert!(!older_layout::dirents(&mut [0; 17]));
        assert_eq!(older_layout::times([[7, 999_999], [-1, 0]]), Some([[7, 999_999_000], [-1, 0]]));
        assert_eq!(older_layout::times([[7, 0], [7, 1_000_000]]), None);
        assert_eq!(older_layout::times([[7, -1], [7, 0]]), None);
        let ustat = older_layout::ustat(u64::MAX, 9);
        assert_eq!((&ustat[..4], &ustat[8..16], &ustat[16..]), (&i32::MAX.to_ne_bytes()[..], &9u64.to_ne_bytes()[..], &[0; 16][..]));
    }
    /// The sources of a wait and the registrations on them are the production
    /// ones. The host's one thread sleeps by letting the others run and, when
    /// none woke it, moving the clock.
    #[allow(dead_code)]
    pub mod multiplex {
        use super::epoll::{EpollInstance, MAX_NESTING};
        use super::errno::{ENOMEM, RESTART_CALL};
        use super::{signalfd::{Listening, SignalFd}, sleep::WallClockWait, timerfd::{Clockwork, TimerFd}};
        use crate::fd::{FdKind, FileDescriptor};
        use crate::fs::devfs::DeviceType;
        use crate::ipc::poll::{self, events, Wakes};
        use crate::wait::IpcDeadline;
        use crate::pipe::PipeBuffer;
        use crate::socket::object::{DeferRelease, Side, Socket};
        use crate::task::waitqueue::WaitQueue;
        use crate::time::MONO;
        use crate::tty::{pty::PtyPair, vt_ioctl};
        use alloc::sync::{Arc, Weak};
        use std::cell::Cell;
        type Others = Cell<Option<Box<dyn FnOnce()>>>;
        /// A stop during the wait for memory is over when the wait's own check for
        /// signals returns, and does not end a poll.
        #[test]
        fn a_stop_does_not_end_a_step_that_waits_for_memory() {
            let mut answers = vec![Ok(7), Err(RESTART_CALL as u64)];
            assert_eq!(step(|| unreachable!("no signal"), || answers.pop().unwrap()), Ok(7));
            assert_eq!(step(|| unreachable!("no signal"), || Err::<u64, _>(ENOMEM as u64)), Err(ENOMEM as u64));
        }
        std::thread_local! {
            /// What other threads do once the next wait has looked at its files
            /// and has not yet gone to sleep.
            pub static BEFORE_SLEEP: Others = const { Cell::new(None) };
            /// What other threads do while the next wait sleeps.
            pub static ASLEEP: Others = const { Cell::new(None) };
        }
        pub fn now() -> u64 {
            MONO.get()
        }
        pub fn with_mask(_: u64, _: u64, call: impl FnOnce() -> Result<u64, u64>) -> Result<u64, u64> {
            call()
        }
        use super::userptr;
        super::plain_data::plain_data! { TimePair { sec, fraction } }
        include!(concat!(env!("OUT_DIR"), "/wait_set.rs"));
        impl WaitSet {
            pub fn park(&mut self, deadline: u64, ready: impl FnOnce() -> bool) -> Result<(), u64> {
                assert!(self.register());
                if !(ready() || self.outdated()) {
                    BEFORE_SLEEP.take().into_iter().for_each(|others| others());
                    if self.still_registered() {
                        ASLEEP.take().into_iter().for_each(|others| others());
                    }
                    if self.still_registered() {
                        let wake = if self.notified { deadline } else { deadline.min(now() + 1_000_000) };
                        assert_ne!(wake, u64::MAX, "no other thread wakes this one");
                        MONO.set(wake);
                    }
                }
                self.unregister();
                Ok(())
            }
        }
        /// A socket and the exclusive waits on it, one for each of `wanted`, all
        /// asleep.
        fn exclusive_waits<const N: usize>(wanted: [i16; N]) -> (Arc<Socket>, [WaitSet; N]) {
            let socket = Arc::new(Socket { family: 2, kind: 1, common: Default::default() });
            let entry = FileDescriptor::new(FdKind::Socket(socket.clone()));
            let mut tid = 0;
            let waits = wanted.map(|wanted| {
                tid += 1;
                let mut wait = WaitSet::new(tid);
                wait.watch(&entry, wanted, Some(tid)).unwrap();
                assert!(wait.register());
                wait
            });
            (socket, waits)
        }
        fn asleep<const N: usize>(waits: &[WaitSet; N]) -> [bool; N] {
            waits.each_ref().map(WaitSet::still_registered)
        }
        /// A wait on a terminal sleeps until a wake, with no timer: for input, for
        /// room, and with nothing asked for, for the other side's end.
        #[test]
        fn a_wait_on_a_terminal_sleeps_until_its_wake() {
            use events::{POLLIN, POLLOUT};
            let pair = Arc::new(PtyPair::for_owner(0, 0o620));
            let master = || FdKind::PtyMaster(pair.clone());
            let slave = || FdKind::PtySlave(pair.clone());
            let console: &WaitQueue = &crate::ipc::stdin::INPUT_READERS;
            let cases: [(FdKind, i16, &WaitQueue); 7] = [
                (master(), POLLIN, &pair.master_readers),
                (master(), POLLOUT, &pair.master_writers),
                (master(), 0, &pair.master_readers),
                (slave(), POLLIN, &pair.slave_readers),
                (slave(), POLLOUT, &pair.slave_writers),
                (slave(), 0, &pair.slave_readers),
                (FdKind::StdIo(0), POLLIN, console),
            ];
            for (at, (kind, wanted, wake)) in cases.into_iter().enumerate() {
                let mut wait = WaitSet::new(500 + at as u64);
                wait.watch(&FileDescriptor::new(kind), wanted, None).unwrap();
                assert!(wait.notified, "case {at} looks again on a timer");
                assert!(wait.register() && wait.still_registered());
                wake.notify_all();
                assert!(!wait.still_registered(), "case {at} slept through its wake");
                wait.unregister();
            }
        }
        /// A master can be written again once its slave, which had hung up, is
        /// opened again. A slave that is open already changes nothing.
        #[test]
        fn a_wait_for_room_on_a_master_ends_when_its_slave_is_opened_again() {
            use crate::tty::pty::open_slave;
            let pair = Arc::new(PtyPair::for_owner(0, 0o620));
            open_slave(&pair);
            pair.slave_close();
            assert!(pair.has_slave_hung_up());
            let mut wait = WaitSet::new(520);
            wait.watch(&FileDescriptor::new(FdKind::PtyMaster(pair.clone())), events::POLLOUT, None).unwrap();
            assert!(wait.register() && wait.still_registered());
            open_slave(&pair);
            assert!(!pair.has_slave_hung_up() && !wait.still_registered());
            assert!(wait.register());
            open_slave(&pair);
            assert!(wait.still_registered());
            wait.unregister();
        }
        /// /dev/tty0 is another terminal after a switch of the foreground. One made
        /// before the wait is on the former terminal's readers does not wake it, so
        /// the wait looks again instead of sleeping there.
        #[test]
        fn a_wait_on_tty0_does_not_sleep_on_the_terminal_a_switch_left() {
            let [first, second] = [(); 2].map(|()| &*Box::leak(Box::new(WaitQueue::new())));
            let tty0 = FileDescriptor::new(FdKind::Device(DeviceType::Tty0));
            let switch = |to: &'static WaitQueue| {
                let from = poll::FOREGROUND.replace(Some(to));
                from.into_iter().for_each(WaitQueue::notify_all);
            };
            switch(first);
            let mut wait = WaitSet::new(530);
            wait.watch(&tty0, events::POLLIN, None).unwrap();
            assert!(wait.register() && !wait.outdated());
            wait.unregister();
            switch(second);
            assert!(wait.register() && wait.still_registered() && wait.outdated());
            wait.unregister();
            // The next look watches the new one.
            let mut wait = WaitSet::new(530);
            wait.watch(&tty0, events::POLLIN, None).unwrap();
            assert!(wait.register() && !wait.outdated());
            second.notify_all();
            assert!(!wait.still_registered());
            wait.unregister();
        }
        /// While TIOCCONS sends the output of /dev/tty0 to a pseudo-terminal, a wait for
        /// writing sleeps until that has room, too. A route set before the wait is on its
        /// queues does not wake it, so the wait looks again.
        #[test]
        fn a_wait_on_tty0_for_writing_sleeps_on_the_target_of_its_output() {
            poll::FOREGROUND.set(Some(Box::leak(Box::new(WaitQueue::new()))));
            let tty0 = FileDescriptor::new(FdKind::Device(DeviceType::Tty0));
            let pair = Arc::new(PtyPair::for_owner(0, 0o620));
            let watch = |wanted| {
                let mut wait = WaitSet::new(531);
                wait.watch(&tty0, wanted, None).unwrap();
                wait
            };
            let mut wait = watch(events::POLLOUT);
            vt_ioctl::redirect(&pair);
            assert!(wait.register() && wait.outdated());
            wait.unregister();
            for (wanted, sleeps) in [(events::POLLOUT, false), (events::POLLIN, true)] {
                let mut wait = watch(wanted);
                assert!(wait.register() && !wait.outdated());
                pair.slave_writers.notify_all();
                assert_eq!(wait.still_registered(), sleeps);
                wait.unregister();
            }
        }
        /// A change wakes one of the waits that ask for EPOLLEXCLUSIVE. When that
        /// one ends without a look at the socket, as a signal ends it, the next
        /// one gets the wake.
        #[test]
        fn an_exclusive_wake_that_a_signal_cut_short_goes_to_the_next_wait() {
            let (socket, mut waits) = exclusive_waits([events::POLLIN; 3]);
            socket.common.notify_readable();
            assert_eq!(asleep(&waits), [false, true, true]);
            waits[0].unregister();
            waits[0].pass_on(|_| false);
            assert_eq!(asleep(&waits)[1..], [false, true]);
            waits[1].unregister();
            waits[1].pass_on(|interest| interest == 2);
            assert_eq!(asleep(&waits)[2..], [true]);
            // A wait that no change woke has nothing to pass on.
            let (socket, mut waits) = exclusive_waits([events::POLLIN; 2]);
            waits[0].unregister();
            waits[0].pass_on(|_| false);
            assert_eq!(asleep(&waits)[1..], [true]);
            drop(socket);
        }
        /// The one woken is one that waits for what changed, whoever is first in
        /// line.
        #[test]
        fn an_exclusive_wake_goes_to_a_wait_for_the_side_that_changed() {
            use events::{POLLERR, POLLIN, POLLOUT};
            let (socket, waits) = exclusive_waits([POLLOUT, POLLIN, POLLIN | POLLOUT, POLLERR]);
            socket.common.notify_readable();
            assert_eq!(asleep(&waits), [true, false, true, false]);
            socket.common.notify_writable();
            assert_eq!(asleep(&waits), [false, false, true, false]);
            socket.common.notify_writable();
            assert_eq!(asleep(&waits), [false; 4]);
        }
        /// A change that each wait asked to hear of wakes them all.
        #[test]
        fn a_change_for_every_wait_leaves_no_exclusive_one_asleep() {
            use events::{POLLIN, POLLOUT};
            let (socket, waits) = exclusive_waits([POLLOUT, POLLOUT, POLLOUT, POLLIN, POLLIN]);
            socket.common.notify();
            assert_eq!(asleep(&waits), [false, true, true, false, true]);
            socket.common.notify_every_wait();
            assert_eq!(asleep(&waits), [false; 5]);
        }
    }
    pub fn check_signals_for_wait() -> Option<i32> {
        None
    }
    pub use crate::syscall_errno as errno;
    pub use crate::syscall_held_open as held_open;
    #[derive(Debug, PartialEq, Eq)]
    pub enum SyscallResult {
        Ok(u64),
        Err(u64),
    }
    pub mod fs {
        // open(2), as in syscall::open_directory. The descriptor constructor
        // retains this flag in the shared open file description.
        pub const O_NOATIME: u32 = 0x40000;
        // lseek(2).
        pub const SEEK_SET: i32 = 0;
        pub const SEEK_CUR: i32 = 1;
        pub const SEEK_END: i32 = 2;
        #[derive(Default)]
        pub struct Stat {
            pub st_size: i64,
        }
    }
    pub mod userptr {
        // These host tests pass valid pointers to stack-owned ABI values.
        pub fn copy_from_user<T: Copy>(ptr: *const T) -> Result<T, u64> {
            if ptr.is_null() {
                return Err(super::errno::EFAULT as u64);
            }
            Ok(unsafe { ptr.read_unaligned() })
        }
        /// An address in the user range with no memory behind it.
        pub const UNMAPPED: u64 = 8;
        pub fn write_user_bytes(dst: u64, src: *const u8, len: usize) -> Result<(), u64> {
            if dst == 0 || dst == UNMAPPED {
                return Err(super::errno::EFAULT as u64);
            }
            unsafe { core::ptr::copy_nonoverlapping(src, dst as *mut u8, len) };
            Ok(())
        }
        std::thread_local! {
            /// What other threads do during this one's next copy, before it.
            pub static DURING_COPY: core::cell::RefCell<Option<Box<dyn FnOnce()>>> =
                const { core::cell::RefCell::new(None) };
        }
        pub fn write_user_prefix(dst: u64, src: *const u8, len: usize) -> usize {
            if let Some(others) = DURING_COPY.take() {
                others();
            }
            write_user_bytes(dst, src, len).map_or(0, |()| len)
        }
    }
    /// These cases open neither a timer nor a signal set.
    pub mod timerfd {
        pub enum Clockwork {}
        impl Clockwork {
            pub fn waits(&self) -> &crate::task::waitqueue::WaitQueue {
                match *self {}
            }
            pub fn wake(&self) -> crate::wait::IpcDeadline {
                match *self {}
            }
        }
        pub struct TimerFd(std::sync::Arc<Clockwork>);
        impl TimerFd {
            pub fn clockwork(&self) -> &std::sync::Arc<Clockwork> {
                &self.0
            }
        }
    }
    pub mod signalfd {
        pub enum Listening {}
        impl Listening {
            pub fn waits(&self) -> &crate::task::waitqueue::WaitQueue {
                match *self {}
            }
            pub fn set(&self) -> u64 {
                match *self {}
            }
        }
        pub struct SignalFd(std::sync::Arc<Listening>);
        impl SignalFd {
            pub fn listening(&self) -> &std::sync::Arc<Listening> {
                &self.0
            }
        }
        pub fn reader() -> Option<u64> {
            Some(1)
        }
    }
    pub mod sleep {
        /// The host's one thread has no set of the clock between its look and its sleep.
        pub struct WallClockWait;
        impl WallClockWait {
            pub fn begin() -> Self {
                Self
            }
            pub fn moved(&self) -> bool {
                false
            }
        }
    }
    pub mod blocking_io {
        use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
        pub fn wait_prepared(q: &WaitQueue, outcome: PrepareOutcome) -> Result<(), i32> {
            if outcome == PrepareOutcome::Queued {
                q.resume();
            }
            if q.interrupted.get() {
                Err(if q.error.get() == 0 { 4 } else { q.error.get() })
            } else {
                Ok(())
            }
        }
    }
    pub use crate::{mqueue, sysv};
}
pub mod time {
    std::thread_local! {
        pub static MONO: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        /// How far MONO moves on at each look.
        pub static MONO_STEP: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        pub static REAL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        split(MONO.replace(MONO.get() + MONO_STEP.get()))
    }
    pub fn get_real_time_ns() -> (i64, i64) {
        let (s, n) = split(REAL.get());
        (s as i64, n as i64)
    }
    pub struct WallSample {
        monotonic: u64,
        real: u64,
    }
    pub fn wall_sample() -> WallSample {
        WallSample { monotonic: MONO.get(), real: REAL.get() }
    }
    impl WallSample {
        pub fn wake_ns(&self, deadline: i128) -> u64 {
            self.monotonic + (deadline - i128::from(self.real)).max(0) as u64
        }
    }
    fn split(n: u64) -> (u64, u64) {
        (n / 1_000_000_000, n % 1_000_000_000)
    }
    pub fn current_unix_time() -> u64 {
        1
    }
}
#[allow(dead_code)]
#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
#[path = "../../../kernel/src/process/credentials.rs"]
pub mod credentials;
#[path = "../../test-support/namespaces.rs"]
pub mod namespaces;
pub mod process {
    pub use crate::capability;
    pub use crate::namespaces::{namespace, pid_ns, user_ns};
    pub const RESERVED_INIT_PID: u64 = 1;
    pub fn process_manager_hold() -> u64 {
        1
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct ProcessId(pub u64);
    impl ProcessId {
        pub const fn new(value: u64) -> Self {
            Self(value)
        }
        pub fn as_u64(self) -> u64 {
            self.0
        }
    }
    pub use credentials::ProcessCredentials as Ids;
    /// The host's working-directory context holds only the file creation mask.
    pub struct Dirs {
        pub umask: u32,
    }
    impl Dirs {
        pub fn umask_and_chrooted(&self) -> (u32, bool) {
            (self.umask, false)
        }
    }
    pub struct Process {
        pub cred: Ids,
        pub pid_ns: pid_ns::PidNs,
        pub cwd: Dirs,
        pub limits: limits::Limits,
        pub fd_table: crate::fd::FdTable,
        pub namespaces: Namespaces,
    }
    /// The host has the initial mount namespace alone.
    pub struct Namespaces;
    impl Namespaces {
        pub fn space(&self) -> usize {
            0
        }
        pub fn space_owner(&self) -> user_ns::UserNs {
            user_ns::UserNs::FIRST
        }
    }
    /// The caller's UTS and IPC namespaces.
    pub mod namespaces {
        std::thread_local!(pub static VIEW: std::cell::Cell<[u64; 2]> = const { std::cell::Cell::new([1, 2]) });
        pub fn view() -> Result<[u64; 2], u64> { Ok(VIEW.get()) }
    }
    pub mod limits {
        pub const MSGQUEUE: u32 = 0;
        pub struct Limits;
        pub struct Limit {
            pub soft: u64,
        }
        impl Limits {
            pub fn get(&self, _: u32) -> Limit {
                Limit { soft: u64::MAX }
            }
        }
    }
    pub use crate::credentials;
    pub struct Manager(pub Process);
    impl Manager {
        pub fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Process)> {
            (tid == 1).then_some((ProcessId(1), &self.0))
        }
        pub fn find_process_by_thread_mut(&mut self, tid: u64) -> Option<(ProcessId, &mut Process)> {
            (tid == 1).then_some((ProcessId(1), &mut self.0))
        }
    }
    thread_local! {
        pub static MANAGER: std::cell::RefCell<Option<Manager>> = const { std::cell::RefCell::new(None) };
    }
    pub fn manager() -> Option<Manager> {
        MANAGER.with(|m| m.borrow().as_ref().map(|m| {
            Manager(Process {
                cred: m.0.cred.clone(),
                pid_ns: m.0.pid_ns.clone(),
                cwd: Dirs { umask: m.0.cwd.umask },
                limits: limits::Limits,
                fd_table: m.0.fd_table.share(),
                namespaces: Namespaces,
            })
        }))
    }
    pub fn with_process_manager<R>(f: impl FnOnce(&mut Manager) -> R) -> Option<R> {
        MANAGER.with(|m| m.borrow_mut().as_mut().map(f))
    }
}
/// No suite boot on the host: no test point is ever armed.
pub mod test_control {
    pub const CRED_ORPHAN: u32 = 32;
    pub fn take(_point: u32, _target: u64) -> Option<u64> {
        None
    }
}
// fd.rs fills exec's reserved descriptor room with the production helper.
#[allow(dead_code)]
#[path = "../../../kernel/src/task/fallible.rs"]
pub mod task_fallible;
pub mod task {
    pub use crate::task_fallible as fallible;
    pub mod process_task {
        pub fn close_extracted_fds(entries: Vec<(usize, crate::fd::FileDescriptor)>) {
            assert!(entries.is_empty(), "fixture does not drive deferred close");
        }
    }
    pub mod thread {
        include!("../../ext2-host-tests/src/kill_custody.rs");
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum ThreadState {
            BlockedOnIO,
        }
        std::thread_local! {
            static EXEC_VICTIM: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
        }
        /// Whether another thread's exec has marked the calling thread to
        /// end (the kernel's `ThreadSignals::exec_victim`): a host case
        /// sets it with `set_exec_victim` to stand for that kill.
        pub fn current_thread_exec_victim() -> bool {
            EXEC_VICTIM.with(core::cell::Cell::get)
        }
        pub fn set_exec_victim(marked: bool) {
            EXEC_VICTIM.with(|mark| mark.set(marked));
        }
        pub fn share_current_thread_signals() -> Option<std::sync::Arc<crate::signal::ThreadSignals>> {
            let usage = crate::signal::Usage { tid: super::scheduler::current_thread_id()? };
            Some(std::sync::Arc::new(crate::signal::ThreadSignals { usage }))
        }
    }
    pub mod scheduler {
        // Host IPC cases run synchronously; there is no guest thread to wake.
        pub fn unblock_thread(_tid: u64) {}
        pub struct Scheduler;
        impl Scheduler {
            pub fn unblock(&mut self, _tid: u64) {}
        }
        pub fn with_scheduler<R>(f: impl FnOnce(&mut Scheduler) -> R) -> Option<R> {
            Some(f(&mut Scheduler))
        }
        std::thread_local! {
            static CURRENT: core::cell::Cell<u64> = const { core::cell::Cell::new(1) };
            static RANKS: core::cell::RefCell<Vec<(u64, i8)>> = const { core::cell::RefCell::new(Vec::new()) };
            static NEXT_RANKS: core::cell::RefCell<Vec<(u64, i8)>> = const { core::cell::RefCell::new(Vec::new()) };
            static HELD: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
            static LOOKED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
        }
        pub fn current_thread_id() -> Option<u64> {
            Some(CURRENT.get())
        }
        /// Run `f` as thread `tid`.
        pub fn as_thread<R>(tid: u64, f: impl FnOnce() -> R) -> R {
            let was = CURRENT.replace(tid);
            let result = f();
            CURRENT.set(was);
            result
        }
        /// Give threads scheduling ranks, higher first; the others have 0.
        pub fn set_ranks(ranks: &[(u64, i8)]) {
            RANKS.set(ranks.to_vec());
        }
        /// Another processor gives threads these ranks as soon as it can once
        /// the next rank was read.
        pub fn set_ranks_after_a_look(ranks: &[(u64, i8)]) {
            NEXT_RANKS.set(ranks.to_vec());
        }
        fn let_ranks_change() {
            let next = NEXT_RANKS.take();
            if !next.is_empty() {
                set_ranks(&next);
            }
        }
        pub fn rank(tid: u64) -> i8 {
            let rank = RANKS.with_borrow(|ranks| ranks.iter().find(|r| r.0 == tid).map_or(0, |r| r.1));
            LOOKED.set(true);
            if !HELD.get() {
                let_ranks_change();
            }
            rank
        }
        pub fn with_ranks_held<R>(look: impl FnOnce() -> R) -> R {
            assert!(!HELD.replace(true));
            let result = look();
            HELD.set(false);
            if LOOKED.take() {
                let_ranks_change();
            }
            result
        }
        /// The host's one thread is not a user thread: checks act as the kernel.
        pub fn thread_is_user(_tid: u64) -> bool {
            false
        }
    }
    pub mod waitqueue {
        pub struct Cell<T: Copy>(spin::Mutex<T>);
        impl<T: Copy + Default> Default for Cell<T> {
            fn default() -> Self {
                Self(spin::Mutex::new(T::default()))
            }
        }
        impl<T: Copy> Cell<T> {
            pub fn get(&self) -> T {
                *self.0.lock()
            }
            pub fn set(&self, value: T) {
                *self.0.lock() = value;
            }
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum PrepareOutcome {
            Mismatch,
            Queued,
        }
        #[derive(Default)]
        pub struct WaitQueue {
            pub interrupted: Cell<bool>,
            pub error: Cell<i32>,
            pub wake: Cell<Option<u64>>,
            /// What other threads do while the next one to sleep here does.
            pub asleep: spin::Mutex<Option<Box<dyn FnOnce() + Send>>>,
            pub realtime_after: Cell<Option<u64>>,
            pub waiters: spin::Mutex<Vec<u64>>,
        }
        impl WaitQueue {
            pub fn new() -> Self {
                Self::default()
            }
            pub fn notify_all(&self) {
                self.waiters.lock().clear();
            }
            pub fn notify_all_deferred(&self) {
                self.notify_all();
            }
            pub fn add_waiter(&self, tid: u64) -> bool {
                let mut waiters = self.waiters.lock();
                if !waiters.contains(&tid) {
                    waiters.push(tid);
                }
                true
            }
            pub fn take_waiter(&self, tid: u64) -> bool {
                let mut waiters = self.waiters.lock();
                let place = waiters.iter().position(|waiter| *waiter == tid);
                place.map(|place| waiters.remove(place)).is_some()
            }
            pub fn notify_one(&self) {
                let mut waiters = self.waiters.lock();
                if !waiters.is_empty() {
                    waiters.remove(0);
                }
            }
            pub fn contains_waiter(&self, tid: u64) -> bool {
                self.waiters.lock().contains(&tid)
            }
            pub fn has_waiters(&self) -> bool {
                !self.waiters.lock().is_empty()
            }
            pub fn begin_wait_if(
                &self,
                _state: super::thread::ThreadState,
                wake: Option<u64>,
                cond: impl FnOnce() -> bool,
            ) -> PrepareOutcome {
                if !cond() {
                    return PrepareOutcome::Mismatch;
                }
                self.wake.set(wake);
                PrepareOutcome::Queued
            }
            pub fn resume(&self) {
                let others = self.asleep.lock().take();
                if let Some(others) = others {
                    others();
                }
                if let Some(wake) = self.wake.get() {
                    crate::time::MONO.set(wake);
                }
                if let Some(real) = self.realtime_after.get() {
                    crate::time::REAL.set(real);
                }
            }
        }
    }
}

#[test]
fn foundation_does_not_claim_unimplemented_calls() {
    for number in [
        u64::MAX,
    ] {
        assert_eq!(dispatch::dispatch(number, [1, 2, 3, 4, 5, 6]), None);
    }
}

#[test]
fn mq_dispatch_routes_each_call_with_linux_argument_types() {
    let wide = |low: u64| low | 0xdead_0000_0000;
    let neg = |v: i64| v as u64;
    let cases = [
        (dispatch::MQ_OPEN_SYSCALL_NUMBER, [0x1000, wide(0o4302), wide(0o644), 0x2000, 0, 0], "mq_open 0x1000 4302 644 0x2000"),
        (dispatch::MQ_UNLINK_SYSCALL_NUMBER, [0x1000, 0, 0, 0, 0, 0], "mq_unlink 0x1000"),
        (dispatch::MQ_TIMEDSEND_SYSCALL_NUMBER, [wide(3), 0x1000, 64, wide(7), 0x3000, 0], "mq_timedsend 3 0x1000 64 7 0x3000"),
        (dispatch::MQ_TIMEDRECEIVE_SYSCALL_NUMBER, [neg(-1), 0x1000, 64, 0x2000, 0, 0], "mq_timedreceive -1 0x1000 64 0x2000 0x0"),
        (dispatch::MQ_NOTIFY_SYSCALL_NUMBER, [wide(4), 0, 0, 0, 0, 0], "mq_notify 4 0x0"),
        (dispatch::MQ_GETSETATTR_SYSCALL_NUMBER, [5, 0x1000, 0x2000, 0, 0, 0], "mq_getsetattr 5 0x1000 0x2000"),
    ];
    for (number, args, want) in cases {
        ipc::mqueue::CALLS.with(|calls| calls.borrow_mut().clear());
        assert_eq!(dispatch::dispatch(number, args), Some(SyscallResult::Ok(0)), "{want}");
        let got = ipc::mqueue::CALLS.with(|calls| calls.borrow().clone());
        assert_eq!(got, [want]);
    }
}

#[test]
fn sysv_dispatch_routes_each_call_with_linux_argument_types() {
    let wide = |low: u64| low | 0xdead_0000_0000;
    let neg = |v: i64| v as u64;
    let cases = [
        (dispatch::MSGGET_SYSCALL_NUMBER, [neg(-1), wide(0o1640), 0, 0, 0, 0], "msgget -1 1640"),
        (dispatch::MSGSND_SYSCALL_NUMBER, [3, 0x1000, 64, wide(0o4000), 0, 0], "msgsnd 3 0x1000 64 4000"),
        (dispatch::MSGRCV_SYSCALL_NUMBER, [3, 0x1000, 64, neg(-2), wide(0o14000), 0], "msgrcv 3 0x1000 64 -2 14000"),
        (dispatch::MSGCTL_SYSCALL_NUMBER, [3, wide(0x102), 0x2000, 0, 0, 0], "msgctl 3 258 0x2000"),
        (dispatch::SEMGET_SYSCALL_NUMBER, [wide(7), 3, 0o1600, 0, 0, 0], "semget 7 3 1600"),
        (dispatch::SEMOP_SYSCALL_NUMBER, [5, 0x3000, wide(2), 0x4000, 0, 0], "semtimedop 5 0x3000 2 0x0"),
        (dispatch::SEMTIMEDOP_SYSCALL_NUMBER, [5, 0x3000, 1, 0x4000, 0, 0], "semtimedop 5 0x3000 1 0x4000"),
        (dispatch::SEMCTL_SYSCALL_NUMBER, [5, 1, 16, wide(65536), 0, 0], "semctl 5 1 16 0xdead00010000"),
        (dispatch::SHMGET_SYSCALL_NUMBER, [wide(9), 4196, wide(0o1640), 0, 0, 0], "shmget 9 4196 1640"),
        (dispatch::SHMAT_SYSCALL_NUMBER, [9, 0x5000, wide(0o10000), 0, 0, 0], "shmat 9 0x5000 10000"),
        (dispatch::SHMDT_SYSCALL_NUMBER, [0x5000, 0, 0, 0, 0, 0], "shmdt 0x5000"),
        (dispatch::SHMCTL_SYSCALL_NUMBER, [9, wide(2), 0x6000, 0, 0, 0], "shmctl 9 2 0x6000"),
    ];
    for (number, args, want) in cases {
        ipc::sysv::CALLS.with(|calls| calls.borrow_mut().clear());
        assert_eq!(dispatch::dispatch(number, args), Some(SyscallResult::Ok(0)), "{want}");
        let got = ipc::sysv::CALLS.with(|calls| calls.borrow().clone());
        assert_eq!(got, [want]);
    }
}

#[test]
fn deadline_waits_distinguish_readiness_timeout_and_interrupt() {
    use wait::{IpcDeadline, WaitEnd};
    let q = task::waitqueue::WaitQueue::new();
    time::MONO.set(20);
    assert_eq!(
        wait::wait_on(&q, &IpcDeadline::Monotonic(10), || false),
        WaitEnd::Woken
    );
    assert_eq!(
        wait::wait_on(&q, &IpcDeadline::Monotonic(10), || true),
        WaitEnd::TimedOut
    );
    q.interrupted.set(true);
    assert_eq!(
        wait::wait_on(&q, &IpcDeadline::Never, || true),
        WaitEnd::Interrupted(4)
    );
    q.interrupted.set(false);
    time::MONO.set(0);
    time::REAL.set(0);
    q.realtime_after.set(Some(5));
    assert_eq!(
        wait::wait_on(&q, &IpcDeadline::Realtime(50), || true),
        WaitEnd::Woken
    );
    q.realtime_after.set(Some(60));
    assert_eq!(
        wait::wait_on(&q, &IpcDeadline::Realtime(50), || true),
        WaitEnd::TimedOut
    );
}

#[test]
fn ipc_file_defaults_and_downcast() {
    #[derive(Debug)]
    struct File;
    impl object::IpcFile for File {
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn fill_stat(&self, st: &mut syscall::fs::Stat) {
            st.st_size = 32;
        }
    }
    let object: alloc::sync::Arc<dyn object::IpcFile> = alloc::sync::Arc::new(File);
    assert!(object.as_any().is::<File>());
    let mut stat = syscall::fs::Stat::default();
    object.fill_stat(&mut stat);
    assert_eq!(stat.st_size, 32);
    assert_eq!(object.truncate(8), Err(22));
    assert_eq!(object.poll_events(), 0);
    let cred = permissions::Credentials::kernel();
    let owner = crate::fs::vfs::attributes::AttributeChange::Owner(None, None);
    assert_eq!(object.change(owner, &cred), Err(22));
    assert_eq!(object.getdents(0, 4096), Err(20));
    assert_eq!(object.statfs_magic(), 0x01021994);
    assert_eq!(object.write(&[], false), Err(22));
    assert_eq!(object.seek(0, 0), Err(29));
    let mut updates = 0;
    object.update_status_flags(&mut || updates += 1);
    assert_eq!(updates, 1);
    object.on_close(process::ProcessId(7));
    #[derive(Debug)]
    struct Queue;
    impl object::IpcFile for Queue {
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn fill_stat(&self, _: &mut syscall::fs::Stat) {}
        fn statfs_magic(&self) -> u64 {
            0x19800202
        }
    }
    let queue: alloc::sync::Arc<dyn object::IpcFile> = alloc::sync::Arc::new(Queue);
    assert_eq!(queue.statfs_magic(), 0x19800202);
}

#[path = "../../../kernel/src/fs/devfs/entries.rs"]
mod devfs_entries;

#[path = "../../../kernel/src/syscall/at_path.rs"]
mod at_path;

#[path = "../../../kernel/src/fs/ext2/inode_index.rs"]
mod inode_index;

use ext2::folders;
#[path = "../../../kernel/src/fs/ext2/dir.rs"]
pub mod dir_entries;

#[path = "../../../kernel/src/ipc/fd_flags.rs"]
pub mod fd_flags;
#[test]
fn interrupted_wait_preserves_the_original_restart_or_exit_errno() {
    let q = task::waitqueue::WaitQueue::new();
    q.interrupted.set(true);
    for error in [4, 512, 3, 12] {
        q.error.set(error);
        assert_eq!(
            wait::wait_on(&q, &wait::IpcDeadline::Never, || true),
            wait::WaitEnd::Interrupted(error as u64)
        );
    }
}

#[path = "../../../kernel/src/ipc/fifo.rs"]
pub mod fifo;
#[path = "../../../kernel/src/ipc/pipe.rs"]
pub mod pipe;
#[path = "../../../kernel/src/ipc/user_ledger.rs"]
pub mod user_ledger;
mod pipe_limits;
mod pipe_readers;
pub mod arch_impl {
    pub mod traits {
        pub trait CpuOps {
            fn without_interrupts<F: FnOnce() -> R, R>(f: F) -> R;
        }
    }
    pub mod x86_64 {
        pub use crate::HostCpu as X86Cpu;
    }
    pub mod aarch64 {
        pub use crate::HostCpu as Aarch64Cpu;
    }
}
pub struct HostCpu;
impl arch_impl::traits::CpuOps for HostCpu {
    fn without_interrupts<F: FnOnce() -> R, R>(f: F) -> R {
        f()
    }
}

#[test]
fn fifo_reopen_discards_data_after_either_close_order() {
    for writer_first in [false, true] {
        let entry = alloc::sync::Arc::new(spin::Mutex::new(fifo::FifoEntry::new()));
        let fifo::FifoOpenResult::Ready(buffer) = fifo::open_fifo_read(&entry, pipe::PipeUser::KERNEL, true) else {
            panic!("read open");
        };
        assert!(matches!(
            fifo::open_fifo_write(&entry, pipe::PipeUser::KERNEL, true),
            fifo::FifoOpenResult::Ready(_)
        ));
        assert_eq!(buffer.lock().write(b"old"), Ok(3));
        if writer_first {
            buffer.lock().close_write().deliver();
            fifo::close_fifo_write(&entry);
            assert!(entry.lock().buffer.is_some());
            buffer.lock().close_read().deliver();
            fifo::close_fifo_read(&entry);
        } else {
            buffer.lock().close_read().deliver();
            fifo::close_fifo_read(&entry);
            assert!(entry.lock().buffer.is_some());
            buffer.lock().close_write().deliver();
            fifo::close_fifo_write(&entry);
        }
        assert!(entry.lock().buffer.is_none());
        let fifo::FifoOpenResult::Ready(reopened) = fifo::open_fifo_read(&entry, pipe::PipeUser::KERNEL, true) else {
            panic!("reopen");
        };
        assert!(!alloc::sync::Arc::ptr_eq(&buffer, &reopened));
        assert_eq!(reopened.lock().read(&mut [0; 3]), Ok(0));
        assert!(matches!(
            fifo::open_fifo_write(&entry, pipe::PipeUser::KERNEL, true),
            fifo::FifoOpenResult::Ready(_)
        ));
        assert_eq!(reopened.lock().read(&mut [0; 3]), Err(11));
    }
}

#[test]
fn fifo_abandoned_pending_open_resets_only_the_last_endpoint() {
    for for_write in [false, true] {
        let entry = alloc::sync::Arc::new(spin::Mutex::new(fifo::FifoEntry::new()));
        let result = if for_write {
            fifo::open_fifo_write(&entry, pipe::PipeUser::KERNEL, false)
        } else {
            fifo::open_fifo_read(&entry, pipe::PipeUser::KERNEL, false)
        };
        assert!(matches!(result, fifo::FifoOpenResult::Block));
        let old = entry.lock().buffer.clone().unwrap();
        fifo::abandon_fifo_open(&fifo::PendingFifoOpen {
            tid: 1,
            entry: entry.clone(),
            for_write,
        });
        let entry = entry.lock();
        assert_eq!((entry.readers, entry.writers), (0, 0));
        assert!(entry.buffer.is_none());
        assert!(entry.read_waiters.is_empty() && entry.write_waiters.is_empty());
        assert!(!old.lock().has_readers() && !old.lock().has_writers());
    }
}

#[test]
fn fifo_open_partner_history_survives_a_short_lived_peer() {
    let entry = alloc::sync::Arc::new(spin::Mutex::new(fifo::FifoEntry::new()));
    let fifo::FifoOpenResult::Block = fifo::open_fifo_read(&entry, pipe::PipeUser::KERNEL, false) else {
        panic!("blocking reader");
    };
    let fifo::FifoOpenResult::Ready(buffer) = fifo::open_fifo_write(&entry, pipe::PipeUser::KERNEL, true) else {
        panic!("partner");
    };
    buffer.lock().close_write().deliver();
    fifo::close_fifo_write(&entry);
    assert!(entry.lock().buffer.is_some());
    assert!(matches!(
        fifo::recheck_fifo_open(&entry, false),
        fifo::FifoOpenResult::Ready(_)
    ));
    assert_eq!(buffer.lock().read(&mut [0; 1]), Ok(0));
    fifo::abandon_fifo_open(&fifo::PendingFifoOpen {
        tid: 1,
        entry: entry.clone(),
        for_write: false,
    });
    assert!(entry.lock().buffer.is_none());
}

#[test]
fn fifo_nonblocking_writer_enxio_takes_no_reference() {
    let entry = alloc::sync::Arc::new(spin::Mutex::new(fifo::FifoEntry::new()));
    assert!(matches!(
        fifo::open_fifo_write(&entry, pipe::PipeUser::KERNEL, true),
        fifo::FifoOpenResult::Error(6)
    ));
    {
        let entry = entry.lock();
        assert_eq!((entry.readers, entry.writers), (0, 0));
        assert!(entry.buffer.is_none());
    }
    // The refused open is no partner for a reader that opens later.
    let fifo::FifoOpenResult::Block = fifo::open_fifo_read(&entry, pipe::PipeUser::KERNEL, false) else {
        panic!("blocking reader");
    };
    assert!(matches!(
        fifo::recheck_fifo_open(&entry, false),
        fifo::FifoOpenResult::Block
    ));
}

fn handle(ino: u64, incarnation: u64) -> alloc::sync::Arc<fs::vfs::VNode> {
    handle_with(ino, incarnation, attrs::InodeAttrs::new(0o010600, 0, 0))
}
fn handle_with(ino: u64, incarnation: u64, attrs: attrs::InodeAttrs) -> alloc::sync::Arc<fs::vfs::VNode> {
    let filesystem = fs::vfs::OneInode { attrs };
    alloc::sync::Arc::new(fs::vfs::VNode { mount: 1, ino, incarnation, filesystem })
}
#[test]
fn inode_aliases_share_runtime_and_recreated_names_do_not() {
    let registry = fifo::FifoRegistry::new();
    let original = registry.get_or_create(handle(11, 1)).unwrap();
    let alias = registry.get_or_create(handle(11, 1)).unwrap();
    assert!(alloc::sync::Arc::ptr_eq(&original, &alias));
    let fifo::FifoOpenResult::Ready(buffer) = fifo::open_fifo_readwrite(&original, pipe::PipeUser::KERNEL) else {
        panic!("duplex");
    };
    assert_eq!(buffer.lock().write(b"old"), Ok(3));
    let replacement = registry.get_or_create(handle(11, 2)).unwrap();
    assert!(!alloc::sync::Arc::ptr_eq(&original, &replacement));
    let fifo::FifoOpenResult::Ready(new_buffer) = fifo::open_fifo_readwrite(&replacement, pipe::PipeUser::KERNEL) else {
        panic!("new duplex");
    };
    assert_eq!(new_buffer.lock().read(&mut [0; 3]), Err(11));
    let mut got = [0; 3];
    assert_eq!(buffer.lock().read(&mut got), Ok(3));
    assert_eq!(&got, b"old");
}

/// An open walks every FIFO that is open, which nothing caps, with interrupts
/// on.
#[test]
fn many_open_fifos_mask_no_interrupts() {
    let registry = fifo::FifoRegistry::new();
    let _held: Vec<_> = (0..10_000).map(|ino| registry.get_or_create(handle(ino, 1)).unwrap()).collect();
    let node = handle(10_000, 1);
    let masked = masked::longest(|| {
        registry.get_or_create(node).unwrap();
    });
    assert!(masked < std::time::Duration::from_micros(20), "masked for {masked:?}");
}

#[test]
fn pipe_atomic_writes_partial_reads_eof_and_broken_pipe() {
    let mut pipe = pipe::PipeBuffer::try_new(pipe::PipeUser::KERNEL).expect("fixture pipe buffer");
    assert_eq!(
        pipe.write(&vec![7; pipe::PIPE_BUF_SIZE - 1]),
        Ok(pipe::PIPE_BUF_SIZE - 1)
    );
    assert!(matches!(
        pipe.try_write(&[1, 2], true),
        Err(pipe::WriteAttempt::WouldBlock)
    ));
    assert_eq!(pipe.available(), pipe::PIPE_BUF_SIZE - 1);
    assert_eq!(
        pipe.read(&mut [0; pipe::PIPE_BUF_SIZE]),
        Ok(pipe::PIPE_BUF_SIZE - 1)
    );
    assert_eq!(pipe.write(b"abc"), Ok(3));
    let mut got = [0; 8];
    assert_eq!(pipe.read(&mut got), Ok(3));
    assert_eq!(&got[..3], b"abc");
    assert_eq!(pipe.read(&mut got), Err(11));
    pipe.close_write().deliver();
    assert_eq!(pipe.read(&mut got), Ok(0));
    pipe.close_read().deliver();
    assert_eq!(pipe.write(b"x"), Err(32));
}

/// Defect: bytes that leave the pipe before they have reached the reader, whose
/// buffer turns out not to be writable, are lost.
#[test]
fn a_peeked_byte_stays_in_the_pipe_until_it_is_consumed() {
    let mut pipe = pipe::PipeBuffer::try_new(pipe::PipeUser::KERNEL).expect("fixture pipe buffer");
    // The bytes lie around the end of the ring.
    assert_eq!(pipe.write(&vec![0; pipe::PIPE_BUF_SIZE - 2]), Ok(pipe::PIPE_BUF_SIZE - 2));
    assert_eq!(pipe.read(&mut vec![0; pipe::PIPE_BUF_SIZE]), Ok(pipe::PIPE_BUF_SIZE - 2));
    assert_eq!(pipe.write(b"abcdef"), Ok(6));
    let mut got = [0; 8];
    let found = pipe.peek(&mut got).unwrap();
    assert_eq!((found, &got[..6], pipe.available()), (6, &b"abcdef"[..], 6));
    // Only the first three could be delivered. More data does not matter.
    assert_eq!(pipe.write(b"gh"), Ok(2));
    pipe.consume(3);
    assert_eq!(pipe.read(&mut got), Ok(5));
    assert_eq!(&got[..5], b"defgh");
    assert_eq!(pipe.peek(&mut got), Err(11));
    pipe.close_write().deliver();
    assert!(matches!(pipe.peek(&mut got), Ok(0)));
}

/// fcntl(2) F_SETPIPE_SZ: at least the request, at least a page, the next
/// power-of-two count of pages; pipe(7) pipe-max-size bounds an unprivileged
/// caller. The arithmetic is checked against Linux 7.0 black-box results.
#[test]
fn k45_pipe_capacity_rounds_to_power_of_two_pages_within_the_limit() {
    let user = |n| pipe::capacity_for(n, false);
    assert_eq!(pipe::PIPE_MAX_SIZE, 1 << 20);
    assert_eq!(user(0), Ok(4096));
    assert_eq!(user(1), Ok(4096));
    assert_eq!(user(5000), Ok(8192));
    assert_eq!(user(12289), Ok(16384));
    assert_eq!(user(65536), Ok(65536));
    assert_eq!(user(1 << 20), Ok(1 << 20));
    assert_eq!(user((1 << 20) + 1), Err(pipe::CapacityRefused::OverLimit));
    assert_eq!(pipe::capacity_for((1 << 20) + 1, true), Ok(2 << 20));
    assert_eq!(pipe::capacity_for(0x8000_0000, true), Ok(0x8000_0000));
    assert_eq!(pipe::capacity_for(0x8000_0001, true), Err(pipe::CapacityRefused::TooLarge));
    assert_eq!(pipe::capacity_for(u32::MAX, true), Err(pipe::CapacityRefused::TooLarge));
}

/// A resize keeps the queued bytes in order, refuses a capacity below them
/// (EBUSY), and the new capacity bounds writes.
#[test]
fn k45_pipe_resize_keeps_data_and_refuses_shrinking_below_it() {
    let mut pipe = pipe::PipeBuffer::try_new(pipe::PipeUser::KERNEL).expect("fixture pipe buffer");
    assert_eq!(pipe.capacity(), 65536);
    // Wrap the ring so the queued bytes straddle its end.
    assert_eq!(pipe.write(&vec![1; 65000]), Ok(65000));
    assert_eq!(pipe.read(&mut vec![0; 64990]), Ok(64990));
    let data: Vec<u8> = (0..20000u32).map(|i| i as u8).collect();
    assert_eq!(pipe.write(&data), Ok(20000));
    assert_eq!(pipe.replace_storage(vec![0; 16384]), Err(vec![0; 16384]));
    assert_eq!(pipe.capacity(), 65536);
    let old = pipe.replace_storage(pipe::PipeBuffer::try_zeroed_ring(32768).unwrap()).expect("room for 20010 bytes");
    assert_eq!(old.len(), 65536);
    assert_eq!(pipe.capacity(), 32768);
    let mut got = vec![0; 20010];
    assert_eq!(pipe.read(&mut got), Ok(20010));
    assert_eq!(&got[..10], &[1; 10]);
    assert_eq!(&got[10..], &data[..]);
    pipe.replace_storage(vec![0; 4096]).expect("empty pipe");
    assert_eq!(pipe.write(&vec![9; 5000]), Ok(4096));
    assert!(matches!(pipe.try_write(&[1], false), Err(pipe::WriteAttempt::WouldBlock)));
    assert_eq!(pipe.read(&mut vec![0; 5000]), Ok(4096));
}

#[test]
fn closing_a_duplicated_end_preserves_the_surviving_descriptors_data() {
    let entry = alloc::sync::Arc::new(spin::Mutex::new(fifo::FifoEntry::new()));
    let fifo::FifoOpenResult::Ready(buffer) = fifo::open_fifo_read(&entry, pipe::PipeUser::KERNEL, true) else {
        panic!("reader");
    };
    assert!(matches!(
        fifo::open_fifo_write(&entry, pipe::PipeUser::KERNEL, true),
        fifo::FifoOpenResult::Ready(_)
    ));
    // This is the endpoint reference increment used by fd-table dup/fork.
    entry.lock().readers += 1;
    buffer.lock().add_reader();
    assert_eq!(buffer.lock().write(b"held"), Ok(4));
    buffer.lock().close_write().deliver();
    fifo::close_fifo_write(&entry);
    buffer.lock().close_read().deliver();
    fifo::close_fifo_read(&entry);
    assert!(entry.lock().buffer.is_some());
    let mut got = [0; 4];
    assert_eq!(buffer.lock().read(&mut got), Ok(4));
    assert_eq!(&got, b"held");
    buffer.lock().close_read().deliver();
    fifo::close_fifo_read(&entry);
    assert!(entry.lock().buffer.is_none());
}

#[test]
fn abandoned_writer_leaves_buffered_data_then_eof_for_the_reader() {
    let entry = alloc::sync::Arc::new(spin::Mutex::new(fifo::FifoEntry::new()));
    let fifo::FifoOpenResult::Block = fifo::open_fifo_write(&entry, pipe::PipeUser::KERNEL, false) else {
        panic!("writer");
    };
    let fifo::FifoOpenResult::Ready(buffer) = fifo::open_fifo_read(&entry, pipe::PipeUser::KERNEL, true) else {
        panic!("reader");
    };
    assert!(matches!(
        fifo::recheck_fifo_open(&entry, true),
        fifo::FifoOpenResult::Ready(_)
    ));
    assert_eq!(buffer.lock().write(b"held"), Ok(4));
    fifo::abandon_fifo_open(&fifo::PendingFifoOpen {
        tid: 1,
        entry: entry.clone(),
        for_write: true,
    });
    assert!(entry.lock().buffer.is_some());
    let mut got = [0; 4];
    assert_eq!(buffer.lock().read(&mut got), Ok(4));
    assert_eq!(&got, b"held");
    assert_eq!(buffer.lock().read(&mut got), Ok(0));
    buffer.lock().close_read().deliver();
    fifo::close_fifo_read(&entry);
    assert!(entry.lock().buffer.is_none());
}

#[test]
fn runtime_table_drops_the_last_inode_observer() {
    let registry = fifo::FifoRegistry::new();
    let pin = handle(11, 1);
    let object = alloc::sync::Arc::downgrade(&pin);
    let entry = registry.get_or_create(pin).unwrap();
    assert!(object.upgrade().is_some());
    drop(entry);
    assert!(object.upgrade().is_none());
}

#[test]
fn duplex_close_preserves_other_endpoints_and_reopen_discards_bytes() {
    let entry = alloc::sync::Arc::new(spin::Mutex::new(fifo::FifoEntry::new()));
    let fifo::FifoOpenResult::Ready(buffer) = fifo::open_fifo_readwrite(&entry, pipe::PipeUser::KERNEL) else {
        panic!("open");
    };
    assert_eq!(buffer.lock().write(b"abc"), Ok(3));
    assert!(matches!(
        fifo::open_fifo_read(&entry, pipe::PipeUser::KERNEL, true),
        fifo::FifoOpenResult::Ready(_)
    ));
    let read = buffer.lock().close_read();
    read.deliver();
    fifo::close_fifo_read(&entry);
    let write = buffer.lock().close_write();
    write.deliver();
    fifo::close_fifo_write(&entry);
    let mut got = [0; 3];
    assert_eq!(buffer.lock().read(&mut got), Ok(3));
    assert_eq!(&got, b"abc");
    assert_eq!(buffer.lock().read(&mut got), Ok(0));
    let read = buffer.lock().close_read();
    read.deliver();
    fifo::close_fifo_read(&entry);
    assert!(entry.lock().buffer.is_none());
    let fifo::FifoOpenResult::Ready(reopened) = fifo::open_fifo_readwrite(&entry, pipe::PipeUser::KERNEL) else {
        panic!("reopen");
    };
    assert!(!alloc::sync::Arc::ptr_eq(&buffer, &reopened));
    assert_eq!(reopened.lock().read(&mut got), Err(11));
}

#[path = "../../../kernel/src/syscall/fifo_policy.rs"]
mod fifo_policy;

mod fifo_disk;

mod held_open;
mod directory_atime;

mod allocation;

#[path = "../../../kernel/src/fs/ext2/namespace_alloc.rs"]
mod namespace_alloc;

#[path = "../../../kernel/src/fs/ext2/fifo_times.rs"]
mod fifo_times;

#[test]
fn anonymous_pipe_inode_is_stable_for_all_references_and_distinct_per_pipe() {
    let pipe = std::sync::Arc::new(spin::Mutex::new(pipe::PipeBuffer::try_new(pipe::PipeUser::KERNEL).expect("fixture pipe buffer")));
    let sent = pipe.clone();
    let received = sent.clone();
    let (reader, writer) = pipe::create_pipe(pipe::PipeUser::KERNEL).unwrap();
    reader.lock().owner = (Kuid::stored(42), Kgid::stored(7));
    assert_eq!(writer.lock().owner, (Kuid::stored(42), Kgid::stored(7)));
    let inode = pipe.lock().inode();
    assert_ne!(inode, 0);
    assert_eq!(pipe.lock().inode(), inode);
    assert_eq!(received.lock().inode(), inode);
    assert_ne!(pipe::PipeBuffer::try_new(pipe::PipeUser::KERNEL).expect("fixture pipe buffer").inode(), inode);
}

// Use production descriptor and slab code. The host has no named kernel
// cache, so initial tables exercise the production global-heap fallback.
#[allow(dead_code)]
#[path = "../../../kernel/src/ipc/fd.rs"]
pub mod fd;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/slab.rs"]
pub mod fd_slab;
use memory::{kmem, slab_cache};
#[path = "../../test-support/oom_once.rs"]
pub mod oom_once;
pub mod memory {
    pub use crate::oom_once as oom;
    pub use crate::fd_slab as slab;
    pub mod layout {
        pub fn is_valid_user_range(address: u64, _: usize) -> bool {
            address != 0
        }
    }
    pub mod file_map {
        pub struct WriteOpen;
    }
    pub mod readahead {
        pub struct Readahead;
    }
    pub mod slab_cache {
        pub const PAGE: usize = 4096;
        pub struct SlabCache;
        pub struct Stats {
            pub slabs: usize,
            pub per_slab: usize,
            pub empty: usize,
        }
        impl SlabCache {
            pub const fn new(_: &'static str, _: usize) -> Self {
                Self
            }
            pub fn stats(&self) -> Stats {
                unreachable!("no host named cache")
            }
        }
    }
    pub mod kmem {
        use super::slab_cache::SlabCache;
        use core::{alloc::Layout, ptr::NonNull};

        pub enum Ctx {
            Normal,
        }
        pub fn try_alloc(_: Layout, _: Ctx) -> Result<NonNull<u8>, ()> {
            Err(())
        }
        pub fn named_take(_: &SlabCache) -> Option<NonNull<u8>> {
            None
        }
        pub fn named_put(_: &SlabCache, _: NonNull<u8>) {
            unreachable!("no host named cache")
        }
        pub fn named_release_empty(_: &SlabCache) -> usize {
            unreachable!("no host named cache")
        }
    }
}
pub mod signal {
    /// A thread's words, of which a message queue reads the rank.
    pub struct ThreadSignals {
        pub usage: Usage,
    }
    pub struct Usage {
        pub tid: u64,
    }
    impl Usage {
        pub fn rank(&self) -> i8 {
            crate::task::scheduler::rank(self.tid)
        }
    }
    pub mod types {
        #[derive(Clone)]
        pub struct SignalTable;
    }
}
#[path = "../../../kernel/src/sync/tally.rs"]
pub mod tally;
pub mod sync {
    pub use crate::masked::SleepLock;
    pub use crate::tally;
    pub type SpinLock<T> = spin::Mutex<T>;
}
pub mod socket {
    pub mod object {
        pub struct Socket {
            pub family: i32,
            pub kind: i32,
            pub common: Common,
        }
        impl Socket {
            pub fn notifies(&self) -> bool {
                true
            }
            /// None of them signals its owner.
            pub fn set_async(&self, _: bool) -> bool {
                false
            }
            /// A quiet connection.
            pub fn poll(&self) -> u16 {
                0
            }
            pub fn expect_changes(self: &alloc::sync::Arc<Self>) -> Result<(), i32> {
                Ok(())
            }
            pub fn edges(&self) -> (u64, u64) {
                self.common.edges()
            }
        }
        use crate::task::waitqueue::WaitQueue;
        use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        #[derive(Default)]
        pub struct Common {
            pub wq: WaitQueue,
            exclusive: [WaitQueue; 2],
            has_exclusive: AtomicBool,
            seq: AtomicU64,
            rx_seq: AtomicU64,
            tx_seq: AtomicU64,
        }
        impl Common {
            /// No socket here has O_ASYNC.
            fn signal_change(&self) {}
        }
        include!(concat!(env!("OUT_DIR"), "/socket_wakes.rs"));
        /// The host releases a socket wherever its last reference goes.
        pub struct DeferRelease;
        impl DeferRelease {
            pub fn enter() -> Self {
                Self
            }
        }
    }
}
pub mod tty {
    /// No terminal here has output of its own to resume when it is closed.
    pub mod driver {
        pub struct TtyDevice;
        impl TtyDevice {
            pub fn end_output(&self) {}
        }
        pub fn vt(_: usize) -> Option<TtyDevice> {
            None
        }
    }
    /// Where TIOCCONS sends the output of /dev/tty0.
    pub mod vt_ioctl {
        use super::pty::PtyPair;
        use crate::{fs::devfs::DeviceType, syscall::multiplex::Waiters};
        use alloc::sync::Arc;
        use std::cell::{Cell, RefCell};
        std::thread_local! {
            static TARGET: RefCell<Option<Arc<PtyPair>>> = const { RefCell::new(None) };
            static ROUTES: Cell<u64> = const { Cell::new(0) };
        }
        pub fn redirect(pair: &Arc<PtyPair>) {
            TARGET.set(Some(pair.clone()));
            ROUTES.set(ROUTES.get() + 1);
        }
        pub fn routes() -> u64 {
            ROUTES.get()
        }
        /// `redirect` stands for a setter that stays open.
        pub fn description_closed(_: &crate::fd::OpenFileDescription) {}
        pub fn redirected_writers(_: DeviceType) -> Option<Waiters> {
            TARGET.with_borrow(Clone::clone).map(|pair| Waiters::Terminal(pair, |pair| &pair.slave_writers))
        }
    }
    pub mod revoke {
        pub fn now() -> u64 {
            1
        }
        pub fn vt_revoked_since(_: u8, _: u64) -> bool {
            false
        }
    }
    pub mod pty {
        use crate::task::waitqueue::WaitQueue;
        use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        pub struct PtyPair {
            pub master_readers: WaitQueue,
            pub master_writers: WaitQueue,
            pub slave_readers: WaitQueue,
            pub slave_writers: WaitQueue,
            pub pty_num: u32,
            pub master_refcount: AtomicUsize,
            pub slave_owner: crate::attributes::Metadata,
            slave_refcount: AtomicUsize,
            slave_was_opened: AtomicBool,
        }
        include!(concat!(env!("OUT_DIR"), "/slave_references.rs"));
        /// An open of the slave that installed its descriptor.
        pub fn open_slave(pair: &PtyPair) {
            pair.take_slave_ref();
            pair.mark_slave_opened();
        }
        impl PtyPair {
            pub fn for_owner(uid: u32, mode: u32) -> Self {
                Self {
                    master_readers: WaitQueue::new(),
                    master_writers: WaitQueue::new(),
                    slave_readers: WaitQueue::new(),
                    slave_writers: WaitQueue::new(),
                    pty_num: 0,
                    master_refcount: AtomicUsize::new(1),
                    slave_owner: (crate::attrs::Kuid::stored(uid), crate::attrs::Kgid::ROOT, mode),
                    slave_refcount: AtomicUsize::new(0),
                    slave_was_opened: AtomicBool::new(false),
                }
            }
            pub fn is_unlocked(&self) -> bool {
                true
            }
            pub fn master_closed(&self) -> bool {
                false
            }
            pub fn slave_owner(&self) -> crate::attributes::Metadata {
                self.slave_owner
            }
            pub fn revoked_since(&self, _: u64) -> bool {
                false
            }
            pub fn has_slave_hung_up(&self) -> bool {
                self.slave_was_opened.load(Ordering::SeqCst) && self.slave_refcount.load(Ordering::SeqCst) == 0
            }
        }
        pub fn close_master_ref(_: &PtyPair) {
            unreachable!("no host PTY")
        }
        pub fn close_slave_ref(_: &PtyPair) {
            unreachable!("no host PTY")
        }
    }
}

#[path = "../../../kernel/src/ipc/mqueue/store.rs"]
pub mod mq_store;
mod mq_allocation;
pub mod net {
    pub fn drain_loopback_queue() {}
}
mod epoll;
