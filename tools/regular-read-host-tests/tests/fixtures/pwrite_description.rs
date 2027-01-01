// The production pwrite64 arm (`sys_pwrite64`, `write_positional_file`) over a
// host descriptor table. The backend runs another thread's close of the last
// descriptor while the write is pending, then records whether the open
// description's write access, which counts in the file's writers (ETXTBSY,
// docs/plans/e3-page-cache.md 10.3), was released before the write finished.
extern crate alloc;

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::alloc::{GlobalAlloc, Layout, System};

struct Heap;

#[global_allocator]
static HEAP: Heap = Heap;

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let refuse = FAIL_AT.try_with(|fail_at| {
            if let Some(remaining) = fail_at.get() {
                ATTEMPTS.with(|count| count.set(count.get() + 1));
                fail_at.set(remaining.checked_sub(1));
                remaining == 0
            } else {
                false
            }
        }).unwrap_or(false);
        if refuse { std::ptr::null_mut() } else { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SyscallResult { Ok(u64), Err(u64) }


/// The written file's inode number.
const NODE: u64 = 7;

thread_local! {
    static TABLE: RefCell<Option<ipc::fd::FileDescriptor>> = const { RefCell::new(None) };
    static WRITER_RELEASED: Cell<bool> = const { Cell::new(false) };
    static RELEASED_DURING_WRITE: Cell<Option<bool>> = const { Cell::new(None) };
    static FAIL_AT: Cell<Option<usize>> = const { Cell::new(None) };
    static ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

mod memory {
    #[path = OOM_PATH]
    pub mod oom;
    pub mod layout {
        pub fn is_valid_user_range(ptr: u64, len: usize) -> bool {
            ptr != 0 && ptr.checked_add(len as u64).is_some()
        }
    }
    pub mod address_space {
        pub struct AddressSpace;
        pub fn current() -> Option<std::sync::Arc<AddressSpace>> { Some(std::sync::Arc::new(AddressSpace)) }
    }
    #[path = HELD_PAGES_PATH]
    pub mod user_source;
}

mod task {
    pub mod thread {
        use std::sync::atomic::AtomicU64;
        pub struct Usage { pub io: [AtomicU64; 8] }
        pub struct Signals { pub usage: Usage }
        static SIGNALS: Signals = Signals { usage: Usage { io: [const { AtomicU64::new(0) }; 8] } };
        pub fn current_thread_signals() -> Option<&'static Signals> { Some(&SIGNALS) }
    }
}

mod fs {
    pub mod errno {
        pub struct Errno(pub i32);
        impl From<Errno> for u64 {
            fn from(value: Errno) -> Self { value.0 as u64 }
        }
    }
    pub mod permissions {
        pub struct Credentials;
        impl Credentials {
            pub fn current(_: bool) -> Result<Self, u64> { Ok(Self) }
            pub fn clears_set_id(&self) -> bool { true }
        }
    }
    pub mod ufs {
        pub mod file {
            pub struct UfsFile;
            impl UfsFile {
                pub fn pwrite(&self, _: u64, _: usize, _: u64, _: bool) -> Result<u64, u64> { unreachable!() }
                pub fn sync_written(&self) -> Result<(), u64> { unreachable!() }
            }
        }
    }
    // The arm checks the inode flags through attrs::inode_flags; the fixture
    // uses only that part of the module.
    #[allow(dead_code)]
    #[path = ATTRS_PATH]
    pub mod attrs;
    pub mod vfs {
        pub struct VNode { pub ino: u64 }
        pub struct Attrs { pub flags: u32 }
        pub trait FileSystem {
            fn refuses_unchanged(&self) -> bool { true }
            fn inode_flags(&self) -> u32;
            fn write_checks_flags(&self) -> bool { false }
            fn getattr(&self, ino: u64) -> Result<Attrs, super::errno::Errno>;
            fn write_from(&self, node: &VNode, req: WriteReq, input: WriteBytes<'_>) -> Result<WriteResult, WriteError>;
        }
        #[allow(dead_code)] // The fixture's backend copies whole requests.
        #[path = WRITE_BYTES_PATH]
        mod write_bytes;
        pub use write_bytes::{WriteBytes, WriteSource};
        /// No file here has capabilities.
        pub mod capability {
            pub fn end(_: &super::VNode) -> Result<(), crate::fs::errno::Errno> { Ok(()) }
        }
        pub mod file {
            pub struct OpenFile {
                pub fs: std::sync::Arc<dyn super::FileSystem>,
                pub node: std::sync::Arc<super::VNode>,
            }
        }
        #[derive(Clone, Copy)]
        pub enum WriteAt { Offset(u64) }
        #[derive(Clone, Copy)]
        pub struct WriteReq {
            pub at: WriteAt,
            pub limit: u64,
            pub clear_setid: bool,
        }
        #[allow(dead_code)] // The arm knows the offset that it gave.
        pub struct WriteResult { pub offset: u64, pub bytes: usize }
        // Constructed only by a backend's size check; the arm matches it.
        #[allow(dead_code)]
        pub enum WriteError { FileSizeLimit }
        impl WriteError {
            pub fn errno(&self) -> super::errno::Errno { super::errno::Errno(27) }
        }
    }
}

mod ipc {
    pub use fd::FdKind;
    pub mod fd {
        use std::sync::Arc;
        pub mod status_flags {
            pub const O_APPEND: u32 = 0x400;
        }
        pub struct RegularFile { pub open: crate::fs::vfs::file::OpenFile }
        pub struct UserFile;
        impl UserFile {
            pub fn as_any(&self) -> &dyn std::any::Any { self }
        }
        #[derive(Clone)]
        pub enum FdKind {
            RegularFile(Arc<RegularFile>),
            // Constructed only by the kernel; the arm matches them.
            #[allow(dead_code)]
            Ipc(Arc<UserFile>),
            #[allow(dead_code)]
            PipeRead(Arc<()>),
            #[allow(dead_code)]
            PipeWrite(Arc<()>),
        }
        /// The write access an open with O_WRONLY or O_RDWR holds
        /// (`OpenFileDescription::writer` in the kernel).
        pub struct WriteOpen;
        impl Drop for WriteOpen {
            fn drop(&mut self) { crate::WRITER_RELEASED.with(|released| released.set(true)); }
        }
        pub struct OpenFileDescription { _writer: WriteOpen }
        #[derive(Clone)]
        pub struct FileDescriptor {
            pub kind: FdKind,
            _description: Arc<OpenFileDescription>,
        }
        impl FileDescriptor {
            pub fn new(kind: FdKind) -> Self {
                Self { kind, _description: Arc::new(OpenFileDescription { _writer: WriteOpen }) }
            }
            pub fn writable(&self) -> bool { true }
            pub fn status_flags(&self) -> u32 { 0 }
        }
    }
}

mod syscall {
    pub use crate::SyscallResult;
    pub mod errno {
        pub const EBADF: i32 = 9;
        pub const ENOMEM: i32 = 12;
        pub const EFAULT: i32 = 14;
        pub const EINVAL: i32 = 22;
        pub const ESPIPE: i32 = 29;
    }
    pub mod metadata {
        pub fn io_entry(_: i32) -> Result<crate::ipc::fd::FileDescriptor, u64> {
            crate::TABLE.with(|table| table.borrow().clone().ok_or(super::errno::EBADF as u64))
        }
    }
    // The file under test is not a device.
    /// No descriptor here has O_DSYNC.
    pub mod synced {
        pub fn file(_: u32, _: &dyn crate::fs::vfs::FileSystem, _: &crate::fs::vfs::VNode, _: u64, bytes: u64) -> Result<u64, u64> { Ok(bytes) }
        pub fn flushed(_: u32, bytes: u64, _: impl FnOnce(bool) -> Result<(), u64>) -> Result<u64, u64> { Ok(bytes) }
    }
    /// Nor O_DIRECT.
    pub mod direct_io {
        pub fn asked(_: u32, _: u64, _: u64) -> Result<bool, u64> { Ok(false) }
    }
    pub mod device_io {
        pub struct Target;
        impl Target {
            pub fn of(_: &crate::ipc::fd::FileDescriptor) -> Option<Self> { None }
            pub fn pwrite(&self, _: &crate::ipc::fd::FileDescriptor, _: i64, _: u64, _: u64) -> Result<u64, u64> {
                unreachable!()
            }
        }
    }
    pub mod iovec {
        pub fn transfer_result(_: Result<u64, u64>) -> super::SyscallResult { unreachable!() }
    }
    pub mod userptr {
        pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
            // Each test supplies a live, separate, len-byte input buffer.
            unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst, len); }
            Ok(())
        }
    }
    #[allow(dead_code)] // The arm writes one buffer at a given offset.
    #[path = STAGING_PATH]
    mod staging;
    #[allow(dead_code)]
    #[path = IOVEC_RANGE_PATH]
    mod iovec_range;
    #[path = USER_BYTES_PATH]
    mod user_bytes;
    pub mod resource {
        pub fn current_fsize() -> u64 { u64::MAX }
        pub fn write_length(_: u64, count: usize, _: u64) -> Result<usize, u64> { Ok(count) }
        pub fn signal_fsize() {}
    }
    pub mod handlers {
        use super::SyscallResult;
        #[allow(dead_code)] // The arm only writes.
        #[path = REGULAR_READ_PATH]
        pub mod regular_read;
        fn allows_empty_transfer(_: &crate::ipc::fd::FileDescriptor, _: bool) -> Result<(), u64> { Ok(()) }
        // No file is watched (inotify(7)).
        const IN_MODIFY: u32 = 2;
        fn transferred(_: &crate::ipc::fd::FileDescriptor, result: SyscallResult, _: u32) -> SyscallResult { result }
        // PWRITE64
    }
}

/// A filesystem whose write first runs another thread's close(fd) of the last
/// descriptor that shares the description. It stores inode flags, and the
/// file's are 0, so the arm's flag check passes.
struct ClosingBackend;
impl fs::vfs::FileSystem for ClosingBackend {
    fn inode_flags(&self) -> u32 {
        fs::attrs::inode_flags::FIXED
    }

    fn getattr(&self, ino: u64) -> Result<fs::vfs::Attrs, fs::errno::Errno> {
        assert_eq!(ino, NODE);
        Ok(fs::vfs::Attrs { flags: 0 })
    }

    fn write_from(
        &self, _: &fs::vfs::VNode, req: fs::vfs::WriteReq, input: fs::vfs::WriteBytes<'_>,
    ) -> Result<fs::vfs::WriteResult, fs::vfs::WriteError> {
        let fs::vfs::WriteAt::Offset(offset) = req.at;
        assert_eq!((offset, req.limit, req.clear_setid), (64, u64::MAX, true));
        drop(TABLE.with(|table| table.borrow_mut().take()));
        RELEASED_DURING_WRITE.with(|seen| seen.set(Some(WRITER_RELEASED.with(Cell::get))));
        Ok(fs::vfs::WriteResult { offset: 0, bytes: input.len() })
    }
}

#[test]
fn a_close_during_pwrite_keeps_write_access_until_the_write_returns() {
    let open = fs::vfs::file::OpenFile { fs: Arc::new(ClosingBackend), node: Arc::new(fs::vfs::VNode { ino: NODE }) };
    let entry = ipc::fd::FileDescriptor::new(ipc::FdKind::RegularFile(Arc::new(ipc::fd::RegularFile { open })));
    TABLE.with(|table| *table.borrow_mut() = Some(entry));
    let buffer = [0x5a_u8; 16];
    let result = syscall::handlers::sys_pwrite64(3, buffer.as_ptr() as u64, buffer.len() as u64, 64);
    assert_eq!(result, SyscallResult::Ok(16));
    assert_eq!(
        RELEASED_DURING_WRITE.with(Cell::get),
        Some(false),
        "the description's write access ended before its pwrite64 reached the file, so an exec could share the file's pages in between",
    );
    assert!(WRITER_RELEASED.with(Cell::get), "the last reference did not release write access");
}

#[test]
fn pwrite_staging_oom_precedes_backend_io() {
    let write = |fail_at| {
        let open = fs::vfs::file::OpenFile {
            fs: Arc::new(ClosingBackend),
            node: Arc::new(fs::vfs::VNode { ino: NODE }),
        };
        let entry = ipc::fd::FileDescriptor::new(ipc::FdKind::RegularFile(Arc::new(ipc::fd::RegularFile { open })));
        TABLE.with(|table| *table.borrow_mut() = Some(entry));
        RELEASED_DURING_WRITE.with(|seen| seen.set(None));
        WRITER_RELEASED.with(|released| released.set(false));
        let buffer = [0x5a_u8; 16];
        ATTEMPTS.with(|count| count.set(0));
        FAIL_AT.with(|failure| failure.set(Some(fail_at)));
        let result = syscall::handlers::sys_pwrite64(3, buffer.as_ptr() as u64, buffer.len() as u64, 64);
        FAIL_AT.with(|failure| failure.set(None));
        let attempted = ATTEMPTS.with(Cell::get);
        let called = RELEASED_DURING_WRITE.with(Cell::get).is_some();
        (result, attempted, called)
    };
    let (result, allocations, called) = write(usize::MAX);
    assert_eq!(result, SyscallResult::Ok(16));
    assert!(called && allocations > 0);
    for n in 0..allocations {
        let (result, _, called) = write(n);
        assert_eq!(result, SyscallResult::Err(12), "allocation {n}");
        assert!(!called, "allocation {n} reached the backend");
    }
    assert_eq!(write(usize::MAX).0, SyscallResult::Ok(16));
}
