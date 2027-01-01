#![feature(allocator_api)]

extern crate alloc;
extern crate self as log;
extern crate self as spin;

use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::cell::{Cell, RefCell};
use std::time::Duration;
use std::alloc::{GlobalAlloc, Layout, System};

thread_local! {
    /// While set, an allocation on this thread above this size fails.
    static REFUSE_ABOVE: Cell<Option<usize>> = const { Cell::new(None) };
}
struct Heap;
#[global_allocator]
static HEAP: Heap = Heap;
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let limit = REFUSE_ABOVE.try_with(Cell::get).ok().flatten();
        if limit.is_some_and(|limit| layout.size() > limit) { std::ptr::null_mut() } else { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) { System.dealloc(ptr, layout) }
}

#[path = REGULAR_READ_PATH]
mod regular_read;

// The description's readahead state (RegularFile::readahead).
#[allow(dead_code)] // The fixture only builds the state; it never reads ahead.
mod memory {
    #[path = OOM_PATH]
    pub mod oom;
    #[path = READAHEAD_PATH]
    pub mod readahead;
    /// The page cache over this thread's disk: what goes back to it, and the
    /// pages that the last call was for.
    pub mod file_map {
        use crate::{fs::{errno::Errno, vfs::VNode}, Media, SETTLED};
        pub fn sync_range(_: &VNode, first: u64, last: u64) -> Result<(), Errno> {
            SETTLED.set(first..last);
            Media::flush().map_err(Errno)
        }
        pub fn advise_dontneed(_: &VNode, first: u64, last: u64) { assert_eq!(SETTLED.take(), first..last); }
    }
    // The caller's pages are reached directly only while `crate::BLOCKED` is set.
    pub mod address_space {
        pub struct AddressSpace;
        pub fn current() -> Option<std::sync::Arc<AddressSpace>> { Some(std::sync::Arc::new(AddressSpace)) }
    }
    #[path = HELD_PAGES_PATH]
    pub mod user_source;
    pub mod layout {
        pub fn is_valid_user_range(_: u64, _: usize) -> bool { true }
    }
    pub mod user_target {
        pub struct UserPages(u64);
        impl crate::fs::vfs::ReadTarget for UserPages {
            fn put(&mut self, bytes: &[u8]) { crate::copy_to_user(self.0, bytes.as_ptr() as u64, bytes.len()).unwrap(); }
        }
        impl UserPages {
            pub fn new(_: &super::address_space::AddressSpace, user: u64, _: usize) -> Self { Self(user) }
        }
    }
}

// The kernel's lock type for that state, over the fixture's Mutex.
mod sync {
    pub(crate) type SpinLock<T> = crate::Mutex<T>;
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {{ let _ = format_args!($($arg)*); }};
}
pub use crate::debug as error;

// Keep the same poison-free signature as the short kernel metadata lock.
struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
    fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
}

/// No file here is opened through a mount.
pub struct MountHold;
impl MountHold {
    pub fn id(&self) -> usize { 0 }
}

mod fs {
    pub mod procfs {
        pub fn pids_of(_: Option<usize>) -> Result<(), u64> { Ok(()) }
    }
    #[path = NOTIFY_PATH]
    pub mod notify;
    pub mod permissions {
        pub struct Credentials { pub egid: super::attrs::Kgid }
        impl Credentials {
            pub fn current(_: bool) -> Result<Self, u64> { Ok(Self { egid: super::attrs::Kgid::ROOT }) }
            pub fn clears_set_id(&self) -> bool { true }
            pub fn may(&self, _: super::attrs::InodeAttrs, _: u32) -> bool { true }
            pub fn owns(&self, _: super::attrs::InodeAttrs) -> bool { true }
            pub fn has(&self, _: u32, _: crate::process::user_ns::Over) -> bool { false }
        }
    }
    /// The kernel's open file of a daemon, over a daemon in this process.
    pub mod ufs {
        use crate::ipc::{sleep_mutex::SleepMutex, wait::{wait_on, IpcDeadline, WaitEnd}};
        use crate::{syscall::{errno::*, synced::OnSignal}, task::waitqueue::WaitQueue, Mutex};
        use std::sync::Arc;
        #[allow(dead_code)]
        #[path = UFS_TABLE_PATH]
        pub mod table;
        use table::{Error, RequestTable};
        #[allow(dead_code)] // The fixture makes no file and lists no directory.
        #[path = UFS_FILE_PATH]
        pub mod file;
        #[allow(dead_code)]
        #[path = IO_SPLIT_PATH]
        mod io_split;
        pub mod path {
            use crate::{fs::{attrs::InodeAttrs, permissions::Credentials}, syscall::synced::OnSignal, DAEMON, SERVER};
            use ufs_abi::{payload::Attr, Op};
            pub fn request(_: u64, op: Op, _: u64, payload: &[u8]) -> Result<Vec<u8>, u64> {
                crate::assert_unlocked();
                DAEMON.with(|daemon| daemon.borrow_mut().serve(op, payload)).map_err(|error| error as u64)
            }
            /// Through the kernel's request table while the daemon is one that
            /// takes its time (`SERVER`).
            pub fn request_until(
                mount: u64, op: Op, node: u64, payload: &[u8], signal: OnSignal,
            ) -> Result<Vec<u8>, u64> {
                if SERVER.with_borrow(Option::is_none) {
                    return request(mount, op, node, payload);
                }
                super::call(mount, ufs_abi::Request { id: 0, op, node, payload }, signal)
            }
            pub fn attrs(attr: Attr) -> InodeAttrs { InodeAttrs::new(attr.mode, attr.uid, attr.gid) }
            pub fn getattr(_: u64, node: u64) -> Result<Attr, u64> {
                let size = DAEMON.with(|daemon| daemon.borrow().bytes.len() as u64);
                Ok(Attr { node, mode: 0o100600, nlink: 1, uid: 0, gid: 0, size, atime_ns: 0, mtime_ns: 0 })
            }
            pub fn getattr_open(mount: u64, node: u64, _: u64) -> Result<Attr, u64> { getattr(mount, node) }
            pub fn lookup(_: u64, _: u64, _: &[u8]) -> Result<Attr, u64> { unreachable!() }
            pub fn create(_: u64, _: u64, _: &[u8], _: u32, _: u32) -> Result<(Attr, u64), u64> { unreachable!() }
            pub fn parent_access(_: u64, _: u64, _: &Credentials, _: Option<u32>) -> Result<Attr, u64> { unreachable!() }
        }
        type Answer = Result<Vec<u8>, u64>;
        pub struct Mount { pub id: u64, pub(crate) state: Mutex<State>, callers: WaitQueue }
        pub(crate) struct State {
            dead: bool, detached: bool, releases: Option<Box<Release>>,
            pub requests: RequestTable<Vec<u8>, Arc<Pending>, Answer>,
        }
        impl State {
            fn expire(&mut self) {}
            fn ended(&self) -> bool { self.dead || self.detached }
        }
        fn now_ns() -> u64 { 0 }
        fn wait_held(_: &WaitQueue, _: u64, blocked: impl Fn() -> bool) -> WaitEnd {
            if blocked() { crate::Server::step(); }
            WaitEnd::Woken
        }
        fn get(_: u64) -> Result<Arc<Mount>, u64> {
            Ok(crate::SERVER.with_borrow(|server| server.as_ref().unwrap().mount.clone()))
        }
        // UFS_CALL
        /// The kernel's own `path::request`, which chooses what a signal ends.
        pub mod asks {
            use super::{call, ENOENT, OnSignal};
            use ufs_abi::{Op, Request};
            // UFS_REQUEST
        }
        pub fn mount(id: u64) -> Arc<Mount> {
            let state = State { dead: false, detached: false, releases: None, requests: RequestTable::new() };
            Arc::new(Mount { id, state: Mutex::new(state), callers: WaitQueue::new() })
        }
        impl Mount {
            fn defer(&self) {}
            fn wake(&self) {}
            fn mutation_gate(&self, _: u64) -> Result<Arc<file::Gate>, u64> { Ok(Arc::new(SleepMutex::new(()))) }
        }
        pub(crate) struct Pending { pub answer: Mutex<Option<Answer>> }
        #[allow(dead_code)]
        pub(crate) struct Release { bytes: Vec<u8>, pending: Arc<Pending>, next: Option<Box<Release>> }
        pub fn serving(id: u64) -> Result<Arc<Mount>, u64> { Ok(mount(id)) }
        pub fn may_write(_: u64) -> Result<(), u64> { Ok(()) }
    }
    pub mod errno {
        pub struct Errno(pub i32);
        impl From<Errno> for u64 {
            fn from(value: Errno) -> Self { value.0 as u64 }
        }
    }
    // The write arms check the inode flags through attrs::inode_flags; the
    // fixture uses only that part of the module.
    #[allow(dead_code)]
    #[path = INODE_ATTRS_PATH]
    pub mod attrs;
    // The lseek and vector arms match these.
    #[allow(dead_code)]
    pub mod devfs {
        #[derive(Clone, Copy)]
        pub enum DeviceType { Kmsg, Null, Rtc }
        impl DeviceType {
            pub fn seek(self, _: i32) -> Result<u64, i32> { unreachable!() }
            pub fn terminal(self) -> Option<()> { None }
        }
        pub struct Entry { pub name: &'static str, pub ino: u64, pub kind: u8 }
        /// /dev has `crate::NAMES`; the dots are not among its entries.
        pub fn directory_entries() -> Result<Vec<Entry>, u64> {
            crate::listing_begins();
            Ok(crate::NAMES[2..].iter().map(|name| Entry { name, ino: 1, kind: 0 }).collect())
        }
        pub mod kmsg {
            pub fn seek(_: &std::sync::atomic::AtomicU64, _: i64, _: i32) -> Result<u64, i32> { unreachable!() }
        }
        pub mod disk_file {
            #[derive(Debug)]
            pub struct DiskFile;
            impl DiskFile {
                pub fn write_synced(&self, _: &[u8], _: u32) -> Result<u64, u64> { unreachable!() }
                pub fn read_vectors(&self, _: usize, _: &mut crate::ipc::object::Deliver) -> Result<u64, u64> {
                    unreachable!()
                }
            }
            impl crate::ipc::object::IpcFile for DiskFile {
                fn as_any(&self) -> &dyn std::any::Any { self }
                fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) { unreachable!() }
            }
        }
    }
    pub mod vfs {
        pub use crate::Node as VNode;
        // A held name is what an open records for /proc; the fixture opens
        // by inode.
        pub mod held_names { pub struct HeldName; }
        pub mod attributes { pub struct AttributeChange; }
        // No file here has capabilities.
        pub mod capability {
            pub fn end(_: &super::VNode) -> Result<(), crate::fs::errno::Errno> { Ok(()) }
        }
        pub fn dense_region(size: u64, start: u64, data: bool) -> Result<u64, super::errno::Errno> {
            if start >= size {
                return Err(super::errno::Errno(6)); // ENXIO
            }
            Ok(if data { start } else { size })
        }
        pub trait ReadTarget { fn put(&mut self, bytes: &[u8]); }
        impl ReadTarget for &mut [u8] {
            fn put(&mut self, _: &[u8]) { unreachable!("no test blocks a small read") }
        }
        // The defaults are the kernel trait's.
        pub trait FileSystem {
            fn refuses_unchanged(&self) -> bool { true }
            /// The backend stores no inode flags, so the arms' flag check
            /// passes without a getattr.
            fn inode_flags(&self) -> u32 {
                0
            }
            fn write_checks_flags(&self) -> bool { false }
            fn sync_flags(&self) -> u32 { 0 }
            fn getattr(&self, ino: u64) -> Result<crate::Attrs, super::errno::Errno>;
            fn read(&self, node: &VNode, offset: u64, out: &mut [u8]) -> Result<usize, super::errno::Errno>;
            fn read_atime(&self, node: &VNode, off: u64, buf: &mut [u8], _atime: bool) -> Result<usize, super::errno::Errno> {
                self.read(node, off, buf)
            }
            fn read_pieces(
                &self, node: &VNode, off: u64, pieces: &mut [Vec<u8>], atime: bool,
            ) -> Result<usize, super::errno::Errno>;
            fn seek_region(&self, node: &VNode, start: u64, data: bool) -> Result<u64, super::errno::Errno> {
                dense_region(self.getattr(node.ino)?.size, start, data)
            }
            fn read_direct(
                &self, node: &VNode, offset: u64, target: &mut dyn ReadTarget,
            ) -> Option<Result<DirectRead, super::errno::Errno>>;
            fn write_from(&self, node: &VNode, req: WriteReq, input: WriteBytes<'_>) -> Result<WriteResult, WriteError>;
            fn fsync(&self, node: &VNode, data_only: bool) -> Result<(), super::errno::Errno>;
        }
        #[allow(dead_code)] // The fixture's backend copies whole requests.
        #[path = WRITE_BYTES_PATH]
        mod write_bytes;
        pub use write_bytes::{WriteBytes, WriteSource};
        pub mod file {
            pub struct OpenFile {
                pub fs: std::sync::Arc<crate::Backend>,
                pub node: std::sync::Arc<crate::Node>,
            }
            pub struct DirName<'a> { pub ino: u64, pub kind: u8, pub name: &'a [u8] }
            /// The position where a listing ended.
            #[derive(Clone, Copy, PartialEq, Eq)]
            pub struct ListingEnd(u64);
            pub struct Listed { pub next: u64, pub end: Option<ListingEnd> }
            #[allow(dead_code)] // Only the scalar fixture lists directories.
            impl OpenFile {
                pub fn new(fs: std::sync::Arc<crate::Backend>, node: std::sync::Arc<crate::Node>) -> Self {
                    Self { fs, node }
                }
                pub fn listed(&self) { crate::READS.with(|reads| reads.set(reads.get() + 1)) }
                /// A stored directory with `crate::NAMES`.
                pub fn dirent_names(
                    &self, start: u64, ended: Option<ListingEnd>,
                    emit: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, crate::fs::errno::Errno>,
                ) -> Result<Listed, crate::fs::errno::Errno> {
                    if ended == Some(ListingEnd(start)) {
                        return Ok(Listed { next: start, end: ended });
                    }
                    crate::SEARCHES.with(|searches| searches.set(searches.get() + 1));
                    crate::listing_begins();
                    for (at, name) in (0..).zip(crate::NAMES).skip(start as usize) {
                        if !emit(DirName { ino: 1, kind: 0, name: name.as_bytes() }, at + 1)? {
                            return Ok(Listed { next: at, end: None });
                        }
                    }
                    let end = crate::NAMES.len() as u64;
                    Ok(Listed { next: end, end: Some(ListingEnd(end)) })
                }
            }
        }
        #[derive(Clone, Copy)]
        pub enum WriteAt { Offset(u64), Append, AlignedAppend(u32) }
        #[derive(Clone, Copy)]
        pub struct WriteReq {
            pub at: WriteAt,
            pub limit: u64,
            pub clear_setid: bool,
        }
        pub struct WriteResult { pub offset: u64, pub bytes: usize }
        pub struct DirectRead { pub bytes: usize, pub blocked: bool }
        pub enum WriteError { FileSizeLimit }
        impl WriteError {
            pub fn errno(&self) -> super::errno::Errno { super::errno::Errno(27) }
        }
    }
}

mod ipc {
    use crate::syscall::errno;
    pub use fd::FdKind;
    pub mod pipe { pub const PIPE_BUF: usize = 4096; }
    #[allow(dead_code)] // The fixture has few kinds of object.
    #[path = OBJECT_PATH]
    pub mod object;
    #[allow(dead_code)]
    #[path = FD_FLAGS_PATH]
    pub mod fd_flags;
    /// Named by sendfile, which the fixture gives no file in memory.
    pub mod shmem {
        #[derive(Debug)]
        pub struct ShmFile;
        impl super::object::IpcFile for ShmFile {
            fn as_any(&self) -> &dyn std::any::Any { self }
            fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) { unreachable!() }
        }
        impl ShmFile {
            pub fn object(&self) -> &Self { self }
            pub fn size(&self) -> u64 { unreachable!() }
            pub(crate) fn position(&self) -> &super::sleep_mutex::SleepMutex<u64> { unreachable!() }
            pub fn write_entered(&self, _: &mut u64, _: &[u8]) -> Result<u64, u64> { unreachable!() }
        }
    }

    // SLEEP_MUTEX
    pub mod fd {
        use crate::fs::vfs::file::OpenFile;
        use super::super::{Arc, Mutex, DirectoryFile};
        pub mod status_flags {
            pub const O_APPEND: u32 = 0x400;
            pub const O_NONBLOCK: u32 = 0x800;
            pub const O_DIRECT: u32 = 0x1_0000;
        }

        #[allow(dead_code)] // The fixture only uses the open file and its cursor.
        // REGULAR_FILE

        #[derive(Clone)]
        #[allow(dead_code)]
        pub enum FdKind {
            // REGULAR_VARIANT
            Directory(Arc<Mutex<DirectoryFile>>),
            Ipc(Arc<dyn super::object::IpcFile>),
            Device(crate::fs::devfs::DeviceType),
            Socket(()),
            PipeRead(Arc<()>),
            PipeWrite(Arc<()>),
            FifoRead((), Arc<()>, Arc<()>),
            FifoWrite((), Arc<()>, Arc<()>),
            FifoReadWrite((), Arc<()>, Arc<()>),
            ProcfsFile(Arc<ProcfsFile>),
            ProcfsDirectory { path: String },
            DevfsDirectory,
            DevptsDirectory,
        }
        impl FdKind {
            pub fn try_snapshot(&self) -> Result<Self, i32> { Ok(self.clone()) }
        }
        /// Named by the seek and pread arms; the fixture opens none.
        pub struct ProcfsFile;
        impl ProcfsFile {
            pub fn seek(&self, _: i64, _: i32) -> Result<u64, u64> { unreachable!() }
        }
        /// The position from the start or from where it was.
        pub fn seek_from(position: u64, _: Option<u64>, offset: i64, whence: i32) -> Result<u64, u64> {
            Ok(if whence == 0 { 0 } else { position }.checked_add_signed(offset).unwrap())
        }

        pub struct OpenFileDescription {
            flags: std::sync::atomic::AtomicU32,
            /// The position of a /dev/kmsg reader and of a generated directory.
            pub stream_cursor: std::sync::atomic::AtomicU64,
            pub listing: crate::ipc::sleep_mutex::SleepMutex<()>,
        }
        impl OpenFileDescription {
            pub fn status_flags(&self) -> u32 { self.flags.load(std::sync::atomic::Ordering::Relaxed) }
            /// F_SETFL.
            pub fn set_status(&self, flags: u32) { self.flags.store(flags, std::sync::atomic::Ordering::Relaxed) }
        }

        #[derive(Clone)]
        pub struct FileDescriptor {
            pub kind: FdKind,
            pub description: Arc<OpenFileDescription>,
        }
        impl FileDescriptor {
            pub fn new(kind: FdKind, flags: u32) -> Self {
                let description = OpenFileDescription {
                    flags: flags.into(), stream_cursor: Default::default(), listing: crate::ipc::sleep_mutex::SleepMutex::new(()),
                };
                Self { kind, description: Arc::new(description) }
            }
            pub fn readable(&self) -> bool { true }
            pub fn writable(&self) -> bool { true }
            pub fn status_flags(&self) -> u32 { self.description.status_flags() }
            pub fn open_description(&self) -> Arc<OpenFileDescription> { self.description.clone() }
            pub fn with_status(&self, flags: u32) -> Result<Self, u64> { Ok(Self::new(self.kind.clone(), flags)) }
            /// No O_NOATIME and no read-only mount here.
            pub fn updates_atime(&self) -> bool { true }
            pub fn mount(&self) -> Option<&crate::MountHold> { None }
        }

        pub fn open(open: OpenFile, flags: u32) -> Result<FileDescriptor, crate::fs::errno::Errno> {
            use crate::fs::errno::Errno;
            use crate::fs::notify::{self, rules::{IN_CLOSE_NOWRITE, IN_CLOSE_WRITE}};
            const O_RDONLY: u32 = 0;
            // The fixture opens by inode, so the description holds no name.
            let name = None;
            let inode_num = open.node.ino;
            let mount_id = 0;
            let kind = {
                // CONSTRUCTOR
            };
            Ok(FileDescriptor::new(kind, flags))
        }
    }

    pub mod wait {
        #[allow(dead_code)]
        pub enum IpcDeadline { Never, Monotonic(u64) }
        #[allow(dead_code)]
        pub enum WaitEnd { Woken, TimedOut, Interrupted(u64) }

        #[allow(dead_code)]
        pub fn wait_on(
            q: &crate::task::waitqueue::WaitQueue,
            _: &IpcDeadline,
            blocked: impl FnOnce() -> bool,
        ) -> WaitEnd {
            crate::assert_unlocked();
            if crate::SERVER.with_borrow(Option::is_some) {
                return match blocked() {
                    true if crate::Server::signaled() => {
                        WaitEnd::Interrupted(crate::syscall::errno::RESTART_CALL as u64)
                    }
                    true => { crate::Server::step(); WaitEnd::Woken }
                    false => WaitEnd::Woken,
                };
            }
            let lock = q.state.lock();
            if blocked() {
                crate::send(crate::Event::Waiting);
                drop(q.wake.wait(lock).unwrap());
            }
            WaitEnd::Woken
        }
    }
}

/// No descriptor here is a device that takes a packet or a report whole.
mod net {
    pub mod tunnel { pub struct File; }
}
mod drivers {
    pub mod hidraw { pub struct File; }
}
mod task {
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> { Some(1) }
    }
    /// No thread here counts its calls.
    pub mod thread {
        pub struct Signals { pub usage: Usage }
        pub struct Usage { pub io: [std::sync::atomic::AtomicU64; 6] }
        pub fn current_thread_signals() -> Option<&'static Signals> { None }
    }
    pub mod waitqueue {
        #[allow(dead_code)]
        pub struct WaitQueue {
            pub state: crate::Mutex<()>,
            pub wake: std::sync::Condvar,
        }
        #[allow(dead_code)]
        impl WaitQueue {
            pub const fn new() -> Self {
                Self { state: crate::Mutex::new(()), wake: std::sync::Condvar::new() }
            }
            pub fn notify_all(&self) {
                let _lock = self.state.lock();
                self.wake.notify_all();
            }
        }
    }
}

use ipc::fd::{FdKind, FileDescriptor};

thread_local! {
    static DESCRIPTOR: RefCell<Option<FileDescriptor>> = const { RefCell::new(None) };
    static REPLACEMENT: RefCell<Option<FileDescriptor>> = const { RefCell::new(None) };
    static PM_LOCKED: Cell<bool> = const { Cell::new(false) };
    static EVENTS: RefCell<Option<SyncSender<Event>>> = const { RefCell::new(None) };
    /// While set, a direct read stops after this many bytes, at a page of the
    /// caller that needs the kernel buffer, and the file's size cannot be had.
    static BLOCKED: Cell<Option<usize>> = const { Cell::new(None) };
    /// Writes that reached the backend from this thread.
    static WRITES: Cell<usize> = const { Cell::new(0) };
}

fn assert_unlocked() { PM_LOCKED.with(|locked| assert!(!locked.get())); }

mod process {
    use super::*;
    pub mod capability { pub const FSETID: u32 = 4; }
    pub mod user_ns { pub enum Over { First } }
    pub mod limits {
        pub const FSIZE: usize = 1;
        pub struct Limit { pub soft: u64 }
        pub struct Limits;
        impl Limits { pub fn get(&self, _: usize) -> Limit { Limit { soft: u64::MAX } } }
    }
    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    pub struct ProcessId(u64);
    impl ProcessId {
        pub fn new(id: u64) -> Self { Self(id) }
        pub fn as_u64(self) -> u64 { self.0 }
    }
    pub struct ManagerGuard(Option<Process>);
    pub struct Process {
        pub fd_table: FdTable,
        pub cred: crate::fs::permissions::Credentials,
        pub limits: limits::Limits,
    }
    pub struct FdTable(FileDescriptor);
    impl FdTable {
        pub fn get(&self, _: i32) -> Option<&FileDescriptor> { Some(&self.0) }
    }
    impl Process {
        pub fn find_process_by_thread(&self, _: u64) -> Option<(u64, &Self)> { Some((1, self)) }
        #[allow(dead_code)]
        pub fn find_process_by_thread_mut(&mut self, _: u64) -> Option<(u64, &mut Self)> { Some((1, self)) }
    }
    impl std::ops::Deref for ManagerGuard {
        type Target = Option<Process>;
        fn deref(&self) -> &Self::Target { &self.0 }
    }
    impl std::ops::DerefMut for ManagerGuard {
        fn deref_mut(&mut self) -> &mut Self::Target { &mut self.0 }
    }
    impl Drop for ManagerGuard {
        fn drop(&mut self) { PM_LOCKED.with(|locked| locked.set(false)); }
    }
    pub fn manager() -> ManagerGuard {
        PM_LOCKED.with(|locked| assert!(!locked.replace(true)));
        ManagerGuard(Some(Process {
            fd_table: FdTable(DESCRIPTOR.with(|entry| entry.borrow().as_ref().unwrap().clone())),
            cred: crate::fs::permissions::Credentials::current(false).unwrap(),
            limits: limits::Limits,
        }))
    }
}

mod syscall {
    use super::*;
    #[allow(dead_code)] // This fixture uses only vector I/O staging.
    #[path = STAGING_PATH]
    mod staging;
    #[path = PLAIN_DATA_PATH]
    pub mod plain_data;
    #[path = IOVEC_RANGE_PATH]
    mod iovec_range;
    #[path = USER_BYTES_PATH]
    mod user_bytes;
    #[allow(dead_code)] // Exercise the implicit-offset entry points.
    #[path = IOVEC_PATH]
    pub mod iovec;
    pub mod metadata {
        use super::*;
        pub fn descriptor_entry(fd: i32) -> Result<FileDescriptor, u64> {
            assert_unlocked();
            if fd == INPUT {
                return SOURCE.with(|entry| entry.borrow().clone().ok_or(errno::EBADF as u64));
            }
            DESCRIPTOR.with(|entry| entry.borrow().clone().ok_or(errno::EBADF as u64))
        }
        /// The descriptor an I/O call uses; the fixture has no O_PATH ones.
        pub fn io_entry(fd: i32) -> Result<FileDescriptor, u64> {
            descriptor_entry(fd)
        }
    }
    #[path = SYNCED_PATH]
    pub mod synced;
    #[allow(dead_code)] // What only `splice` uses.
    #[path = SENDFILE_PATH]
    pub mod sendfile;
    pub fn fatal_signal_pending() -> bool { false }
    pub mod socket {
        pub fn socket_send_from(
            _: &(), _: usize, _: bool, _: impl FnMut(usize, &mut [u8]) -> Result<(), i32>,
        ) -> Result<usize, i32> { unreachable!() }
    }
    pub mod fifo_policy {
        pub fn creation_mode(_: u32, _: &crate::fs::permissions::Credentials, _: crate::fs::attrs::Kgid, _: bool) -> u32 { unreachable!() }
    }
    #[path = DIRECT_IO_PATH]
    pub mod direct_io;
    // The one device call here is readv(2) of the clock, which has one record.
    pub mod device_io {
        use super::iovec_range::{vector_prefix, IoVec};
        use crate::{fs::devfs::DeviceType, ipc::fd::FileDescriptor};
        pub(in crate::syscall) enum Target { Device(DeviceType) }
        thread_local!(pub static RECORDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        impl Target {
            pub(in crate::syscall) fn of(_: &FileDescriptor) -> Option<Self> { None }
            pub(in crate::syscall) fn access(&self, _: i64, _: bool) -> Result<(), u64> { unreachable!() }
            pub(in crate::syscall) fn write(
                &self, _: &FileDescriptor, _: u64, _: usize, _: impl Fn(std::ops::Range<usize>) -> Result<Vec<u8>, u64>,
            ) -> Result<u64, u64> { unreachable!() }
            pub(in crate::syscall) fn read(
                &self, _: &FileDescriptor, _: u64, vectors: &[IoVec], len: usize,
            ) -> Result<u64, u64> {
                let Self::Device(DeviceType::Rtc) = self else { unreachable!() };
                assert_eq!(RECORDS.replace(RECORDS.get() - 1), 1, "a second read would wait");
                for (address, span) in vector_prefix(vectors, len.min(8)) {
                    unsafe { core::ptr::copy(b"\x90\x01\0\0\0\0\0\x07"[span.clone()].as_ptr(), address as *mut u8, span.len()) };
                }
                Ok(len.min(8) as u64)
            }
        }
        pub(in crate::syscall) fn deliver(_: &[IoVec], _: &[u8]) -> Result<u64, u64> { unreachable!() }
        pub(in crate::syscall) fn write(_: DeviceType, _: &[u8]) -> Result<u64, u64> { unreachable!() }
    }
    pub mod fs {
        pub const SEEK_DATA: i32 = crate::SEEK_DATA;
        pub const SEEK_HOLE: i32 = crate::SEEK_HOLE;
        pub const O_CREAT: u32 = 0o100;
        pub const O_EXCL: u32 = 0o200;
        pub const O_TRUNC: u32 = 0o1000;
        pub const O_DIRECTORY: u32 = 0o200000;
        pub const O_NOATIME: u32 = 0o1000000;
        #[allow(dead_code)] // No call here is stat(2).
        pub struct Stat { pub st_dev: u64, pub st_ino: u64, pub st_mode: u32 }
        pub fn touch_fifo(_: &(), _: bool) { unreachable!() }
    }
    pub mod blocking_io {
        use super::*;
        pub fn write_pipe(_: &(), _: &[u8], _: usize, _: bool) -> SyscallResult { unreachable!() }
        pub fn wait_for_room(_: &(), _: bool) -> Result<usize, i32> { unreachable!() }
    }
    pub mod userptr {
        use super::*;
        pub fn copy_from_user<T: Copy>(source: *const T) -> Result<T, u64> {
            assert_unlocked();
            Ok(unsafe { source.read_unaligned() })
        }
        pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
            assert_unlocked();
            unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst, len) };
            Ok(())
        }
        pub fn copy_to_user<T: Copy>(target: *mut T, value: &T) -> Result<(), u64> {
            write_user_bytes(target as u64, value as *const T as *const u8, size_of::<T>())
        }
        pub fn write_user_prefix(dst: u64, src: *const u8, len: usize) -> usize {
            crate::copy_to_user(dst, src as u64, len).unwrap();
            len
        }
        pub fn write_user_bytes(dst: u64, src: *const u8, len: usize) -> Result<(), u64> {
            crate::copy_to_user(dst, src as u64, len).map_err(|()| errno::EFAULT as u64)
        }
    }
    #[allow(dead_code)]
    #[path = ERRNO_PATH]
    pub mod errno;
    pub mod resource {
        pub fn current_fsize() -> u64 { u64::MAX }
        pub fn write_length(_: u64, count: usize, _: u64) -> Result<usize, u64> { Ok(count) }
        pub fn signal_fsize() { crate::assert_unlocked(); }
    }
    pub mod handlers {
        use super::*;
        pub(crate) use crate::regular_read;
        use crate::ipc::fd::FileDescriptor;
        pub fn read_vector(_: Option<&FileDescriptor>, _: u64, buf: u64, count: u64, _: bool) -> SyscallResult {
            calls::read(buf, count)
        }
        pub fn write_vector(entry: Option<&FileDescriptor>, _: u64, buf: u64, count: u64, _: bool) -> SyscallResult {
            let data = unsafe { std::slice::from_raw_parts(buf as *const u8, count as usize) };
            calls::write(entry.unwrap(), data)
        }
        pub fn validate_fd_for_degenerate_transfer(_: i32, _: bool) -> Result<(), u64> {
            unreachable!("each fixture transfer has at least one byte")
        }
        pub fn allows_empty_transfer(_: &crate::ipc::fd::FileDescriptor, _: bool) -> Result<(), u64> {
            unreachable!("each fixture transfer has at least one byte")
        }
        pub fn pread_generated<E>(
            _: &crate::ipc::fd::ProcfsFile, _: usize, _: usize, _: impl FnMut(usize, &[u8]) -> Result<(), E>,
        ) -> Result<u64, u64> {
            unreachable!()
        }
        // FILE_HANDLERS
    }
    pub mod calls {
        use super::super::*;
        use crate::fs::notify::{rules::IN_ACCESS, Acted};
        use crate::fs::vfs::FileSystem;
        use std::sync::atomic::{AtomicU64, Ordering};

        // READ_FILE_AT

        pub fn read(buf_ptr: u64, count: u64) -> SyscallResult {
            let manager_guard = crate::process::manager();
            let fd_entry = manager_guard.as_ref().unwrap().fd_table.get(3).unwrap();
            match &fd_entry.kind {
                FdKind::RegularFile(file_ref) => {
                    // READ_ARM
                _ => unreachable!(),
            }
        }

        pub fn write(entry: &FileDescriptor, buffer: &[u8]) -> SyscallResult {
            let FdKind::RegularFile(file) = &entry.kind else { unreachable!() };
            match super::handlers::write_regular_file(file, &entry.description, true, u64::MAX, buffer.into(), true) {
                Ok(bytes) => SyscallResult::Ok(bytes),
                Err(error) => SyscallResult::Err(error),
            }
        }

        // LSEEK
        // NEXT_ENTRY
        // GETDENTS

        fn node_kind_to_dt(kind: u8) -> u8 { kind }
        /// The two other generated listings read, list, and move the cookie as /dev's does.
        fn handle_devpts_getdents64(cookie: &AtomicU64, dirp: u64, len: usize) -> SyscallResult {
            handle_devfs_getdents64(cookie, dirp, len)
        }
        fn handle_procfs_getdents64(cookie: &AtomicU64, dirp: u64, len: usize, _: &str, _: &()) -> SyscallResult {
            handle_devfs_getdents64(cookie, dirp, len)
        }
    }
}

fn copy_to_user(dst: u64, src: u64, len: usize) -> Result<(), ()> {
    assert_unlocked();
    // The caller passes its live output slice, and regular_read owns the source.
    unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
    // Reuse the fd as soon as the first destination receives its bytes.
    if let Some(entry) = REPLACEMENT.with(|slot| slot.take()) {
        DESCRIPTOR.with(|slot| slot.replace(Some(entry)));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum SyscallResult { Ok(u64), Err(u64) }

const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;
const SEEK_END: i32 = 2;
const SEEK_DATA: i32 = 3;
const SEEK_HOLE: i32 = 4;
const O_PATH: u32 = 0x0020_0000;
struct DirectoryFile { open: fs::vfs::file::OpenFile, position: u64, ended: Option<fs::vfs::file::ListingEnd> }
const DT_DIR: u8 = 4;

const NAMES: [&str; 5] = [".", "..", "a", "b", "c"];
thread_local! {
    /// Where the thread's next listing says that it has read its position, and waits.
    static LISTING: RefCell<Option<(SyncSender<()>, Receiver<()>)>> = const { RefCell::new(None) };
    /// The thread's listings that searched the directory, and those that counted as a read of it.
    static SEARCHES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static READS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
fn listing_begins() {
    assert_unlocked();
    if let Some((begun, resume)) = LISTING.with(|slot| slot.take()) {
        begun.send(()).unwrap();
        receive(&resume);
    }
}

pub struct Node { ino: u64, filesystem: Cached }
impl Node {
    fn new(ino: u64) -> Self { Self { ino, filesystem: Cached } }
}
/// The stored files' filesystem as their node has it.
struct Cached;
impl Cached {
    fn advise_dontneed(&self, _: &Node, _: u64, _: u64) {}
}
thread_local! {
    /// The pages that were last written back.
    static SETTLED: RefCell<std::ops::Range<u64>> = const { RefCell::new(0..0) };
    /// Whether the disk fails to give the attributes of a stored file.
    static UNREADABLE: Cell<bool> = const { Cell::new(false) };
    /// What the flush that fails says.
    static FLUSH_ERROR: Cell<i32> = const { Cell::new(syscall::errno::EIO) };
    /// What another process appends to a stored file as soon as its size was asked for.
    static GROWS: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
pub struct Attrs { size: u64, pub flags: u32 }
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pause { Read, Append }

struct Backend {
    bytes: Mutex<Vec<u8>>,
    pause: Mutex<Option<Pause>>,
    entered: SyncSender<()>,
    resume: Mutex<Receiver<()>>,
}

impl Backend {
    fn stop_after(&self, operation: Pause) {
        let mut pause = self.pause.lock();
        if *pause == Some(operation) {
            *pause = None;
            drop(pause);
            self.entered.send(()).unwrap();
            receive(&self.resume.lock());
        }
    }

    fn getattr(&self, _: u64) -> Result<Attrs, fs::errno::Errno> {
        assert_unlocked();
        if BLOCKED.get().is_some() {
            return Err(fs::errno::Errno(syscall::errno::ENOMEM));
        }
        if UNREADABLE.get() {
            return Err(fs::errno::Errno(syscall::errno::EIO));
        }
        let mut bytes = self.bytes.lock();
        let size = bytes.len() as u64;
        bytes.append(&mut GROWS.take());
        Ok(Attrs { size, flags: 0 })
    }

    fn read(&self, _: &Node, offset: u64, out: &mut [u8]) -> Result<usize, fs::errno::Errno> {
        assert_unlocked();
        let bytes = self.bytes.lock();
        let start = (offset as usize).min(bytes.len());
        let count = out.len().min(bytes.len() - start);
        out[..count].copy_from_slice(&bytes[start..start + count]);
        drop(bytes);
        self.stop_after(Pause::Read);
        Ok(count)
    }

    fn read_atime(&self, node: &Node, offset: u64, out: &mut [u8], _: bool) -> Result<usize, fs::errno::Errno> {
        self.read(node, offset, out)
    }

    fn write(&self, _: &Node, req: fs::vfs::WriteReq, input: fs::vfs::WriteBytes<'_>) -> Result<fs::vfs::WriteResult, fs::vfs::WriteError> {
        use fs::vfs::{WriteAt, WriteError, WriteResult};

        assert_unlocked();
        WRITES.set(WRITES.get() + 1);
        assert!(req.clear_setid);
        let mut bytes = self.bytes.lock();
        let offset = match req.at {
            WriteAt::Offset(at) => at,
            WriteAt::Append => bytes.len() as u64,
            WriteAt::AlignedAppend(unit) => {
                assert!(bytes.len().is_multiple_of(unit as usize));
                bytes.len() as u64
            }
        };
        if offset >= req.limit {
            return Err(WriteError::FileSizeLimit);
        }
        let end = offset as usize + input.len();
        if end > bytes.len() {
            bytes.resize(end, 0);
        }
        input.copy_to(0, &mut bytes[offset as usize..end]);
        Media::wrote(offset as usize, input.len());
        drop(bytes);
        self.stop_after(Pause::Append);
        Ok(WriteResult { offset, bytes: input.len() })
    }
}

/// The descriptor that sendfile reads from; any other is `DESCRIPTOR`.
const INPUT: i32 = 4;
thread_local! {
    static SOURCE: RefCell<Option<FileDescriptor>> = const { RefCell::new(None) };
    static MEDIA: RefCell<Media> = const { RefCell::new(Media { cached: 0..0, bad: None, flushes: 0 }) };
    static DAEMON: RefCell<Daemon> = const { RefCell::new(Daemon { bytes: Vec::new(), syncs: false, room: usize::MAX }) };
    static SERVER: RefCell<Option<Server>> = const { RefCell::new(None) };
    /// What another thread sets the flags of `DESCRIPTOR` to while a write runs.
    static SETS_FLAGS: Cell<Option<u32>> = const { Cell::new(None) };
}

/// `DAEMON` as a process of its own, which goes on by one step while a caller
/// waits: it takes a request, or answers the one that it has, also when nobody
/// waits for that any more. One step, `signal_at`, is a signal for the caller
/// instead.
struct Server {
    mount: Arc<fs::ufs::Mount>,
    has: Option<(u64, Vec<u8>)>,
    signal_at: usize,
    steps: usize,
    signaled: bool,
    /// The bytes of all writes that it was asked for.
    put: usize,
    /// How many requests it answered.
    served: usize,
}

impl Server {
    fn start(signal_at: usize) {
        let mount = fs::ufs::mount(1);
        SERVER.set(Some(Self { mount, has: None, signal_at, steps: 0, signaled: false, put: 0, served: 0 }));
    }
    fn signaled() -> bool { SERVER.with_borrow(|server| server.as_ref().unwrap().signaled) }
    fn step() {
        SERVER.with_borrow_mut(|server| {
            let server = server.as_mut().unwrap();
            server.steps += 1;
            if server.steps == server.signal_at {
                server.signaled = true;
                return;
            }
            let mut state = server.mount.state.lock();
            let Some((id, bytes)) = server.has.take() else {
                server.has = state.requests.take_next();
                assert!(server.has.is_some(), "a caller waits for nothing");
                return;
            };
            let request = ufs_abi::Request::decode(&bytes).unwrap();
            server.served += 1;
            if request.op == ufs_abi::Op::Write {
                server.put += request.payload.len() - 16;
            }
            let answer = DAEMON.with_borrow_mut(|daemon| daemon.serve(request.op, request.payload));
            if let Some((caller, Ok(answer))) = state.requests.complete(id, answer.map_err(|error| error as u64)) {
                *caller.answer.lock() = Some(answer);
            }
        })
    }
}

/// The disk below this thread's files. The flush that has the byte `bad` to
/// move out of the disk's cache fails, once.
struct Media { cached: std::ops::Range<usize>, bad: Option<usize>, flushes: u32 }

impl Media {
    fn wrote(at: usize, len: usize) {
        if let Some(flags) = SETS_FLAGS.take() {
            DESCRIPTOR.with_borrow(|entry| entry.as_ref().unwrap().description.set_status(flags));
        }
        MEDIA.with_borrow_mut(|media| {
            let start = if media.cached.is_empty() { at } else { media.cached.start.min(at) };
            media.cached = start..media.cached.end.max(at + len);
        });
    }
    fn flush() -> Result<(), i32> {
        MEDIA.with_borrow_mut(|media| {
            media.flushes += 1;
            let cached = std::mem::replace(&mut media.cached, 0..0);
            match media.bad.take_if(|bad| cached.contains(bad)) {
                Some(_) => Err(FLUSH_ERROR.get()),
                None => Ok(()),
            }
        })
    }
}

/// A process that serves one file. With `syncs` it answers a write when the
/// bytes are on its disk, so that a failed sync is the write's error, though
/// the file has the bytes. It has `room` for that many.
struct Daemon { bytes: Vec<u8>, syncs: bool, room: usize }

impl Daemon {
    fn serve(&mut self, op: ufs_abi::Op, payload: &[u8]) -> Result<Vec<u8>, i32> {
        match op {
            ufs_abi::Op::Open => Ok(7u64.to_le_bytes().to_vec()),
            ufs_abi::Op::Fsync => Media::flush().map(|()| Vec::new()),
            ufs_abi::Op::Write => {
                let at = u64::from_le_bytes(payload[8..16].try_into().unwrap()) as usize;
                let bytes = &payload[16..];
                if at + bytes.len() > self.room {
                    return Err(syscall::errno::ENOSPC);
                }
                self.bytes.resize(self.bytes.len().max(at + bytes.len()), 0);
                self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
                Media::wrote(at, bytes.len());
                if self.syncs {
                    Media::flush()?;
                }
                Ok((bytes.len() as u32).to_le_bytes().to_vec())
            }
            // The names that a test changes are only counted (`Server::served`).
            _ => Ok(Vec::new()),
        }
    }
}

impl fs::vfs::FileSystem for Backend {
    fn fsync(&self, _: &Node, _: bool) -> Result<(), fs::errno::Errno> {
        assert_unlocked();
        Media::flush().map_err(fs::errno::Errno)
    }
    fn getattr(&self, ino: u64) -> Result<Attrs, fs::errno::Errno> {
        self.getattr(ino)
    }
    fn read(&self, node: &Node, offset: u64, out: &mut [u8]) -> Result<usize, fs::errno::Errno> {
        self.read(node, offset, out)
    }
    /// All the pieces in one hold of the file, as the kernel's backends.
    fn read_pieces(&self, _: &Node, offset: u64, pieces: &mut [Vec<u8>], _: bool) -> Result<usize, fs::errno::Errno> {
        assert_unlocked();
        let bytes = self.bytes.lock();
        let rest = &bytes[(offset as usize).min(bytes.len())..];
        let mut done = 0;
        for piece in pieces {
            let count = piece.len().min(rest.len() - done);
            piece[..count].copy_from_slice(&rest[done..done + count]);
            done += count;
        }
        drop(bytes);
        self.stop_after(Pause::Read);
        Ok(done)
    }
    /// This backend reads only through the kernel buffer, but for `BLOCKED`.
    fn read_direct(
        &self, _: &Node, offset: u64, target: &mut dyn fs::vfs::ReadTarget,
    ) -> Option<Result<fs::vfs::DirectRead, fs::errno::Errno>> {
        let bytes = BLOCKED.get()?;
        target.put(&self.bytes.lock()[offset as usize..][..bytes]);
        Some(Ok(fs::vfs::DirectRead { bytes, blocked: true }))
    }
    fn write_from(&self, node: &Node, req: fs::vfs::WriteReq, input: fs::vfs::WriteBytes<'_>) -> Result<fs::vfs::WriteResult, fs::vfs::WriteError> {
        self.write(node, req, input)
    }
}

fn independent_open(entry: &FileDescriptor) -> FileDescriptor {
    let FdKind::RegularFile(file) = &entry.kind else { unreachable!() };
    ipc::fd::open(
        fs::vfs::file::OpenFile { fs: file.open.fs.clone(), node: file.open.node.clone() },
        entry.status_flags(),
    ).ok().unwrap()
}

fn receive<T>(channel: &Receiver<T>) -> T {
    channel.recv_timeout(Duration::from_secs(5)).expect("interleaving stalled")
}

enum Event { Waiting, Done }
fn send(event: Event) {
    EVENTS.with(|slot| {
        if let Some(sender) = slot.borrow().as_ref() {
            sender.send(event).unwrap();
        }
    });
}

fn interleave<A: Send, B: Send>(
    bytes: &[u8],
    pause: Pause,
    first: impl FnOnce(&FileDescriptor) -> A + Send,
    second: impl FnOnce(&FileDescriptor) -> B + Send,
) -> (A, B, Vec<u8>, SyscallResult) {
    let (entered, paused) = mpsc::sync_channel(1);
    let (resume, ready) = mpsc::sync_channel(1);
    let fs = Arc::new(Backend {
        bytes: Mutex::new(bytes.to_vec()),
        pause: Mutex::new(Some(pause)),
        entered,
        resume: Mutex::new(ready),
    });
    let entry = ipc::fd::open(
        fs::vfs::file::OpenFile { fs: fs.clone(), node: Arc::new(Node::new(1)) },
        ipc::fd::status_flags::O_APPEND,
    ).ok().unwrap();
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            DESCRIPTOR.with(|slot| slot.replace(Some(entry.clone())));
            first(&entry)
        });
        receive(&paused);
        let (events, contender) = mpsc::sync_channel(4);
        let entry = &entry;
        let b = scope.spawn(move || {
            DESCRIPTOR.with(|slot| slot.replace(Some(entry.clone())));
            EVENTS.with(|slot| slot.replace(Some(events)));
            let result = second(entry);
            send(Event::Done);
            result
        });
        // The old operation completes here. The gated one has to park first.
        let _ = receive(&contender);
        resume.send(()).unwrap();
        (a.join().unwrap(), b.join().unwrap())
    });
    DESCRIPTOR.with(|slot| slot.replace(Some(entry)));
    let position = syscall::calls::sys_lseek(3, 0, SEEK_CUR);
    let bytes = fs.bytes.lock().clone();
    (a, b, bytes, position)
}

fn read(_: &FileDescriptor) -> (SyscallResult, [u8; 4]) {
    let mut bytes = [0; 4];
    let result = syscall::calls::read(bytes.as_mut_ptr() as u64, bytes.len() as u64);
    (result, bytes)
}

#[test]
fn two_readers_get_disjoint_ranges() {
    let (a, b, _, position) = interleave(b"abcdefgh", Pause::Read, read, read);
    assert_eq!(a, (SyscallResult::Ok(4), *b"abcd"));
    assert_eq!(b, (SyscallResult::Ok(4), *b"efgh"));
    assert_eq!(position, SyscallResult::Ok(8));
}

#[test]
fn appenders_never_overlap_and_the_shared_cursor_ends_at_eof() {
    let (a, b, bytes, position) = interleave(
        b"start", Pause::Append,
        |entry| syscall::calls::write(entry, b"AA"),
        |entry| syscall::calls::write(entry, b"bbb"),
    );
    assert_eq!(a, SyscallResult::Ok(2));
    assert_eq!(b, SyscallResult::Ok(3));
    assert_eq!(bytes, b"startAAbbb");
    assert_eq!(position, SyscallResult::Ok(10));
}

#[test]
fn relative_seek_during_read_has_a_serial_result() {
    let (read, seek, _, position) = interleave(
        b"abcdefgh", Pause::Read, read, |_| syscall::calls::sys_lseek(3, 2, SEEK_CUR),
    );
    // This read already transferred abcd. If the relative seek had happened
    // first, the read would have started at c. Therefore it must see offset 4.
    assert_eq!(read, (SyscallResult::Ok(4), *b"abcd"));
    assert_eq!(seek, SyscallResult::Ok(6));
    assert_eq!(position, SyscallResult::Ok(6));
}

/// Bytes that a direct copy delivered are the result of the read, and move the
/// offset, also when the size that the rest needs cannot be had: with an error
/// instead, the next read would repeat them.
#[test]
fn an_error_after_a_direct_copy_reports_the_bytes_that_it_delivered() {
    let bytes: Vec<u8> = (0..200).collect();
    let fs = Arc::new(Backend {
        bytes: Mutex::new(bytes.clone()),
        pause: Mutex::new(None),
        entered: mpsc::sync_channel(0).0,
        resume: Mutex::new(mpsc::sync_channel(0).1),
    });
    let entry = ipc::fd::open(fs::vfs::file::OpenFile { fs, node: Arc::new(Node::new(1)) }, 0).ok().unwrap();
    DESCRIPTOR.with(|slot| slot.replace(Some(entry)));
    let mut buffer = [0u8; 200];
    let mut read = |at: usize| syscall::calls::read(buffer[at..].as_mut_ptr() as u64, 200);
    BLOCKED.set(Some(100));
    assert_eq!(read(0), SyscallResult::Ok(100));
    assert_eq!(syscall::calls::sys_lseek(3, 0, SEEK_CUR), SyscallResult::Ok(100));
    // The next one reports the error, and moves nothing.
    BLOCKED.set(Some(0));
    assert_eq!(read(100), SyscallResult::Err(syscall::errno::ENOMEM as u64));
    BLOCKED.set(None);
    assert_eq!(read(100), SyscallResult::Ok(100));
    assert_eq!(buffer[..], bytes);
}

#[test]
fn vector_read_keeps_one_file_and_advances_only_its_cursor() {
    let open = |bytes: &[u8], ino| {
        let fs = Arc::new(Backend {
            bytes: Mutex::new(bytes.to_vec()),
            pause: Mutex::new(None),
            entered: mpsc::sync_channel(0).0,
            resume: Mutex::new(mpsc::sync_channel(0).1),
        });
        ipc::fd::open(fs::vfs::file::OpenFile { fs, node: Arc::new(Node::new(ino)) }, 0).ok().unwrap()
    };
    let original = open(b"abcd", 1);
    DESCRIPTOR.with(|slot| slot.replace(Some(original.clone())));
    REPLACEMENT.with(|slot| slot.replace(Some(open(b"WXYZ", 2))));

    let mut a = [0; 2];
    let mut b = [0; 2];
    let vectors = [
        UserVector { base: a.as_mut_ptr() as u64, len: 2 },
        UserVector { base: b.as_mut_ptr() as u64, len: 2 },
    ];
    assert_eq!(syscall::iovec::sys_readv(3, vectors.as_ptr() as u64, 2), SyscallResult::Ok(4));
    assert_eq!((a, b), (*b"ab", *b"cd"));
    assert_eq!(syscall::calls::sys_lseek(3, 0, SEEK_CUR), SyscallResult::Ok(0));
    DESCRIPTOR.with(|slot| slot.replace(Some(original)));
    assert_eq!(syscall::calls::sys_lseek(3, 0, SEEK_CUR), SyscallResult::Ok(4));
}

fn stored_directory() -> FdKind {
    let fs = Arc::new(Backend {
        bytes: Mutex::new(Vec::new()),
        pause: Mutex::new(None),
        entered: mpsc::sync_channel(0).0,
        resume: Mutex::new(mpsc::sync_channel(0).1),
    });
    let open = fs::vfs::file::OpenFile { fs, node: Arc::new(Node::new(1)) };
    FdKind::Directory(Arc::new(Mutex::new(DirectoryFile { open, position: 0, ended: None })))
}

/// getdents(2): EINVAL when the buffer is too small for the next entry, the
/// entries that fit when there are any, and 0 only when none is left.
#[test]
fn a_listing_without_room_for_the_next_entry_is_an_error_and_not_the_end() {
    const EINVAL: SyscallResult = SyscallResult::Err(syscall::errno::EINVAL as u64);
    let kinds: [fn() -> FdKind; 4] = [
        stored_directory,
        || FdKind::ProcfsDirectory { path: "/proc/net".into() },
        || FdKind::DevfsDirectory,
        || FdKind::DevptsDirectory,
    ];
    for (which, kind) in kinds.iter().enumerate() {
        DESCRIPTOR.with(|slot| slot.replace(Some(FileDescriptor::new(kind(), 0))));
        let mut bytes = [0u8; 48];
        let mut list = |room| syscall::calls::sys_getdents64(3, bytes.as_mut_ptr() as u64, room);
        for at in 0..NAMES.len() as u64 {
            assert_eq!(list(23), EINVAL, "kind {which}, entry {at}");
            assert_eq!(syscall::calls::sys_lseek(3, 0, SEEK_CUR), SyscallResult::Ok(at));
            assert_eq!(list(47), SyscallResult::Ok(24));
        }
        assert_eq!(list(23), SyscallResult::Ok(0));
    }
}

/// The names of one getdents64 call with room for two of `NAMES`.
fn list_two() -> Vec<String> {
    let mut bytes = [0u8; 48];
    let SyscallResult::Ok(count) = syscall::calls::sys_getdents64(3, bytes.as_mut_ptr() as u64, 48) else {
        panic!("getdents64 failed")
    };
    bytes[..count as usize].chunks(24)
        .map(|record| record[19..].split(|&byte| byte == 0).next().unwrap())
        .map(|name| String::from_utf8(name.to_vec()).unwrap())
        .collect()
}

/// Each getdents64 call is a read of a stored directory, for its access time:
/// also one that finds nothing more, and one that need not search for that.
#[test]
fn each_listing_of_a_stored_directory_is_a_read() {
    DESCRIPTOR.with(|slot| slot.replace(Some(FileDescriptor::new(stored_directory(), 0))));
    let calls: [(&[&str], u32); 5] = [(&[".", ".."], 1), (&["a", "b"], 2), (&["c"], 3), (&[], 3), (&[], 3)];
    for (reads, (names, searches)) in (1..).zip(calls) {
        assert_eq!(list_two(), names);
        assert_eq!((SEARCHES.with(|count| count.get()), READS.with(|count| count.get())), (searches, reads));
    }
}

/// getdents64 calls and seeks through descriptors that dup made follow one
/// another: each call gets entries of its own, and none undoes another's move.
#[test]
fn listings_of_a_duplicated_directory_follow_one_another() {
    let kinds: [fn() -> FdKind; 4] = [
        stored_directory,
        || FdKind::ProcfsDirectory { path: "/proc".into() },
        || FdKind::DevfsDirectory,
        || FdKind::DevptsDirectory,
    ];
    // While one call lists the first two, a second does `other`, which ends with `at`.
    let overlap = |kind: FdKind, other: fn() -> Vec<String>, at: u64| {
        let entry = FileDescriptor::new(kind, 0);
        let (begun, paused) = mpsc::sync_channel(1);
        let (resume, ready) = mpsc::sync_channel(1);
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                DESCRIPTOR.with(|slot| slot.replace(Some(entry.clone())));
                LISTING.with(|slot| slot.replace(Some((begun, ready))));
                list_two()
            });
            receive(&paused);
            let (events, contender) = mpsc::sync_channel(4);
            let entry = &entry;
            let second = scope.spawn(move || {
                DESCRIPTOR.with(|slot| slot.replace(Some(entry.clone())));
                EVENTS.with(|slot| slot.replace(Some(events)));
                let names = other();
                send(Event::Done);
                names
            });
            let _ = receive(&contender);
            resume.send(()).unwrap();
            (first.join().unwrap(), second.join().unwrap())
        });
        DESCRIPTOR.with(|slot| slot.replace(Some(entry)));
        assert_eq!(first, [".", ".."]);
        assert_eq!(syscall::calls::sys_lseek(3, 0, SEEK_CUR), SyscallResult::Ok(at));
        second
    };
    for kind in kinds {
        assert_eq!(overlap(kind(), list_two, 4), ["a", "b"]);
        let seek = || vec![format!("{:?}", syscall::calls::sys_lseek(3, 1, SEEK_CUR))];
        assert_eq!(overlap(kind(), seek, 3), ["Ok(3)"]);
    }
}

/// lseek(2): a duplicate has the original's position, of a generated directory too.
#[test]
fn seeking_a_duplicated_virtual_directory_moves_the_original() {
    use std::sync::atomic::Ordering::Relaxed;
    for kind in [FdKind::ProcfsDirectory { path: String::new() }, FdKind::DevfsDirectory, FdKind::DevptsDirectory] {
        let original = FileDescriptor::new(kind, 0);
        original.description.stream_cursor.store(9, Relaxed);
        DESCRIPTOR.with(|slot| slot.replace(Some(original.clone())));
        assert_eq!(syscall::calls::sys_lseek(3, 0, SEEK_CUR), SyscallResult::Ok(9));
        assert_eq!(syscall::calls::sys_lseek(3, 0, SEEK_SET), SyscallResult::Ok(0));
        assert_eq!(original.description.stream_cursor.load(Relaxed), 0);
    }
}

/// rtc(4): a read gives one long. Its bytes go to the buffers in turn, and the buffers
/// after the first do not each wait for another interrupt.
#[test]
fn vector_read_of_the_clock_takes_one_record() {
    use syscall::device_io::RECORDS;
    let clock = FileDescriptor::new(FdKind::Device(fs::devfs::DeviceType::Rtc), 0);
    DESCRIPTOR.with(|slot| slot.replace(Some(clock)));
    let mut a = [0u8; 4];
    let mut b = [0u8; 4];
    let vectors = [
        UserVector { base: a.as_mut_ptr() as u64, len: 4 },
        UserVector { base: b.as_mut_ptr() as u64, len: 4 },
    ];
    RECORDS.set(1);
    assert_eq!(syscall::iovec::sys_readv(3, vectors.as_ptr() as u64, 2), SyscallResult::Ok(8));
    assert_eq!((a, b, RECORDS.get()), ([0x90, 1, 0, 0], [0, 0, 0, 7], 0));
    let none = [UserVector { base: 0, len: 0 }];
    assert_eq!(syscall::iovec::sys_readv(3, none.as_ptr() as u64, 1), SyscallResult::Ok(0));
}

#[test]
fn vector_append_is_one_record_across_independent_opens() {
    let (a, b, bytes, position) = interleave(
        b"start", Pause::Append,
        |_| {
            let vectors = [
                UserVector { base: b"A".as_ptr() as u64, len: 1 },
                UserVector { base: b"B".as_ptr() as u64, len: 1 },
            ];
            syscall::iovec::sys_writev(3, vectors.as_ptr() as u64, 2)
        },
        |entry| syscall::calls::write(&independent_open(entry), b"bbb"),
    );
    assert_eq!(a, SyscallResult::Ok(2));
    assert_eq!(b, SyscallResult::Ok(3));
    assert_eq!(bytes, b"startABbbb");
    assert_eq!(position, SyscallResult::Ok(7));
}

/// Defect: a transfer that needs a kernel buffer of its size (#3044), or an
/// append that becomes several records because it goes without one.
#[test]
fn vector_large_transfers_need_no_buffer_of_their_size() {
    const LEN: usize = 4 << 20;
    let fs = Arc::new(Backend {
        bytes: Mutex::new(Vec::with_capacity(LEN + 5)),
        pause: Mutex::new(None),
        entered: mpsc::sync_channel(0).0,
        resume: Mutex::new(mpsc::sync_channel(0).1),
    });
    fs.bytes.lock().extend_from_slice(b"start");
    let entry = ipc::fd::open(
        fs::vfs::file::OpenFile { fs, node: Arc::new(Node::new(1)) }, ipc::fd::status_flags::O_APPEND,
    ).ok().unwrap();
    DESCRIPTOR.with(|slot| slot.replace(Some(entry)));
    let data: Vec<u8> = (0..LEN).map(|at| (at % 251) as u8).collect();
    let mut back = vec![0u8; LEN];
    let split = |base: u64| [
        UserVector { base, len: 100_001 },
        UserVector { base: base + 100_001, len: (LEN - 100_001) as u64 },
    ];
    let (output, input) = (split(data.as_ptr() as u64), split(back.as_mut_ptr() as u64));
    REFUSE_ABOVE.set(Some(1 << 20));
    let written = syscall::iovec::sys_writev(3, output.as_ptr() as u64, 2);
    let seek = syscall::calls::sys_lseek(3, 5, SEEK_SET);
    let read = syscall::iovec::sys_readv(3, input.as_ptr() as u64, 2);
    REFUSE_ABOVE.set(None);
    assert_eq!((written, WRITES.get()), (SyscallResult::Ok(LEN as u64), 1));
    assert_eq!((seek, read), (SyscallResult::Ok(5), SyscallResult::Ok(LEN as u64)));
    assert!(back == data);
}

/// Defect: an append that is more than the kernel holds at once, in several
/// writes, between which another opener's could come. It is one write, of the
/// bytes that the kernel does hold, and its count says how many those are.
#[test]
fn vector_append_past_what_the_kernel_holds_is_one_short_write() {
    const HELD: usize = 8 << 20;
    let fs = Arc::new(Backend {
        bytes: Mutex::new(Vec::new()),
        pause: Mutex::new(None),
        entered: mpsc::sync_channel(0).0,
        resume: Mutex::new(mpsc::sync_channel(0).1),
    });
    let entry = ipc::fd::open(
        fs::vfs::file::OpenFile { fs: fs.clone(), node: Arc::new(Node::new(1)) }, ipc::fd::status_flags::O_APPEND,
    ).ok().unwrap();
    DESCRIPTOR.with(|slot| slot.replace(Some(entry)));
    let data: Vec<u8> = (0..HELD + 5000).map(|at| (at % 251) as u8).collect();
    let vectors = [
        UserVector { base: data.as_ptr() as u64, len: 100 },
        UserVector { base: data[100..].as_ptr() as u64, len: (data.len() - 100) as u64 },
    ];
    WRITES.set(0);
    let written = syscall::iovec::sys_writev(3, vectors.as_ptr() as u64, 2);
    assert_eq!((written, WRITES.get()), (SyscallResult::Ok(HELD as u64), 1));
    assert!(*fs.bytes.lock() == data[..HELD]);
}

const EIO: SyscallResult = SyscallResult::Err(syscall::errno::EIO as u64);
/// More than one piece of every call: of sendfile, and of a daemon's requests.
const WHOLE: usize = 3 * 65536 + 777;

fn pattern() -> Vec<u8> { (0..WHOLE).map(|at| (at % 251) as u8 + 1).collect() }

fn stored_file(bytes: Vec<u8>, flags: u32) -> (FileDescriptor, Arc<Backend>) {
    let fs = Arc::new(Backend {
        bytes: Mutex::new(bytes),
        pause: Mutex::new(None),
        entered: mpsc::sync_channel(0).0,
        resume: Mutex::new(mpsc::sync_channel(0).1),
    });
    let open = fs::vfs::file::OpenFile { fs: fs.clone(), node: Arc::new(Node::new(1)) };
    (ipc::fd::open(open, flags).ok().unwrap(), fs)
}

fn served_file(flags: u32) -> FileDescriptor {
    let cred = fs::permissions::Credentials::current(false).unwrap();
    let file = fs::ufs::file::UfsFile::open(1, 2, None, b"", 2 | flags, 0, &cred).unwrap();
    FileDescriptor::new(FdKind::Ipc(file), flags)
}

/// `bytes` as sixteen buffers of one call.
fn sixteen(bytes: &[u8]) -> Vec<UserVector> {
    let size = bytes.len().div_ceil(16);
    bytes.chunks(size).map(|part| UserVector { base: part.as_ptr() as u64, len: part.len() as u64 }).collect()
}

fn position(fd: i32) -> SyscallResult {
    let used = if fd == INPUT {
        let source = SOURCE.with_borrow(Clone::clone);
        DESCRIPTOR.replace(source)
    } else {
        DESCRIPTOR.with_borrow(Clone::clone)
    };
    let at = syscall::calls::sys_lseek(3, 0, SEEK_CUR);
    DESCRIPTOR.replace(used);
    at
}

/// The first, a middle, and the last piece, as a byte of the call.
const PIECES: [usize; 3] = [10, WHOLE / 2, WHOLE - 1];
const FLAGS: [u32; 2] = [ipc::fd_flags::O_SYNC, ipc::fd_flags::O_DSYNC];
const O_APPEND: u32 = ipc::fd::status_flags::O_APPEND;

/// `call` writes `pattern()` after the 5 bytes that the file has. The flush
/// that covers byte `bad` of it fails the call, whatever went before; nothing
/// has moved, and the same call again writes it. `flushes` are asked for in all.
fn fails_then_writes(what: &str, bad: usize, append: bool, flushes: u32, moves: bool, file: impl Fn() -> Vec<u8>, call: impl Fn() -> SyscallResult) {
    MEDIA.set(Media { cached: 0..0, bad: Some(5 + bad), flushes: 0 });
    let before = position(3);
    assert_eq!(call(), EIO, "{what}, byte {bad}");
    assert_eq!(position(3), before, "{what}, byte {bad}: the position after an error");
    assert_eq!(call(), SyscallResult::Ok(WHOLE as u64), "{what}, byte {bad}: again");
    let wanted = [b"start".to_vec(), pattern()].concat();
    // An append goes after the bytes of the first try, which had the error.
    let wanted = if append { [wanted, pattern()].concat() } else { wanted };
    assert!(file() == wanted, "{what}, byte {bad}: {} bytes, not {}", file().len(), wanted.len());
    if moves {
        assert_eq!(position(3), SyscallResult::Ok(wanted.len() as u64), "{what}, byte {bad}: the position");
    }
    assert_eq!(MEDIA.with_borrow(|media| media.flushes), flushes, "{what}, byte {bad}: flushes");
}

/// Defect: writev and sendfile flushed after each piece, and gave the count of
/// the pieces before one whose flush failed, with that piece in the file and
/// the position after it: the caller's next write left a gap or came twice.
#[test]
fn synced_writes_of_a_stored_file_flush_once_and_report_a_failed_flush() {
    let data = pattern();
    let vectors = sixteen(&data);
    for (flag, bad) in FLAGS.into_iter().flat_map(|flag| PIECES.map(|bad| (flag, bad))) {
        for append in [0, O_APPEND] {
            let (entry, fs) = stored_file(b"start".to_vec(), flag | append);
            DESCRIPTOR.set(Some(entry));
            syscall::calls::sys_lseek(3, 5, SEEK_SET);
            let bytes = || fs.bytes.lock().clone();
            fails_then_writes("writev", bad, append != 0, 2, true, bytes, || {
                syscall::iovec::sys_writev(3, vectors.as_ptr() as u64, vectors.len() as u64)
            });
            // pwritev(2) of these files goes to its offset with O_APPEND too.
            *fs.bytes.lock() = b"start".to_vec();
            fails_then_writes("pwritev", bad, false, 2, false, bytes, || {
                syscall::iovec::sys_pwritev(3, vectors.as_ptr() as u64, vectors.len() as i32, 5)
            });
        }
        let (entry, fs) = stored_file(b"start".to_vec(), flag);
        DESCRIPTOR.set(Some(entry));
        for by_offset in [false, true] {
            *fs.bytes.lock() = b"start".to_vec();
            SOURCE.set(Some(stored_file(data.clone(), 0).0));
            syscall::calls::sys_lseek(3, 5, SEEK_SET);
            let mut offset = 0i64;
            let from = if by_offset { &raw mut offset as u64 } else { 0 };
            fails_then_writes("sendfile", bad, false, 2, true, || fs.bytes.lock().clone(), || {
                let start = unsafe { (from as *const i64).as_ref().copied() }.unwrap_or(0);
                let sent = syscall::sendfile::sys_sendfile(3, INPUT, from, WHOLE as u64);
                let end = if sent == EIO { start } else { WHOLE as i64 };
                assert_eq!(position(INPUT), SyscallResult::Ok(if by_offset { 0 } else { end as u64 }));
                assert!(!by_offset || unsafe { *(from as *const i64) } == end);
                sent
            });
        }
    }
    // sendfile(2) refuses an output with O_APPEND.
    DESCRIPTOR.set(Some(stored_file(Vec::new(), FLAGS[0] | O_APPEND).0));
    assert_eq!(syscall::sendfile::sys_sendfile(3, INPUT, 0, 5), SyscallResult::Err(syscall::errno::EINVAL as u64));
}

/// Defect: a file whose attributes could not be read counted as one without the attribute
/// S, so its write said that the bytes were on the disk, and nothing had flushed them.
#[test]
fn a_write_to_a_file_with_unreadable_attributes_is_flushed() {
    fs::attrs::inode_flags::note(fs::attrs::inode_flags::SYNC);
    let vectors = sixteen(b"0123456789");
    for (unreadable, flushes) in [(false, 0), (true, 1)] {
        DESCRIPTOR.set(Some(stored_file(Vec::new(), 0).0));
        UNREADABLE.set(unreadable);
        MEDIA.set(Media { cached: 0..0, bad: None, flushes: 0 });
        let written = syscall::iovec::sys_writev(3, vectors.as_ptr() as u64, vectors.len() as u64);
        UNREADABLE.set(false);
        assert_eq!((written, MEDIA.with_borrow(|media| media.flushes)), (SyscallResult::Ok(10), flushes));
    }
}

/// Defect: pwritev2(2) with an offset put its bytes there in a file that was opened with
/// O_APPEND, over what the file had. As on Linux, only RWF_NOAPPEND makes it do that.
#[test]
fn a_positioned_pwritev2_appends_with_o_append_and_leaves_the_position() {
    const RWF_APPEND: u32 = 0x10;
    const RWF_NOAPPEND: u32 = 0x20;
    let vectors = sixteen(b"01");
    for (open, flags, whole) in [
        (O_APPEND, 0, "start01"), (O_APPEND, RWF_APPEND, "start01"), (0, RWF_APPEND, "start01"),
        (O_APPEND, RWF_NOAPPEND, "01art"), (0, 0, "01art"),
    ] {
        for served in [false, true] {
            DAEMON.set(Daemon { bytes: b"start".to_vec(), syncs: false, room: usize::MAX });
            let (stored, fs) = stored_file(b"start".to_vec(), open);
            DESCRIPTOR.set(Some(if served { served_file(open) } else { stored }));
            syscall::calls::sys_lseek(3, 2, SEEK_SET);
            let written = syscall::iovec::sys_transfer2(3, vectors.as_ptr() as u64, vectors.len() as u32, 0, flags, true);
            let bytes = if served { DAEMON.with_borrow(|daemon| daemon.bytes.clone()) } else { fs.bytes.lock().clone() };
            assert_eq!((written, position(3)), (SyscallResult::Ok(2), SyscallResult::Ok(2)), "{open:#x} {flags:#x} {served}");
            assert_eq!(bytes, whole.as_bytes(), "{open:#x} {flags:#x} {served}");
        }
    }
}

/// The same for a file that a process serves, whether the kernel asks for the
/// sync or the daemon syncs with each write.
#[test]
fn synced_writes_of_a_served_file_report_a_failed_flush() {
    let data = pattern();
    let vectors = sixteen(&data);
    let requests = WHOLE.div_ceil(ufs_abi::payload::MAX_WRITE);
    let piece = |bad: usize| bad / ufs_abi::payload::MAX_WRITE + 1;
    for (syncs, flag) in [(false, FLAGS[0]), (false, FLAGS[1]), (true, 0)] {
        for (append, bad) in [0, O_APPEND].into_iter().flat_map(|append| PIECES.map(|bad| (append, bad))) {
            DAEMON.set(Daemon { bytes: b"start".to_vec(), syncs, room: usize::MAX });
            DESCRIPTOR.set(Some(served_file(flag | append)));
            syscall::calls::sys_lseek(3, 5, SEEK_SET);
            let bytes = || DAEMON.with_borrow(|daemon| daemon.bytes.clone());
            let flushes = if syncs { (piece(bad) + requests) as u32 } else { 2 };
            // A daemon that ended a write early has the pieces up to that one.
            let file = || {
                let mut bytes = bytes();
                if syncs && append != 0 && bytes.len() > 5 + WHOLE {
                    let first = bytes.len() - 5 - WHOLE;
                    assert!(bytes[5..5 + first] == data[..first]);
                    bytes.splice(5..5 + first, data.iter().copied());
                }
                bytes
            };
            let moves = !(syncs && append != 0);
            fails_then_writes("a served writev", bad, append != 0, flushes, moves, file, || {
                syscall::iovec::sys_writev(3, vectors.as_ptr() as u64, vectors.len() as u64)
            });
            assert_eq!(position(3), SyscallResult::Ok(bytes().len() as u64));
        }
    }
    // An error that says that no byte was taken leaves the count of the pieces
    // before it, and the position after them.
    DAEMON.set(Daemon { bytes: Vec::new(), syncs: false, room: 100_000 });
    DESCRIPTOR.set(Some(served_file(FLAGS[0])));
    let written = || syscall::iovec::sys_writev(3, vectors.as_ptr() as u64, vectors.len() as u64);
    let first = SyscallResult::Ok(ufs_abi::payload::MAX_WRITE as u64);
    assert_eq!((written(), position(3)), (SyscallResult::Ok(ufs_abi::payload::MAX_WRITE as u64), first));
    assert_eq!(written(), SyscallResult::Err(syscall::errno::ENOSPC as u64));
}

/// Defect: a signal ended the wait for the answer to a write that the daemon
/// had, or for the flush after it, and with SA_RESTART the call was made again:
/// an append put its bytes twice. Now each byte is put once wherever the signal
/// comes, a count with O_SYNC says that those bytes are on the disk, and a
/// signal between two requests ends the call there.
#[test]
fn a_signal_never_has_the_bytes_of_a_served_file_written_twice() {
    const AGAIN: SyscallResult = SyscallResult::Err(syscall::errno::RESTART_CALL as u64);
    let data = pattern();
    for (flag, at_offset) in [(0, false), (FLAGS[0], false), (FLAGS[1], false), (0, true), (FLAGS[0], true)] {
        let mut ends = [0; 2];
        for signal_at in 1.. {
            DAEMON.set(Daemon { bytes: b"start".to_vec(), syncs: false, room: usize::MAX });
            MEDIA.set(Media { cached: 0..0, bad: None, flushes: 0 });
            DESCRIPTOR.set(Some(served_file(flag | O_APPEND)));
            Server::start(signal_at);
            let mut done = 0;
            let mut came = false;
            while done < WHOLE {
                let vectors = sixteen(&data[done..]);
                let (from, count) = (vectors.as_ptr() as u64, vectors.len());
                let result = if at_offset {
                    syscall::iovec::sys_pwritev(3, from, count as i32, 5 + done as i64)
                } else {
                    syscall::iovec::sys_writev(3, from, count as u64)
                };
                // The handler runs, and its return makes the call again or gives the count.
                let signaled = SERVER.with_borrow_mut(|server| std::mem::take(&mut server.as_mut().unwrap().signaled));
                came |= signaled;
                match result {
                    AGAIN => {
                        assert!(signaled);
                        ends[0] += 1;
                    }
                    SyscallResult::Ok(bytes) => {
                        ends[1] += usize::from(signaled && done + (bytes as usize) < WHOLE);
                        done += bytes as usize;
                        assert!(flag == 0 || MEDIA.with_borrow(|media| media.cached.is_empty()), "a count without its flush");
                    }
                    other => panic!("signal at step {signal_at}: {other:?}"),
                }
            }
            let server = SERVER.take().unwrap();
            let bytes = DAEMON.with_borrow(|daemon| daemon.bytes.clone());
            let what = format!("flags {flag:o}, at an offset {at_offset}, signal at step {signal_at}");
            assert_eq!((server.put, bytes.len()), (WHOLE, 5 + WHOLE), "{what}: bytes put, and in the file");
            assert!(bytes[5..] == data, "{what}: the file");
            if !came {
                break;
            }
        }
        assert!(ends[0] > 0 && ends[1] > 0, "calls made again, and ended by the signal: {ends:?}");
    }
}

/// Defect: a signal ended the wait for the answer to a mkdir that the server had, and
/// with SA_RESTART the call was made again: it found its own directory, and said EEXIST.
/// So with every request that changes something. One that only asks may be made again.
#[test]
fn a_change_that_the_server_has_is_not_asked_for_again_after_a_signal() {
    use ufs_abi::Op::*;
    let changes = [Setattr, Open, Create, Mkdir, Unlink, Rmdir, Rename, RenameNew];
    for (op, changes) in changes.map(|op| (op, true)).into_iter().chain([(Getattr, false), (Lookup, false)]) {
        let (mut again, mut most) = (0, 0);
        for signal_at in 1.. {
            Server::start(signal_at);
            while fs::ufs::asks::request(1, op, 1, b"a").is_err_and(|error| error == syscall::errno::RESTART_CALL as u64) {
                // The handler has run.
                SERVER.with_borrow_mut(|server| server.as_mut().unwrap().signaled = false);
                again += 1;
            }
            let server = SERVER.take().unwrap();
            most = most.max(server.served);
            if server.steps < signal_at {
                break;
            }
        }
        assert!(again > 0, "{op:?}: a signal before the server has it ends the wait");
        assert_eq!(most, if changes { 1 } else { 2 }, "{op:?}");
    }
}

const O_DIRECT: u32 = ipc::fd::status_flags::O_DIRECT;

/// Defect: a write read the description's flags again at its end, so that one that began
/// with O_DIRECT gave a count without the disk when another thread took the flag away.
#[test]
fn a_write_is_direct_to_its_end_whatever_the_flags_become() {
    let data = pattern()[..8192].to_vec();
    let vectors = sixteen(&data);
    for call in ["sendfile", "writev", "pwritev"] {
        DESCRIPTOR.set(Some(stored_file(vec![7; 4096], O_DIRECT).0));
        SOURCE.set(Some(stored_file(data.clone(), 0).0));
        MEDIA.set(Media { cached: 0..0, bad: None, flushes: 0 });
        SETS_FLAGS.set(Some(0));
        let written = match call {
            "sendfile" => syscall::sendfile::sys_sendfile(3, INPUT, 0, 8192),
            "pwritev" => syscall::iovec::sys_pwritev(3, vectors.as_ptr() as u64, vectors.len() as i32, 0),
            _ => syscall::iovec::sys_writev(3, vectors.as_ptr() as u64, vectors.len() as u64),
        };
        assert_eq!(written, SyscallResult::Ok(8192), "{call}");
        assert!(MEDIA.with_borrow(|media| media.cached.is_empty()), "{call}: a count without the disk");
    }
}

/// Defect: with O_DIRECT each piece of sendfile was written back by itself, and
/// an error there after the first piece gave the count before it. What was
/// written back is the whole call, once, and its error is the call's.
#[test]
fn a_direct_write_reports_a_failed_write_back() {
    const LEN: usize = 3 * 65536;
    let data = pattern()[..LEN].to_vec();
    let vectors = sixteen(&data);
    for (flag, bad) in [0, FLAGS[0], FLAGS[1]].into_iter().flat_map(|flag| [10, LEN / 2, LEN - 1].map(|bad| (flag, bad))) {
        for call in ["sendfile", "writev", "append", "pwritev"] {
            let append = if call == "append" { O_APPEND } else { 0 };
            let (entry, fs) = stored_file(vec![7; 4096], O_DIRECT | flag | append);
            DESCRIPTOR.set(Some(entry));
            SOURCE.set(Some(stored_file(data.clone(), 0).0));
            syscall::calls::sys_lseek(3, 4096, SEEK_SET);
            MEDIA.set(Media { cached: 0..0, bad: Some(4096 + bad), flushes: 0 });
            let write = || match call {
                "sendfile" => syscall::sendfile::sys_sendfile(3, INPUT, 0, LEN as u64),
                "pwritev" => syscall::iovec::sys_pwritev(3, vectors.as_ptr() as u64, vectors.len() as i32, 4096),
                _ => syscall::iovec::sys_writev(3, vectors.as_ptr() as u64, vectors.len() as u64),
            };
            assert_eq!(write(), EIO, "{call}, flags {flag:o}, byte {bad}");
            assert_eq!((position(3), position(INPUT)), (SyscallResult::Ok(4096), SyscallResult::Ok(0)));
            if call == "append" {
                continue;
            }
            assert_eq!(write(), SyscallResult::Ok(LEN as u64), "{call}, flags {flag:o}, byte {bad}: again");
            assert!(fs.bytes.lock()[4096..] == data);
            assert!(MEDIA.with_borrow(|media| media.cached.is_empty()));
        }
    }
}

/// Defect: a signal that ended the wait for memory in the write-back of an O_DIRECT
/// append had the call made again after the handler, and the file had its bytes twice.
#[test]
fn a_direct_append_is_not_made_again_after_a_signal() {
    use syscall::errno::{EINTR, ENOMEM, RESTART_CALL};
    let data = pattern()[..4096].to_vec();
    for error in [EINTR, RESTART_CALL, ENOMEM] {
        let (entry, fs) = stored_file(vec![7; 4096], O_DIRECT | O_APPEND);
        DESCRIPTOR.set(Some(entry));
        MEDIA.set(Media { cached: 0..0, bad: Some(4096), flushes: 0 });
        FLUSH_ERROR.set(error);
        let vector = [(data.as_ptr() as u64, data.len() as u64)];
        assert_eq!(syscall::iovec::sys_writev(3, vector.as_ptr() as u64, 1), SyscallResult::Err(ENOMEM as u64));
        assert_eq!(fs.bytes.lock().len(), 2 * 4096, "the bytes are there once");
    }
}

/// Defect: a read with O_DIRECT at the end of a file was let through at any
/// position, since nothing is there, and then read what another process had
/// added meanwhile, at a position that no such read may have. One size decides,
/// and the read ends there.
#[test]
fn a_direct_read_goes_no_further_than_the_size_that_allowed_it() {
    let buffer = &mut [0u8; 512];
    for (at, wanted) in [(1300, 0), (1024, 276)] {
        for call in ["read", "readv", "preadv"] {
            DESCRIPTOR.set(Some(stored_file(vec![1; 1300], O_DIRECT).0));
            syscall::calls::sys_lseek(3, at, SEEK_SET);
            GROWS.set(vec![2; 512]);
            let vector = [UserVector { base: buffer.as_mut_ptr() as u64, len: 512 }];
            let read = match call {
                "read" => syscall::calls::read(buffer.as_mut_ptr() as u64, 512),
                "readv" => syscall::iovec::sys_readv(3, vector.as_ptr() as u64, 1),
                _ => syscall::iovec::sys_preadv(3, vector.as_ptr() as u64, 1, at),
            };
            assert_eq!(read, SyscallResult::Ok(wanted), "{call} at {at}");
        }
    }
}

#[repr(C)]
struct UserVector { base: u64, len: u64 }
