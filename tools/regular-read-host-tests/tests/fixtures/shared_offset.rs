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
    #[path = READAHEAD_PATH]
    pub mod readahead;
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

mod fs {
    #[path = NOTIFY_PATH]
    pub mod notify;
    pub mod permissions {
        pub struct Credentials;
        impl Credentials {
            pub fn current(_: bool) -> Result<Self, u64> { Ok(Self) }
            pub fn has(&self, _capability: u32) -> bool { false }
        }
    }
    pub mod ufs {
        pub mod file {
            pub struct UfsFile;
            impl UfsFile {
                pub fn preadv_once(&self, _: u64, _: usize) -> Result<Vec<u8>, u64> { unreachable!() }
                pub fn pwritev_once(
                    &self, _: u64, _: usize, _: impl FnOnce(usize) -> Result<Vec<u8>, u64>,
                ) -> Result<u64, u64> { unreachable!() }
            }
        }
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
    #[path = ATTRS_PATH]
    pub mod attrs;
    // The lseek and vector arms match these.
    #[allow(dead_code)]
    pub mod devfs {
        #[derive(Clone, Copy)]
        pub enum DeviceType { Kmsg, Null, Rtc }
        impl DeviceType {
            pub fn seek(self, _: i32) -> Result<u64, i32> { unreachable!() }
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
            pub struct DiskFile;
            impl DiskFile {
                pub fn read_vectors(&self, _: usize, _: &mut crate::ipc::object::Deliver) -> Result<u64, u64> {
                    unreachable!()
                }
            }
            impl crate::ipc::object::IpcFile for DiskFile {}
        }
    }
    pub mod vfs {
        pub use crate::Node as VNode;
        // A held name is what an open records for /proc; the fixture opens
        // by inode.
        pub mod held_names { pub struct HeldName; }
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
            /// The backend stores no inode flags, so the arms' flag check
            /// passes without a getattr.
            fn inode_flags(&self) -> u32 {
                0
            }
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
        pub enum WriteAt { Offset(u64), Append, AlignedAppend(u32) }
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
    pub mod object {
        pub type Deliver<'a> = dyn FnMut(&[u8]) -> Result<(), u64> + 'a;
        pub trait IpcFile {
            fn write_buffer_size(&self, _: usize) -> usize { unreachable!() }
            fn write(&self, _: &[u8], _: bool) -> Result<u64, u64> { unreachable!() }
            fn has_records(&self) -> bool { false }
            fn goes_on(&self) -> bool { false }
            fn read_records(&self, _: usize, _: bool, _: &mut Deliver) -> Result<u64, u64> { unreachable!() }
            fn read_whole(&self, _: usize, _: &mut Scatter) -> Result<u64, u64> { unreachable!() }
            fn write_whole(&self, _: usize, _: WriteAt, _: &mut Gather) -> Result<u64, u64> { unreachable!() }
        }
        pub type Scatter<'a> = dyn FnMut(usize, &[u8]) -> usize + 'a;
        pub type Gather<'a> = dyn FnMut(std::ops::Range<usize>) -> Result<Vec<u8>, u64> + 'a;
        #[allow(dead_code)] // The fixture has no object that takes whole writes.
        pub enum WriteAt { Position, End, Offset(u64) }
    }

    // SLEEP_MUTEX
    pub mod fd {
        use crate::fs::vfs::file::OpenFile;
        use super::super::{Arc, Mutex, StubFile, DirectoryFile};
        pub mod status_flags {
            pub const O_APPEND: u32 = 0x400;
            pub const O_NONBLOCK: u32 = 0x800;
        }

        #[allow(dead_code)] // The fixture only uses the open file and its cursor.
        // REGULAR_FILE

        #[derive(Clone)]
        #[allow(dead_code)]
        pub enum FdKind {
            // REGULAR_VARIANT
            Directory(Arc<Mutex<DirectoryFile>>),
            Ipc(Arc<StubFile>),
            Device(crate::fs::devfs::DeviceType),
            Pipe,
            PipeWrite(Arc<()>),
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
            flags: u32,
            /// The position of a /dev/kmsg reader and of a generated directory.
            pub stream_cursor: std::sync::atomic::AtomicU64,
            pub listing: crate::ipc::sleep_mutex::SleepMutex<()>,
        }
        impl OpenFileDescription {
            pub fn status_flags(&self) -> u32 { self.flags }
        }

        #[derive(Clone)]
        pub struct FileDescriptor {
            pub kind: FdKind,
            pub description: Arc<OpenFileDescription>,
        }
        impl FileDescriptor {
            pub fn new(kind: FdKind, flags: u32) -> Self {
                let description = OpenFileDescription {
                    flags, stream_cursor: Default::default(), listing: crate::ipc::sleep_mutex::SleepMutex::new(()),
                };
                Self { kind, description: Arc::new(description) }
            }
            pub fn readable(&self) -> bool { true }
            pub fn writable(&self) -> bool { true }
            pub fn status_flags(&self) -> u32 { self.description.status_flags() }
            pub fn open_description(&self) -> Arc<OpenFileDescription> { self.description.clone() }
            /// No O_NOATIME and no read-only mount here.
            pub fn updates_atime(&self) -> bool { true }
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
        pub enum IpcDeadline { Never }
        #[allow(dead_code)]
        pub enum WaitEnd { Woken, TimedOut, Interrupted(u64) }

        #[allow(dead_code)]
        pub fn wait_on(
            q: &crate::task::waitqueue::WaitQueue,
            _: &IpcDeadline,
            blocked: impl FnOnce() -> bool,
        ) -> WaitEnd {
            crate::assert_unlocked();
            let lock = q.state.lock();
            if blocked() {
                crate::send(crate::Event::Waiting);
                drop(q.wake.wait(lock).unwrap());
            }
            WaitEnd::Woken
        }
    }
}

mod task {
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> { Some(1) }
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
    pub struct ManagerGuard(Option<Process>);
    pub struct Process { pub fd_table: FdTable }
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
        pub fn descriptor_entry(_: i32) -> Result<FileDescriptor, u64> {
            assert_unlocked();
            DESCRIPTOR.with(|entry| entry.borrow().clone().ok_or(errno::EBADF as u64))
        }
        /// The descriptor an I/O call uses; the fixture has no O_PATH ones.
        pub fn io_entry(fd: i32) -> Result<FileDescriptor, u64> {
            descriptor_entry(fd)
        }
    }
    /// No descriptor here has O_DSYNC.
    pub mod synced {
        pub fn file(_: u32, _: &dyn crate::fs::vfs::FileSystem, _: &crate::fs::vfs::VNode, bytes: u64) -> Result<u64, u64> { Ok(bytes) }
        pub fn object<T: ?Sized>(_: u32, _: &T, bytes: u64) -> Result<u64, u64> { Ok(bytes) }
    }
    /// Nor O_DIRECT.
    pub mod direct_io {
        pub const UNIT: u64 = 512;
        pub fn asked(_: u32, _: u64, _: u64) -> Result<bool, u64> { Ok(false) }
        pub fn settle(_: &crate::fs::vfs::VNode, _: u64, _: u64) -> Result<(), u64> { unreachable!() }
    }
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
    }
    pub mod fs {
        pub fn touch_fifo(_: &(), _: bool) { unreachable!() }
    }
    pub mod blocking_io {
        use super::*;
        pub fn write_pipe(_: &(), _: &[u8], _: usize, _: bool) -> SyscallResult { unreachable!() }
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
        pub fn write_user_prefix(dst: u64, src: *const u8, len: usize) -> usize {
            copy_to_user(dst, src as u64, len).unwrap();
            len
        }
        pub fn write_user_bytes(dst: u64, src: *const u8, len: usize) -> Result<(), u64> {
            copy_to_user(dst, src as u64, len).map_err(|()| errno::EFAULT as u64)
        }
    }
    pub mod errno {
        pub const ESRCH: i32 = 3;
        pub const EBADF: i32 = 9;
        pub const ENOMEM: i32 = 12;
        pub const EFAULT: i32 = 14;
        pub const EISDIR: i32 = 21;
        pub const ENOTDIR: i32 = 20;
        pub const EINVAL: i32 = 22;
        pub const ESPIPE: i32 = 29;
    }
    pub mod resource {
        pub fn current_fsize() -> u64 { u64::MAX }
        pub fn write_length(_: u64, count: usize, _: u64) -> Result<usize, u64> { Ok(count) }
        pub fn signal_fsize() { crate::assert_unlocked(); }
    }
    pub mod handlers {
        use super::*;
        use crate::fs::vfs::FileSystem;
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
        // GETDENTS

        fn node_kind_to_dt(kind: u8) -> u8 { kind }
        /// The two other generated listings read, list, and move the cookie as /dev's does.
        fn handle_devpts_getdents64(cookie: &AtomicU64, dirp: u64, len: usize) -> SyscallResult {
            handle_devfs_getdents64(cookie, dirp, len)
        }
        fn handle_procfs_getdents64(cookie: &AtomicU64, dirp: u64, len: usize, _: &str) -> SyscallResult {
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
struct StubFile;
impl ipc::object::IpcFile for StubFile {}
impl StubFile {
    fn seek(&self, _: i64, _: i32) -> Result<u64, u64> { unreachable!() }
    fn getdents(&self, _: u64, _: usize) -> Result<u64, u64> { unreachable!() }
    fn as_any(&self) -> &dyn std::any::Any { self }
}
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

pub struct Node { ino: u64 }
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
        Ok(Attrs { size: self.bytes.lock().len() as u64, flags: 0 })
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

    fn write(&self, _: &Node, req: fs::vfs::WriteReq, input: fs::vfs::WriteBytes<'_>) -> Result<fs::vfs::WriteResult, fs::vfs::WriteError> {
        use fs::vfs::{WriteAt, WriteError, WriteResult};

        assert_unlocked();
        WRITES.set(WRITES.get() + 1);
        assert!(req.clear_setid);
        let mut bytes = self.bytes.lock();
        let offset = match req.at {
            WriteAt::Offset(at) => at,
            WriteAt::Append => bytes.len() as u64,
            WriteAt::AlignedAppend(unit) => unreachable!("an append in units of {unit}"),
        };
        if offset >= req.limit {
            return Err(WriteError::FileSizeLimit);
        }
        let end = offset as usize + input.len();
        if end > bytes.len() {
            bytes.resize(end, 0);
        }
        input.copy_to(0, &mut bytes[offset as usize..end]);
        drop(bytes);
        self.stop_after(Pause::Append);
        Ok(WriteResult { offset, bytes: input.len() })
    }
}

impl fs::vfs::FileSystem for Backend {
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
        fs::vfs::file::OpenFile { fs: fs.clone(), node: Arc::new(Node { ino: 1 }) },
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
    let entry = ipc::fd::open(fs::vfs::file::OpenFile { fs, node: Arc::new(Node { ino: 1 }) }, 0).ok().unwrap();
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
        ipc::fd::open(fs::vfs::file::OpenFile { fs, node: Arc::new(Node { ino }) }, 0).ok().unwrap()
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
    let open = fs::vfs::file::OpenFile { fs, node: Arc::new(Node { ino: 1 }) };
    FdKind::Directory(Arc::new(Mutex::new(DirectoryFile { open, position: 0, ended: None })))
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
        fs::vfs::file::OpenFile { fs, node: Arc::new(Node { ino: 1 }) }, ipc::fd::status_flags::O_APPEND,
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
        fs::vfs::file::OpenFile { fs: fs.clone(), node: Arc::new(Node { ino: 1 }) }, ipc::fd::status_flags::O_APPEND,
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

#[repr(C)]
struct UserVector { base: u64, len: u64 }
