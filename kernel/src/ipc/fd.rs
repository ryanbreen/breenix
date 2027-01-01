//! File descriptor types and table
//!
//! This module provides the unified file descriptor abstraction for POSIX-like I/O.
//! Each process has its own file descriptor table that maps small integers
//! to underlying file objects (pipes, stdio, sockets, etc.).

use crate::memory::slab::{SlabBox, FD_TABLE_SLAB};
use crate::syscall::errno::{EINTR, ENOMEM};
use crate::process::pid_ns::PidNs;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;

/// Maximum number of file descriptors per process
pub const MAX_FDS: usize = 4096;
/// Slab-backed initial capacity; larger descriptor numbers grow on allocation.
/// It is what fits into a page, so that a fork takes the array from the slabs of
/// its cache. A larger one is a run of pages of the heap each time.
pub const INITIAL_FDS: usize = 4096 / core::mem::size_of::<Option<FileDescriptor>>();
/// The soft limit that a program starts with (RLIMIT_NOFILE), as on Debian.
pub const DEFAULT_LIMIT: usize = 1024;

/// Standard file descriptor numbers
pub const STDIN: i32 = 0;
pub const STDOUT: i32 = 1;
pub const STDERR: i32 = 2;

/// File descriptor flags (for F_GETFD/F_SETFD)
pub mod flags {
    pub use super::super::fd_flags::FD_CLOEXEC;
}

/// File status flags (for F_GETFL/F_SETFL and open/pipe2)
pub mod status_flags {
    /// Access mode bits of an open(2) flags word
    pub const O_ACCMODE: u32 = 0x3;
    /// Open for reading only
    pub const O_RDONLY: u32 = 0x0;
    /// Open for writing only
    pub const O_WRONLY: u32 = 0x1;
    /// Open for reading and writing
    pub const O_RDWR: u32 = 0x2;
    /// Non-blocking I/O mode
    pub const O_NONBLOCK: u32 = 0x800; // 2048
    /// Append mode (writes always append)
    pub const O_APPEND: u32 = 0x400; // 1024
    /// SIGIO to the owner when input or output becomes possible (open(2)):
    /// of Unix-domain sockets alone, by `FileDescriptor::set_async`.
    pub const O_ASYNC: u32 = 0x2000;
    /// Transfers pass the page cache by; each architecture's number is its own
    /// (open(2), and the libc crate's values).
    #[cfg(target_arch = "x86_64")]
    pub const O_DIRECT: u32 = 0x4000;
    #[cfg(not(target_arch = "x86_64"))]
    pub const O_DIRECT: u32 = 0x1_0000;
    pub use super::super::fd_flags::{O_CLOEXEC, O_CLOFORK, O_DSYNC, O_SYNC};
}

/// fcntl command constants
pub mod fcntl_cmd {
    /// Duplicate file descriptor
    pub const F_DUPFD: i32 = 0;
    /// Get file descriptor flags
    pub const F_GETFD: i32 = 1;
    /// Set file descriptor flags
    pub const F_SETFD: i32 = 2;
    /// Get file status flags
    pub const F_GETFL: i32 = 3;
    /// Set file status flags
    pub const F_SETFL: i32 = 4;
    /// Report the first record lock that would block the described one
    pub const F_GETLK: i32 = 5;
    /// Set or clear a record lock, failing at once on a conflict
    pub const F_SETLK: i32 = 6;
    /// Set or clear a record lock, waiting out a conflict
    pub const F_SETLKW: i32 = 7;
    /// Set who a socket's SIGURG goes to (POSIX fcntl)
    pub const F_SETOWN: i32 = 8;
    /// Report who it goes to
    pub const F_GETOWN: i32 = 9;
    /// As F_SETOWN and F_GETOWN, with a `struct f_owner_ex`
    pub const F_SETOWN_EX: i32 = 15;
    pub const F_GETOWN_EX: i32 = 16;
    /// Duplicate fd with close-on-exec set
    pub const F_DUPFD_CLOEXEC: i32 = 1030;
    /// fcntl(2): set a pipe's capacity (rust-lang libc 0.2.191 F_SETPIPE_SZ).
    pub const F_SETPIPE_SZ: i32 = 1031;
    /// fcntl(2): report a pipe's capacity (rust-lang libc 0.2.191 F_GETPIPE_SZ).
    pub const F_GETPIPE_SZ: i32 = 1032;
    /// fcntl(2), "File Sealing": add to a file's seals, and report them
    /// (rust-lang libc 0.2.192 F_ADD_SEALS and F_GET_SEALS).
    pub const F_ADD_SEALS: i32 = 1033;
    pub const F_GET_SEALS: i32 = 1034;
}

/// Regular-file state shared by dup, fork and descriptor passing.
/// The open node and mount metadata are immutable. The cursor serializes
/// implicit transfers and seeks independently of descriptor-table access.
pub struct RegularFile {
    /// Whether the open could change the file.
    pub(crate) writes: bool,
    /// What the last close tells inotify(7)'s watches: IN_CLOSE_WRITE for an open
    /// with write access, else IN_CLOSE_NOWRITE.
    pub(crate) closes: u32,
    /// Its open was not told, so that its close is not either.
    pub(crate) quiet: core::sync::atomic::AtomicBool,
    pub(crate) name: Option<Arc<crate::fs::vfs::held_names::HeldName>>,
    pub open: crate::fs::vfs::file::OpenFile,
    pub inode_num: u64,
    pub mount_id: usize,
    pub(crate) position: crate::ipc::sleep_mutex::SleepMutex<u64>,
    /// The description's readahead state and its `posix_fadvise` hint
    /// (docs/plans/e3-page-cache.md 8.1), which its mmap populations use.
    pub(crate) readahead: crate::sync::SpinLock<crate::memory::readahead::Readahead>,
}

/// The last reference to the description went, from a descriptor or a mapping.
impl Drop for RegularFile {
    fn drop(&mut self) {
        use crate::fs::notify::{named, wanted};
        if wanted(self.closes) && !*self.quiet.get_mut() {
            named(self.mount_id, self.inode_num, self.name.as_deref(), self.closes);
        }
        self.open.closed(self.writes);
    }
}

/// Directory file descriptor (for getdents)
pub struct DirectoryFile {
    pub open: crate::fs::vfs::file::OpenFile,
    pub inode_num: u64,
    /// The namespace mount entered by the walk. A bind shares its backing VNode.
    pub namespace_mount: usize,
    pub position: u64, // getdents64 cookie: byte offset of the next record
    /// The end that the last getdents64 found, if it did.
    pub ended: Option<crate::fs::vfs::file::ListingEnd>,
    /// Keep the namespace mount busy until the last reference to this description closes.
    pub(crate) mount_pin: crate::fs::vfs::mount_table::MountPin,
}

/// An open procfs file. Its position belongs to the open file description, as
/// every file offset does (POSIX open): dup and fork share it.
pub struct ProcfsFile {
    pub source: crate::fs::procfs::ProcEntryType,
    pub inode: u64,
    pub mode: u32,
    /// The entry's user and group (`procfs::owner`).
    pub owner: (crate::fs::attrs::Kuid, crate::fs::attrs::Kgid),
    /// Where the next read starts. Only the holder of `text` moves it.
    position: AtomicUsize,
    text: crate::ipc::sleep_mutex::SleepMutex<ProcfsText>,
    /// Who opened it and in which namespaces, as its text can depend on both.
    pub(crate) opener: crate::fs::permissions::Credentials,
    namespaces: [u64; 2],
    /// The PID namespace of the `/proc` it was opened in.
    pub(crate) pids: PidNs,
}

/// What an open procfs file holds.
struct ProcfsText {
    /// The frames and kmem reports hold a boot-reserved slot until the last
    /// descriptor closes (`procfs::report`).
    content: crate::fs::procfs::Content,
    /// Whether a read has taken the start of it.
    begun: bool,
    /// Whether a write has gone to the file since, so that it tells of before.
    written: bool,
}

/// The text of `source` now. Generators answer with an errno of either sign.
fn text_of(source: crate::fs::procfs::ProcEntryType, read: bool, pids: &PidNs) -> Result<crate::fs::procfs::Content, i32> {
    crate::fs::procfs::open_entry(source, read, pids).map_err(|error| error.unsigned_abs() as i32)
}

impl ProcfsFile {
    /// The open entry `source`. Its text is generated here, so an entry that
    /// cannot be read fails the open; one opened `read` false may have none yet.
    pub(crate) fn open(
        source: crate::fs::procfs::ProcEntryType, inode: u64, mode: u32, owner: (crate::fs::attrs::Kuid, crate::fs::attrs::Kgid), read: bool,
        pids: PidNs,
    ) -> Result<Self, u64> {
        let opener = crate::fs::permissions::Credentials::current(false)?;
        let namespaces = crate::process::namespaces::view()?;
        let content = text_of(source, read, &pids).map_err(|error| error as u64)?;
        let text = crate::ipc::sleep_mutex::SleepMutex::new(ProcfsText { content, begun: false, written: false });
        Ok(Self { source, inode, mode, owner, position: AtomicUsize::new(0), text, opener, namespaces, pids })
    }

    pub fn position(&self) -> usize {
        self.position.load(Ordering::Acquire)
    }

    /// read(2): `copy` out at most `count` bytes from the position, none of them
    /// at `end` or past it, and move the position by as many. Reads through other
    /// descriptors of the description wait, so that each gets a part of its own
    /// (POSIX XSH 2.9.7). The position stays when `copy` faults. Call it as
    /// `SleepMutex::enter`.
    pub(crate) fn read<E>(
        &self, end: usize, count: usize, copy: impl FnMut(usize, &[u8]) -> Result<(), E>,
    ) -> Result<usize, u64> {
        let mut text = self.text.enter()?;
        let from = self.position();
        let copied = self.copy_out(&mut text, from, end, count, copy)?;
        self.position.store(from + copied, Ordering::Release);
        Ok(copied)
    }

    /// pread(2): as `read`, from `from`, and the position stays.
    pub(crate) fn read_at<E>(
        &self, from: usize, end: usize, count: usize, copy: impl FnMut(usize, &[u8]) -> Result<(), E>,
    ) -> Result<usize, u64> {
        self.copy_out(&mut *self.text.enter()?, from, end, count, copy)
    }

    /// write(2): `store` the `count` bytes for the position, which they move
    /// as a read does. The next read gets a text made after them.
    pub(crate) fn write(&self, count: usize, store: impl FnOnce(usize) -> Result<(), u64>) -> Result<(), u64> {
        let mut text = self.text.enter()?;
        let from = self.position();
        store(from)?;
        self.position.store(from.saturating_add(count), Ordering::Release);
        text.written = true;
        Ok(())
    }

    /// Whether the caller sees what the opener does in a generated text.
    fn same_view(&self) -> Result<bool, u64> {
        Ok(self.opener.same_view(&crate::fs::permissions::Credentials::current(false)?)
            && self.namespaces == crate::process::namespaces::view()?)
    }

    /// Every generated file reads alike: a read of its start gives the text of
    /// now, and one further on goes on in the text that the last such read got,
    /// so that the parts fit together. Another user's or namespace's read of the
    /// start gets the text there is: a new one would be its own view, and stay
    /// here for the opener to read.
    fn copy_out<E>(
        &self, text: &mut ProcfsText, from: usize, end: usize, count: usize,
        copy: impl FnMut(usize, &[u8]) -> Result<(), E>,
    ) -> Result<usize, u64> {
        let count = count.min(end.saturating_sub(from));
        let start = from == 0 && count != 0;
        if (start && text.begun || text.written) && self.same_view()? {
            // The old text goes first, as a report has few slots for them.
            text.content = crate::fs::procfs::Content::bytes(Vec::new()).map_err(|_| ENOMEM as u64)?;
            text.content = text_of(self.source, true, &self.pids).map_err(|error| match error {
                // What it told of is gone. No read of an open file says ENOENT.
                crate::syscall::errno::ENOENT => crate::syscall::errno::ESRCH as u64,
                error => error as u64,
            })?;
            text.written = false;
        }
        // Copied in bounded chunks (`procfs::report::READ_CHUNK`).
        let copied = text.content.read_with(from, count, copy).map_err(|_| crate::syscall::errno::EFAULT as u64)?;
        text.begun |= start;
        Ok(copied)
    }

    /// lseek(2). A generated text has no end to seek from until it has been
    /// read, so SEEK_END is refused, but for the files whose size stat(2) tells.
    pub(crate) fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        let _text = self.text.enter()?;
        let position = seek_from(self.position() as u64, self.source.size(), offset, whence)?;
        self.position.store(position as usize, Ordering::Release);
        Ok(position)
    }
}

/// Where lseek(2) takes a generated file or directory at `position`: EINVAL
/// for a place before its start, and for SEEK_END where no `size` is known.
pub(crate) fn seek_from(position: u64, size: Option<u64>, offset: i64, whence: i32) -> Result<u64, u64> {
    use crate::syscall::fs::{SEEK_CUR, SEEK_END, SEEK_SET};
    let base = match whence {
        SEEK_SET => Some(0),
        SEEK_CUR => Some(position),
        SEEK_END => size,
        _ => None,
    };
    base.and_then(|base| base.checked_add_signed(offset))
        .filter(|&position| position <= i64::MAX as u64)
        .ok_or(crate::syscall::errno::EINVAL as u64)
}

/// Types of file descriptors
///
/// This unified enum supports all fd types in Breenix:
/// - Standard I/O (stdin/stdout/stderr)
/// - Pipes (read and write ends)
/// - UDP sockets (with future support for TCP, files, etc.)
/// - Regular files (filesystem files)
/// - Device files (/dev/null, /dev/zero, etc.)
///
/// Note: Sockets use Arc<Mutex<>> like pipes because they need to be shared
/// and cannot be cloned (they contain unique socket handles and rx queues).
pub enum FdKind {
    /// An IPC object with shared open-description status flags.
    Ipc(Arc<dyn super::object::IpcFile>),
    /// Standard I/O (stdin, stdout, stderr)
    StdIo(i32),
    /// Read end of a pipe
    PipeRead(Arc<Mutex<super::pipe::PipeBuffer>>),
    /// Write end of a pipe
    PipeWrite(Arc<Mutex<super::pipe::PipeBuffer>>),
    /// A socket of any family and type. dup and fork clone the Arc; the
    /// protocol releases the socket when the last reference goes.
    Socket(Arc<crate::socket::object::Socket>),
    /// Regular file descriptor
    RegularFile(Arc<RegularFile>),
    /// Directory file descriptor. Snapshot metadata or update the cursor under
    /// the lock, then release it before filesystem I/O.
    Directory(Arc<crate::sync::SpinLock<DirectoryFile>>),
    /// Device file (/dev/null, /dev/zero, /dev/console, /dev/tty)
    Device(crate::fs::devfs::DeviceType),
    /// /dev directory (virtual directory for listing devices). As with the
    /// two below, its getdents64 cookie is in the description
    /// (`OpenFileDescription::stream_cursor`), which dup and fork share.
    DevfsDirectory,
    /// /dev/pts directory (virtual directory for listing PTY slaves)
    DevptsDirectory,
    /// PTY master file descriptor. The descriptor names the pair itself, not
    /// its number, so it can never reach a pair that later took the number.
    PtyMaster(Arc<crate::tty::pty::PtyPair>),
    /// PTY slave file descriptor (see `PtyMaster`).
    PtySlave(Arc<crate::tty::pty::PtyPair>),
    /// FIFO (named pipe) read end - path is stored for cleanup on close
    FifoRead(alloc::string::String, Arc<Mutex<super::pipe::PipeBuffer>>, Arc<Mutex<super::fifo::FifoEntry>>),
    /// FIFO (named pipe) write end - path is stored for cleanup on close
    FifoWrite(alloc::string::String, Arc<Mutex<super::pipe::PipeBuffer>>, Arc<Mutex<super::fifo::FifoEntry>>),
    /// Linux O_RDWR FIFO endpoint: one reader and one writer reference.
    FifoReadWrite(alloc::string::String, Arc<Mutex<super::pipe::PipeBuffer>>, Arc<Mutex<super::fifo::FifoEntry>>),
    /// Procfs virtual file (content generated at open time)
    ProcfsFile(Arc<ProcfsFile>),
    /// Procfs directory listing (for /proc and /proc/[pid])
    ProcfsDirectory {
        path: alloc::string::String,
        /// Resolved at open so fstat retains the identity after process exit.
        inode: u64,
        /// The directory's user and group (`procfs::owner`).
        owner: (crate::fs::attrs::Kuid, crate::fs::attrs::Kgid),
    },
    /// An epoll instance. dup and fork clone the Arc; the instance goes when
    /// the last descriptor for it closes.
    Epoll(Arc<crate::syscall::epoll::EpollInstance>),
}

impl FdKind {
    pub fn virtual_directory(&self) -> Option<&str> {
        match self {
            Self::ProcfsDirectory { path, .. } => Some(path),
            Self::DevfsDirectory => Some("/dev"),
            Self::DevptsDirectory => Some("/dev/pts"),
            Self::Ipc(file) => file.virtual_directory(),
            _ => None,
        }
    }

    /// The bytes a copy of this kind owns: only FIFO and procfs directory
    /// descriptors have any.
    fn owned_path(&self) -> Option<&str> {
        match self {
            Self::FifoRead(path, ..)
            | Self::FifoWrite(path, ..)
            | Self::FifoReadWrite(path, ..)
            | Self::ProcfsDirectory { path, .. } => Some(path),
            _ => None,
        }
    }

    fn prepare_path(&self) -> Result<String, i32> {
        let mut copy = String::new();
        if let Some(path) = self.owned_path() {
            copy.try_reserve_exact(path.len()).map_err(|_| ENOMEM)?;
            copy.push_str(path);
        }
        Ok(copy)
    }

    fn copy_with_path(&self, path: String) -> Self {
        match self {
            Self::Ipc(object) => Self::Ipc(object.clone()),
            Self::StdIo(n) => Self::StdIo(*n),
            Self::PipeRead(buffer) => Self::PipeRead(buffer.clone()),
            Self::PipeWrite(buffer) => Self::PipeWrite(buffer.clone()),
            Self::Socket(socket) => Self::Socket(socket.clone()),
            Self::RegularFile(file) => Self::RegularFile(file.clone()),
            Self::Directory(dir) => Self::Directory(dir.clone()),
            Self::Device(device) => Self::Device(*device),
            Self::DevfsDirectory => Self::DevfsDirectory,
            Self::DevptsDirectory => Self::DevptsDirectory,
            Self::PtyMaster(pair) => Self::PtyMaster(pair.clone()),
            Self::PtySlave(pair) => Self::PtySlave(pair.clone()),
            Self::FifoRead(_, buffer, entry) => Self::FifoRead(path, buffer.clone(), entry.clone()),
            Self::FifoWrite(_, buffer, entry) => Self::FifoWrite(path, buffer.clone(), entry.clone()),
            Self::FifoReadWrite(_, buffer, entry) => {
                Self::FifoReadWrite(path, buffer.clone(), entry.clone())
            }
            Self::ProcfsFile(file) => Self::ProcfsFile(file.clone()),
            Self::ProcfsDirectory { inode, owner, .. } => Self::ProcfsDirectory {
                path,
                inode: *inode,
                owner: *owner,
            },
            Self::Epoll(instance) => Self::Epoll(instance.clone()),
        }
    }

    /// A temporary view of the kind, with no extra logical endpoint count.
    pub(crate) fn try_snapshot(&self) -> Result<Self, i32> {
        Ok(self.copy_with_path(self.prepare_path()?))
    }
}

impl core::fmt::Debug for FdKind {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FdKind::Ipc(object) => write!(f, "Ipc({:?})", object),
            FdKind::StdIo(n) => write!(f, "StdIo({})", n),
            FdKind::PipeRead(_) => write!(f, "PipeRead"),
            FdKind::PipeWrite(_) => write!(f, "PipeWrite"),
            FdKind::Socket(socket) => write!(
                f,
                "Socket(family={}, type={})",
                socket.family, socket.kind
            ),
            FdKind::RegularFile(_) => write!(f, "RegularFile"),
            FdKind::Directory(_) => write!(f, "Directory"),
            FdKind::Device(dt) => write!(f, "Device({:?})", dt),
            FdKind::DevfsDirectory => write!(f, "DevfsDirectory"),
            FdKind::DevptsDirectory => write!(f, "DevptsDirectory"),
            FdKind::PtyMaster(pair) => write!(f, "PtyMaster({})", pair.pty_num),
            FdKind::PtySlave(pair) => write!(f, "PtySlave({})", pair.pty_num),
            FdKind::FifoRead(path, _, _) => write!(f, "FifoRead({})", path),
            FdKind::FifoWrite(path, _, _) => write!(f, "FifoWrite({})", path),
            FdKind::FifoReadWrite(path, _, _) => write!(f, "FifoReadWrite({})", path),
            FdKind::ProcfsFile(file) => {
                write!(f, "ProcfsFile(pos={})", file.position())
            }
            FdKind::ProcfsDirectory { path, .. } => {
                write!(f, "ProcfsDirectory(path={})", path)
            }
            FdKind::Epoll(_) => write!(f, "Epoll"),
        }
    }
}

/// A device node's inode and the hold on the mount it was opened through.
pub type MountedNode = (Option<Arc<crate::fs::vfs::VNode>>, crate::fs::vfs::mount_table::MountHold);

/// Contract 4.1 counts descriptions, including references in a rights
/// message or a running syscall. Only the last release decrements the count.
static OPENS: [AtomicUsize; crate::console::vt::VT_COUNT] = [const { AtomicUsize::new(0) }; crate::console::vt::VT_COUNT];

struct VtOpen(usize);

impl VtOpen {
    fn new(number: usize) -> Self {
        OPENS[number - 1].fetch_add(1, Ordering::AcqRel);
        Self(number)
    }
}

impl Drop for VtOpen {
    fn drop(&mut self) {
        // What stopped its output, a TCXONC or a ^S, goes with the last description.
        if OPENS[self.0 - 1].fetch_sub(1, Ordering::AcqRel) == 1 {
            if let Some(tty) = crate::tty::driver::vt(self.0) { tty.end_output(); }
        }
    }
}

pub(crate) fn vt_open_mask() -> u16 {
    OPENS.iter().enumerate().fold(0, |mask, (index, count)| {
        mask | (u16::from(count.load(Ordering::Acquire) != 0) << (index + 1))
    })
}

/// State shared by descriptors created by dup, fork and descriptor passing.
pub(crate) struct OpenFileDescription {
    /// Contract 4.1. Shared across dup, fork, blocked I/O and SCM_RIGHTS.
    vt: Option<VtOpen>,
    status: AtomicU32,
    /// Shared across dup and fork: the /dev/kmsg sequence, the getdents64
    /// cookie of a generated directory (`FdKind::virtual_directory`), or the
    /// seconds counted for /dev/rtc0 (`time::rtc_tick`).
    pub(crate) stream_cursor: AtomicU64,
    /// Held for a whole getdents64 or lseek of a directory, which reads its
    /// position, lists, and moves it: calls through descriptors that dup or
    /// fork made follow one another.
    pub(crate) listing: crate::ipc::sleep_mutex::SleepMutex<()>,
    /// Shared across dup and fork: the clock's alarms that readers of /dev/rtc0 know of.
    pub(crate) alarms_told: AtomicU64,
    pub(crate) flock: spin::Once<Arc<crate::fs::flock::FileLocks>>,
    /// A regular file opened with write access counts in its file's writers
    /// until its last descriptor closes (ETXTBSY, docs/plans/e3-page-cache.md 10.3).
    writer: spin::Once<crate::memory::file_map::WriteOpen>,
    /// The mount the file was opened through, busy until the last descriptor
    /// closes (umount(2), EBUSY). A directory's is in its `DirectoryFile`.
    mount: spin::Once<crate::fs::vfs::mount_table::MountHold>,
    /// Where the file is, for inotify(7): of one that is no regular file, and only
    /// when something was watched while it was opened or used.
    place: spin::Once<alloc::boxed::Box<crate::fs::notify::Place>>,
}

/// The open file descriptions there are (/proc/sys/fs/file-nr).
static OPEN_FILES: crate::sync::tally::Tally = crate::sync::tally::Tally::new();

pub(crate) fn open_files() -> usize {
    OPEN_FILES.total()
}

impl OpenFileDescription {
    pub(crate) fn place(
        &self, find: impl FnOnce() -> Option<crate::fs::notify::Place>,
    ) -> Option<&crate::fs::notify::Place> {
        if self.place.get().is_none() {
            let place = alloc::boxed::Box::try_new(find()?).ok()?;
            self.place.call_once(|| place);
        }
        self.place.get().map(|place| &**place)
    }

    fn new(status: u32) -> Self {
        OPEN_FILES.add(1);
        Self {
            vt: None,
            status: AtomicU32::new(status),
            stream_cursor: AtomicU64::new(0),
            listing: crate::ipc::sleep_mutex::SleepMutex::new(()),
            alarms_told: AtomicU64::new(0),
            flock: spin::Once::new(),
            writer: spin::Once::new(),
            mount: spin::Once::new(),
            place: spin::Once::new(),
        }
    }

    pub(crate) fn status_flags(&self) -> u32 {
        self.status.load(Ordering::Acquire)
    }

    /// The mount the file was opened through, for a mapping of it.
    pub(crate) fn mount_pin(&self) -> Option<crate::fs::vfs::mount_table::MountPin> {
        self.mount.get().map(|held| held.pin().clone())
    }

    /// Whether a read stamps the file's access time: not with O_NOATIME
    /// (open(2)), and not through a mount with MS_RDONLY or MS_NOATIME
    /// (mount(2)). A directory's mount is known to its descriptor.
    pub(crate) fn updates_atime(&self) -> bool {
        self.stamps_atime(self.mount.get().map(|held| held.flags()))
    }

    fn stamps_atime(&self, mount: Option<crate::fs::attrs::MountFlags>) -> bool {
        self.status_flags() & crate::syscall::fs::O_NOATIME == 0
            && !mount.is_some_and(|flags| flags.read_only || flags.noatime)
    }
}

impl Drop for OpenFileDescription {
    fn drop(&mut self) {
        OPEN_FILES.add(-1);
        if let Some(file) = self.flock.get() {
            file.close(self as *const Self);
        }
        if let Some(place) = self.place.get() {
            let status = self.status_flags();
            if status & super::fd_flags::O_PATH == 0 {
                crate::fs::notify::closed(place, status & status_flags::O_ACCMODE != status_flags::O_RDONLY);
            }
        }
        crate::tty::vt_ioctl::description_closed(self);
    }
}

/// A file descriptor entry in the per-process table
pub struct FileDescriptor {
    /// What kind of file this descriptor refers to
    pub kind: FdKind,
    /// File descriptor flags (FD_CLOEXEC and FD_CLOFORK), private to this entry.
    pub flags: u32,
    /// The open file description, including access mode, file status flags,
    /// and flock ownership. Copies of the entry share this state.
    description: Arc<OpenFileDescription>,
    /// Mounted inode metadata retained when the stream is served by a driver.
    pub(crate) namespace_node: Option<Arc<crate::fs::vfs::VNode>>,
    /// The open clock when the description was created; a terminal revoked
    /// later (`tty::revoke`) no longer serves it.
    opened: u64,
}

impl core::fmt::Debug for FileDescriptor {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FileDescriptor")
            .field("kind", &self.kind)
            .field("flags", &self.flags)
            .field("status_flags", &self.status_flags())
            .finish()
    }
}

/// Status flags F_SETFL may change. The access mode is fixed at open.
const SETTABLE_STATUS_FLAGS: u32 = status_flags::O_APPEND | status_flags::O_NONBLOCK | status_flags::O_DIRECT;

/// Access mode of a descriptor that is not created by open(2) from a caller's
/// flags word: pipe and FIFO ends and the stdio streams are one-way (stdin is
/// read-only, stdout and stderr write-only, as read and write enforce),
/// listings are read-only, and the rest (sockets, PTYs, epoll) are read-write.
fn inherent_access_mode(kind: &FdKind) -> u32 {
    match kind {
        FdKind::StdIo(STDIN)
        | FdKind::PipeRead(_)
        | FdKind::FifoRead(_, _, _)
        | FdKind::Directory(_)
        | FdKind::DevfsDirectory
        | FdKind::DevptsDirectory
        | FdKind::ProcfsFile(_)
        | FdKind::ProcfsDirectory { .. } => status_flags::O_RDONLY,
        FdKind::StdIo(_) | FdKind::PipeWrite(_) | FdKind::FifoWrite(_, _, _) => status_flags::O_WRONLY,
        _ => status_flags::O_RDWR,
    }
}

impl FileDescriptor {
    fn prepare_copy(&self) -> Result<PreparedDescriptor<'_>, i32> {
        Ok(PreparedDescriptor {
            source: self,
            path: self.kind.prepare_path()?,
        })
    }

    /// A temporary snapshot for an in-flight syscall. This holds the shared
    /// objects but does not create a new logical pipe, FIFO or PTY endpoint.
    pub(crate) fn try_snapshot(&self) -> Result<Self, i32> {
        Ok(self.prepare_copy()?.snapshot())
    }

    /// Prepare a batch before taking temporary snapshot references.
    pub(crate) fn try_snapshots<'a>(
        entries: impl ExactSizeIterator<Item = Option<&'a Self>>,
    ) -> Result<Vec<Option<Self>>, i32> {
        let mut prepared = Vec::new();
        let mut snapshots = Vec::new();
        prepared.try_reserve_exact(entries.len()).map_err(|_| ENOMEM)?;
        snapshots.try_reserve_exact(entries.len()).map_err(|_| ENOMEM)?;
        for entry in entries {
            prepared.push(entry.map(Self::prepare_copy).transpose()?);
        }
        for entry in prepared {
            snapshots.push(entry.map(PreparedDescriptor::snapshot));
        }
        Ok(snapshots)
    }

    /// Validate the SCM_RIGHTS batch and reserve its storage before taking
    /// references. The receiver or discard path owns the resulting entries.
    pub(crate) fn try_counted_copies<'a>(
        entries: impl ExactSizeIterator<Item = Result<&'a Self, i32>>,
    ) -> Result<Vec<Self>, i32> {
        let mut prepared = Vec::new();
        let mut copies = Vec::new();
        prepared.try_reserve_exact(entries.len()).map_err(|_| ENOMEM)?;
        copies.try_reserve_exact(entries.len()).map_err(|_| ENOMEM)?;
        for entry in entries {
            prepared.push(entry?.prepare_copy()?);
        }
        for entry in prepared {
            copies.push(entry.publish());
        }
        Ok(copies)
    }

    /// Create a new file descriptor with its kind's inherent access mode
    pub fn new(kind: FdKind) -> Self {
        Self::with_flags(kind, 0, 0)
    }

    /// Create with specific flags (used by pipe2, etc.). The access mode is
    /// the kind's inherent one; `status_flags` supplies O_APPEND/O_NONBLOCK.
    pub fn with_flags(kind: FdKind, flags: u32, status_flags: u32) -> Self {
        let word = inherent_access_mode(&kind) | (status_flags & SETTABLE_STATUS_FLAGS);
        PreparedOpen { flags, description: Arc::new(OpenFileDescription::new(word)) }.finish(kind)
    }

    /// `with_flags`, giving ENOMEM rather than a panic when the open file
    /// description cannot be allocated.
    pub fn try_with_flags(kind: FdKind, flags: u32, status_flags: u32) -> Result<Self, i32> {
        let word = inherent_access_mode(&kind) | (status_flags & SETTABLE_STATUS_FLAGS);
        let description = Arc::try_new(OpenFileDescription::new(word)).map_err(|_| 12)?;
        Ok(PreparedOpen { flags, description }.finish(kind))
    }

    /// This entry on an open file description of its own, so a path-only
    /// handle keeps no flock, write-open count or epoll watch alive. It still
    /// holds the mount.
    pub(crate) fn detached(self) -> Result<Self, u64> {
        let status = self.status_flags();
        self.describe(status)
    }

    /// This entry for one call that asks for other status flags than the open file has
    /// (preadv2(2)).
    pub(crate) fn with_status(&self, status: u32) -> Result<Self, u64> {
        self.try_snapshot().map_err(|errno| errno as u64)?.describe(status)
    }

    fn describe(mut self, status: u32) -> Result<Self, u64> {
        let mount = self.mount().map(|held| held.again());
        self.description = Arc::try_new(OpenFileDescription::new(status)).map_err(|_| 12u64)?;
        Ok(self.on_mount(mount))
    }

    pub(crate) fn open_description(&self) -> Arc<OpenFileDescription> {
        self.description.clone()
    }

    pub(crate) fn flock_description(&self) -> Result<Arc<OpenFileDescription>, i32> {
        // A path handle can name an inode without permission to open it for I/O.
        if self.status_flags() & super::fd_flags::O_PATH != 0 {
            return Err(crate::syscall::errno::EBADF);
        }
        Ok(self.open_description())
    }

    /// The open file description this descriptor refers to, as a reference
    /// that does not keep it open.
    pub(crate) fn description_ref(&self) -> Weak<OpenFileDescription> {
        Arc::downgrade(&self.description)
    }

    /// This descriptor's file, as epoll watches it.
    pub(crate) fn watched(&self) -> WatchedFile {
        WatchedFile {
            description: self.description_ref(),
            kind: WatchedKind::of(&self.kind),
            opened: self.opened,
        }
    }

    /// Whether this descriptor refers to the open file description `of`.
    pub(crate) fn refers_to(&self, of: &Weak<OpenFileDescription>) -> bool {
        core::ptr::eq(Arc::as_ptr(&self.description), of.as_ptr())
    }

    /// Create the descriptor for a new open file description from an open(2)
    /// flags word. An allocation failure returns ENOMEM.
    pub fn try_opened(kind: FdKind, open_flags: u32) -> Result<Self, u64> {
        Ok(Self::prepare_open(open_flags)?.finish(kind))
    }

    /// Allocate a description before opening an object that may publish state.
    pub(crate) fn prepare_open(open_flags: u32) -> Result<PreparedOpen, u64> {
        let flags = super::fd_flags::from_open_flags(open_flags);
        let word = if open_flags & super::fd_flags::O_PATH != 0 {
            // sys_open_from already discarded unrelated flags.
            open_flags & !super::fd_flags::O_CLOEXEC
        } else {
            // O_NOATIME is checked at open. F_SETFL sets none of these.
            (open_flags & (status_flags::O_ACCMODE | crate::syscall::fs::O_NOATIME | status_flags::O_SYNC))
                | (open_flags & SETTABLE_STATUS_FLAGS)
        };
        Ok(PreparedOpen {
            flags,
            description: Arc::try_new(OpenFileDescription::new(word)).map_err(|_| 12u64)?,
        })
    }

    /// Keep a regular file's write access with this new description, for as
    /// long as any descriptor shares it.
    pub(crate) fn hold_writer(&self, writer: crate::memory::file_map::WriteOpen) {
        self.description.writer.call_once(|| writer);
    }

    /// Whether another descriptor, in a table, a message, or a running call, is
    /// a copy of this one.
    pub(crate) fn shares_description(&self) -> bool {
        Arc::strong_count(&self.description) > 1
    }

    /// The open clock when the description was created.
    pub fn opened(&self) -> u64 {
        self.opened
    }

    /// Whether this is a terminal description whose terminal was revoked
    /// after it was created (`tty::revoke`). /dev/tty0 answers for the
    /// terminal in the foreground now, as each of its operations does.
    pub fn terminal_revoked(&self) -> bool {
        match &self.kind {
            FdKind::PtySlave(pair) => pair.revoked_since(self.opened),
            FdKind::Device(device) => device
                .terminal()
                .is_some_and(|number| crate::tty::revoke::vt_revoked_since(number, self.opened)),
            _ => false,
        }
    }

    /// Keep the mount the file was opened through with this new description.
    pub(crate) fn on_mount(self, held: Option<crate::fs::vfs::mount_table::MountHold>) -> Self {
        if let Some(held) = held {
            self.description.mount.call_once(|| held);
        }
        self
    }

    /// The hold on the mount the file was opened through. A directory has its
    /// own pin instead, and a pipe or a socket has no mount.
    pub(crate) fn mount(&self) -> Option<&crate::fs::vfs::mount_table::MountHold> {
        self.description.mount.get()
    }

    /// The flags that mount has now (fstatvfs `f_flag`): a remount reaches
    /// files already open.
    pub(crate) fn mount_flags(&self) -> crate::fs::attrs::MountFlags {
        match (self.mount(), &self.kind) {
            (Some(held), _) => held.flags(),
            (None, FdKind::Directory(directory)) => directory.lock().mount_pin.flags(),
            (None, _) => Default::default(),
        }
    }

    /// EROFS for a change of the mode, the owner, the times, or the attributes of what this holds
    /// where it was opened through a mount that is read-only now. The change of what a
    /// pathname leads to asks `Resolved::may_change`.
    pub(crate) fn may_change(&self) -> Result<(), u64> {
        if self.mount_flags().read_only { Err(crate::syscall::errno::EROFS as u64) } else { Ok(()) }
    }

    pub(crate) fn updates_atime(&self) -> bool {
        let mount = self.mount_flags();
        let left = mount.nodiratime && matches!(self.kind, FdKind::Directory(_));
        !left && self.description.stamps_atime(Some(mount))
    }

    /// Attach the namespace VNode without changing driver operations.
    pub fn with_inode(mut self, inode: Option<MountedNode>) -> Self {
        let Some((handle, held)) = inode else { return self };
        self.namespace_node = handle;
        self.on_mount(Some(held))
    }

    /// The open file description's flags word (F_GETFL): access mode and
    /// status flags.
    pub fn status_flags(&self) -> u32 {
        self.description.status_flags()
    }

    /// Whether read(2), or with `write` write(2), may use this entry. A path
    /// handle allows neither, and devices, proc files and the console only what they were
    /// opened for. The other kinds check their own direction, or have an error
    /// of their own (EISDIR).
    pub(crate) fn allows_io(&self, write: bool) -> bool {
        let opened_for = if write { self.writable() } else { self.readable() };
        self.status_flags() & super::fd_flags::O_PATH == 0
            && (opened_for || !matches!(self.kind, FdKind::Device(_) | FdKind::StdIo(_) | FdKind::ProcfsFile(_)))
    }

    /// Whether the open file description was opened for reading.
    pub fn readable(&self) -> bool {
        matches!(
            self.status_flags() & (status_flags::O_ACCMODE | super::fd_flags::O_PATH),
            status_flags::O_RDONLY | status_flags::O_RDWR
        )
    }

    /// Whether the open file description was opened for writing.
    pub fn writable(&self) -> bool {
        matches!(
            self.status_flags() & (status_flags::O_ACCMODE | super::fd_flags::O_PATH),
            status_flags::O_WRONLY | status_flags::O_RDWR
        )
    }

    /// F_SETFL: replace the settable status flags (O_APPEND, O_NONBLOCK, O_DIRECT) of the
    /// open file description. The access mode and any other bit in `flags` are
    /// ignored.
    /// Atomically replace mutable status flags and return the previous word.
    pub fn replace_status_flags(&self, flags: u32) -> u32 {
        super::fd_flags::replace(&self.description.status, flags, SETTABLE_STATUS_FLAGS)
    }

    /// Atomically replace only the settable status flags in `mask` and
    /// return the previous word.
    pub fn update_status_flags(&self, mask: u32, flags: u32) -> u32 {
        super::fd_flags::replace(&self.description.status, flags, mask & SETTABLE_STATUS_FLAGS)
    }

    /// O_ASYNC on or off; false when the file does not have it.
    pub(crate) fn set_async(&self, on: bool) -> bool {
        let FdKind::Socket(socket) = &self.kind else { return false };
        if !socket.set_async(on) {
            return false;
        }
        let flag = if on { status_flags::O_ASYNC } else { 0 };
        super::fd_flags::replace(&self.description.status, flag, status_flags::O_ASYNC);
        true
    }

    pub fn set_status_flags(&self, flags: u32) {
        let _ = self
            .description
            .status
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |word| {
                Some((word & !SETTABLE_STATUS_FLAGS) | (flags & SETTABLE_STATUS_FLAGS))
            });
    }
}

/// An open file and its description, kept without holding either open. It can
/// be looked at for as long as a descriptor for the description exists
/// anywhere: in any process, or in a message (epoll(7)).
#[derive(Clone)]
pub(crate) struct WatchedFile {
    description: Weak<OpenFileDescription>,
    kind: WatchedKind,
    opened: u64,
}

/// What a `FdKind` refers to, without holding it open.
#[derive(Clone)]
enum WatchedKind {
    Ipc(Weak<dyn super::object::IpcFile>),
    PipeRead(Weak<Mutex<super::pipe::PipeBuffer>>),
    PipeWrite(Weak<Mutex<super::pipe::PipeBuffer>>),
    FifoRead(Weak<Mutex<super::pipe::PipeBuffer>>, Weak<Mutex<super::fifo::FifoEntry>>),
    FifoWrite(Weak<Mutex<super::pipe::PipeBuffer>>, Weak<Mutex<super::fifo::FifoEntry>>),
    FifoReadWrite(Weak<Mutex<super::pipe::PipeBuffer>>, Weak<Mutex<super::fifo::FifoEntry>>),
    Socket(Weak<crate::socket::object::Socket>),
    RegularFile(Weak<RegularFile>),
    Directory(Weak<crate::sync::SpinLock<DirectoryFile>>),
    PtyMaster(Weak<crate::tty::pty::PtyPair>),
    PtySlave(Weak<crate::tty::pty::PtyPair>),
    Epoll(Weak<crate::syscall::epoll::EpollInstance>),
    StdIo(i32),
    Device(crate::fs::devfs::DeviceType),
    /// A directory the kernel makes up, which is always ready.
    VirtualDirectory,
    ProcfsFile(Weak<ProcfsFile>),
}

impl WatchedKind {
    fn of(kind: &FdKind) -> Self {
        match kind {
            FdKind::Ipc(object) => Self::Ipc(Arc::downgrade(object)),
            FdKind::PipeRead(pipe) => Self::PipeRead(Arc::downgrade(pipe)),
            FdKind::PipeWrite(pipe) => Self::PipeWrite(Arc::downgrade(pipe)),
            FdKind::FifoRead(_, pipe, entry) => Self::FifoRead(Arc::downgrade(pipe), Arc::downgrade(entry)),
            FdKind::FifoWrite(_, pipe, entry) => Self::FifoWrite(Arc::downgrade(pipe), Arc::downgrade(entry)),
            FdKind::FifoReadWrite(_, pipe, entry) => Self::FifoReadWrite(Arc::downgrade(pipe), Arc::downgrade(entry)),
            FdKind::Socket(socket) => Self::Socket(Arc::downgrade(socket)),
            FdKind::RegularFile(file) => Self::RegularFile(Arc::downgrade(file)),
            FdKind::Directory(directory) => Self::Directory(Arc::downgrade(directory)),
            FdKind::PtyMaster(pair) => Self::PtyMaster(Arc::downgrade(pair)),
            FdKind::PtySlave(pair) => Self::PtySlave(Arc::downgrade(pair)),
            FdKind::Epoll(instance) => Self::Epoll(Arc::downgrade(instance)),
            FdKind::StdIo(n) => Self::StdIo(*n),
            FdKind::Device(device) => Self::Device(*device),
            FdKind::DevfsDirectory | FdKind::DevptsDirectory | FdKind::ProcfsDirectory { .. } => {
                Self::VirtualDirectory
            }
            FdKind::ProcfsFile(file) => Self::ProcfsFile(Arc::downgrade(file)),
        }
    }

    /// The kind again, with no path: an epoll look does not read one.
    fn upgrade(&self) -> Option<FdKind> {
        Some(match self {
            Self::Ipc(object) => FdKind::Ipc(object.upgrade()?),
            Self::PipeRead(pipe) => FdKind::PipeRead(pipe.upgrade()?),
            Self::PipeWrite(pipe) => FdKind::PipeWrite(pipe.upgrade()?),
            Self::FifoRead(pipe, entry) => FdKind::FifoRead(String::new(), pipe.upgrade()?, entry.upgrade()?),
            Self::FifoWrite(pipe, entry) => FdKind::FifoWrite(String::new(), pipe.upgrade()?, entry.upgrade()?),
            Self::FifoReadWrite(pipe, entry) => {
                FdKind::FifoReadWrite(String::new(), pipe.upgrade()?, entry.upgrade()?)
            }
            Self::Socket(socket) => FdKind::Socket(socket.upgrade()?),
            Self::RegularFile(file) => FdKind::RegularFile(file.upgrade()?),
            Self::Directory(directory) => FdKind::Directory(directory.upgrade()?),
            Self::PtyMaster(pair) => FdKind::PtyMaster(pair.upgrade()?),
            Self::PtySlave(pair) => FdKind::PtySlave(pair.upgrade()?),
            Self::Epoll(instance) => FdKind::Epoll(instance.upgrade()?),
            Self::StdIo(n) => FdKind::StdIo(*n),
            Self::Device(device) => FdKind::Device(*device),
            Self::VirtualDirectory => FdKind::DevfsDirectory,
            Self::ProcfsFile(file) => FdKind::ProcfsFile(file.upgrade()?),
        })
    }
}

impl WatchedFile {
    /// Whether every descriptor for the description is closed.
    pub(crate) fn is_closed(&self) -> bool {
        self.description.strong_count() == 0
    }

    pub(crate) fn description(&self) -> &Weak<OpenFileDescription> {
        &self.description
    }

    /// A temporary view of the file, as `FileDescriptor::try_snapshot` gives, or
    /// None once it is closed. It allocates nothing.
    pub(crate) fn view(&self) -> Option<FileDescriptor> {
        Some(FileDescriptor {
            description: self.description.upgrade()?,
            kind: self.kind.upgrade()?,
            flags: 0,
            namespace_node: None,
            opened: self.opened,
        })
    }
}

/// A new open description allocated before its backing object opens.
pub(crate) struct PreparedOpen {
    flags: u32,
    description: Arc<OpenFileDescription>,
}

impl PreparedOpen {
    pub(crate) fn finish(mut self, kind: FdKind) -> FileDescriptor {
        use crate::fs::devfs::DeviceType;
        // Only a newly prepared description acquires a count. Path handles
        // and the dynamic foreground alias own no numbered terminal.
        let number = match &kind {
            FdKind::Device(DeviceType::Console | DeviceType::Tty) | FdKind::StdIo(_) => Some(1),
            FdKind::Device(DeviceType::Vt(n)) => Some(usize::from(*n)),
            _ => None,
        };
        if let Some(n) = number.filter(|_| self.description.status_flags() & super::fd_flags::O_PATH == 0) {
            Arc::get_mut(&mut self.description).expect("private prepared open").vt =
                Some(VtOpen::new(n));
        }
        FileDescriptor {
            kind,
            flags: self.flags,
            description: self.description,
            namespace_node: None,
            opened: crate::tty::revoke::now(),
        }
    }
}

/// Borrows the original entry until publication. Dropping a preparation
/// releases only the copied bytes, with no change to either reference count.
struct PreparedDescriptor<'a> {
    source: &'a FileDescriptor,
    path: String,
}

impl PreparedDescriptor<'_> {
    fn snapshot(self) -> FileDescriptor {
        let source = self.source;
        FileDescriptor {
            kind: source.kind.copy_with_path(self.path),
            flags: source.flags,
            description: source.description.clone(),
            namespace_node: source.namespace_node.clone(),
            opened: source.opened,
        }
    }

    fn publish(self) -> FileDescriptor {
        let entry = self.snapshot();
        add_reference(&entry.kind);
        entry
    }
}

/// The slots of a file descriptor table.
///
/// Note: Uses SlabBox to allocate the fd array from a slab cache (O(1) alloc/free)
/// with fallback to the global heap. The array is about a page, too large for the stack.
enum FdSlots {
    Slab(SlabBox<[Option<FileDescriptor>; INITIAL_FDS]>),
    Heap(alloc::vec::Vec<Option<FileDescriptor>>),
}

impl core::ops::Deref for FdSlots {
    type Target = [Option<FileDescriptor>];
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Slab(slots) => &**slots,
            Self::Heap(slots) => slots,
        }
    }
}
impl core::ops::DerefMut for FdSlots {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Slab(slots) => &mut **slots,
            Self::Heap(slots) => slots,
        }
    }
}
impl FdSlots {
    fn try_empty_initial() -> Result<Self, i32> {
        if let Some(raw) = FD_TABLE_SLAB.alloc() {
            let slots = raw.cast::<Option<FileDescriptor>>();
            for i in 0..INITIAL_FDS {
                // SAFETY: the index is within the slab's descriptor array.
                unsafe { slots.add(i).write(None) };
            }
            // SAFETY: the loop initialized the array in the slab allocation.
            Ok(Self::Slab(unsafe {
                SlabBox::from_slab(slots.cast(), &FD_TABLE_SLAB)
            }))
        } else {
            SlabBox::try_heap_from_fn(|_| None).map(Self::Slab).map_err(|_| ENOMEM)
        }
    }

    /// Empty slots of the same form and number as these.
    fn try_empty_like(&self) -> Result<Self, i32> {
        match self {
            Self::Slab(_) => Self::try_empty_initial(),
            Self::Heap(slots) => {
                let mut empty = Vec::new();
                empty.try_reserve_exact(slots.len()).map_err(|_| ENOMEM)?;
                empty.resize_with(slots.len(), || None);
                Ok(Self::Heap(empty))
            }
        }
    }

    fn grow(&mut self, length: usize) -> Result<(), i32> {
        if length <= self.len() {
            return Ok(());
        }
        match self {
            Self::Heap(slots) => {
                slots.try_reserve(length - slots.len()).map_err(|_| 12)?;
                slots.resize_with(length, || None);
            }
            Self::Slab(slots) => {
                let mut larger = alloc::vec::Vec::new();
                larger.try_reserve_exact(length).map_err(|_| 12)?;
                for slot in slots.iter_mut() {
                    larger.push(slot.take());
                }
                larger.resize_with(length, || None);
                *self = Self::Heap(larger);
            }
        }
        Ok(())
    }
}

/// The descriptors `FdTableInner::take_all` took, each given once with its number.
pub struct TakenFds {
    slots: FdSlots,
    next: usize,
}

impl TakenFds {
    /// The descriptors not given yet.
    pub fn descriptors(&self) -> impl Iterator<Item = &FileDescriptor> {
        self.slots.iter().flatten()
    }
}

impl Iterator for TakenFds {
    type Item = (usize, FileDescriptor);
    fn next(&mut self) -> Option<Self::Item> {
        while let Some(slot) = self.slots.get_mut(self.next) {
            let fd = self.next;
            self.next += 1;
            if let Some(entry) = slot.take() {
                return Some((fd, entry));
            }
        }
        None
    }
}

/// `/dev/null` opened for reading and writing, three times, made before an
/// exec that runs a program with an identity its caller lacks commits. A
/// set-ID program must not find its standard input, output or error closed:
/// its first open would take that number, and output meant for the terminal
/// would land in a file the caller chose. The commit, which cannot fail,
/// gives each closed one of descriptors 0, 1 and 2 one of these
/// (`FdTableInner::open_closed_stdio`).
pub struct NullStdio([Option<FileDescriptor>; 3]);

impl NullStdio {
    /// No descriptors to open: the exec gains no identity.
    pub fn none() -> Self {
        Self([None, None, None])
    }

    pub fn try_new() -> Result<Self, u64> {
        let null = || FileDescriptor::try_opened(FdKind::Device(crate::fs::devfs::DeviceType::Null), status_flags::O_RDWR);
        Ok(Self([Some(null()?), Some(null()?), Some(null()?)]))
    }
}

/// Per-process file descriptor table.
///
/// Threads created with CLONE_FILES share one table (#1307). `prepare_copy`
/// prepares a private table, and `share` returns another handle to this one.
pub struct FdTable {
    shared: Arc<SharedFdTable>,
    /// The row's RLIMIT_NOFILE, which a change through this handle is held
    /// to: processes with limits of their own can share a table.
    limit: usize,
}

/// The table behind every `FdTable` handle that shares it.
///
/// A handle is reached through its `Process` row, and rows are only ever
/// reached under PROCESS_MANAGER, which therefore serializes every access to a
/// table through a row, however many rows' handles share it. A `&`/`&mut`
/// borrow taken through one handle lives no longer than the call that took
/// it, and no caller holds borrows through two rows of one thread group at
/// once.
///
/// A thread also reads its own table without that lock (`try_read_lockless`,
/// #1650), and `access` keeps such a reader and a change apart: a change made
/// under PROCESS_MANAGER marks the table with that hold (`process_manager_hold`)
/// and closes it to these readers until the hold ends, and a change waits
/// out a reader, which holds the table only while it copies what it needs.
struct SharedFdTable {
    inner: core::cell::UnsafeCell<FdTableInner>,
    /// 0 when no reader holds the table and no hold in progress has changed
    /// it; `LOCKLESS_READER` while a reader holds it; otherwise the hold that
    /// changed it, shifted left by one.
    access: AtomicU64,
}

/// `SharedFdTable::access`: a reader without PROCESS_MANAGER holds the table.
const LOCKLESS_READER: u64 = 1;

impl SharedFdTable {
    /// Close the table to readers without PROCESS_MANAGER for the rest of the
    /// hold in progress, waiting out one that holds it now.
    fn claim_for_change(&self) {
        let mine = crate::process::process_manager_hold() << 1;
        loop {
            let now = self.access.load(Ordering::Acquire);
            if now == mine {
                return;
            }
            if now == LOCKLESS_READER {
                core::hint::spin_loop();
                continue;
            }
            if self.access.compare_exchange(now, mine, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return;
            }
        }
    }
}

// SAFETY: see `SharedFdTable`: PROCESS_MANAGER serializes access through rows,
// and `access` keeps lock-free readers and changes apart.
unsafe impl Sync for SharedFdTable {}
// SAFETY: the table owns its descriptors; it may move to another CPU's context.
unsafe impl Send for SharedFdTable {}

impl core::ops::Deref for FdTable {
    type Target = FdTableInner;
    fn deref(&self) -> &FdTableInner {
        // SAFETY: see `SharedFdTable`.
        unsafe { &*self.shared.inner.get() }
    }
}

impl core::ops::DerefMut for FdTable {
    fn deref_mut(&mut self) -> &mut FdTableInner {
        self.shared.claim_for_change();
        // SAFETY: see `SharedFdTable`.
        let inner = unsafe { &mut *self.shared.inner.get() };
        // A closed table, which has no slots, stays closed.
        if !inner.fds.is_empty() {
            inner.allocation_limit = self.limit;
        }
        inner
    }
}

/// A thread's reference to its process's descriptor table, which does not
/// keep the table alive (`ThreadSignals::fd_table`).
#[derive(Clone)]
pub struct FdTableRef(alloc::sync::Weak<SharedFdTable>);

impl FdTableRef {
    /// The table, while its process still holds it.
    pub fn upgrade(&self) -> Option<FdTable> {
        // For reading alone: the handle that a change goes through is the row's.
        self.0.upgrade().map(|shared| FdTable { shared, limit: 0 })
    }
}

impl Default for FdTable {
    fn default() -> Self {
        Self::new()
    }
}

impl FdTable {
    /// Prepare the destination and inherited entries before adding references.
    /// The caller keeps its source borrow through installation.
    pub(crate) fn prepare_copy(&self, for_fork: bool) -> Result<PreparedFdTable<'_>, i32> {
        self.prepare_copy_where(|_, flags| !for_fork || super::fd_flags::inherited_on_fork(flags))
    }

    /// `prepare_copy` of the entries `keep` accepts, by number and
    /// descriptor flags.
    fn prepare_copy_where(&self, keep: impl Fn(usize, u32) -> bool) -> Result<PreparedFdTable<'_>, i32> {
        let inherited = || self.fds.iter().enumerate().filter_map(|(index, slot)| {
            slot.as_ref()
                .filter(|entry| keep(index, entry.flags))
                .map(|entry| (index, entry))
        });

        let table = Self::try_from_inner(FdTableInner {
            fds: self.fds.try_empty_like()?,
            allocation_limit: self.limit,
            // Reservations belong to opens in progress in the source table.
            reserved: Vec::new(),
        })?;

        let mut prepared = Vec::new();
        prepared.try_reserve_exact(inherited().count()).map_err(|_| ENOMEM)?;
        for (index, entry) in inherited() {
            prepared.push((index, entry.prepare_copy()?));
        }

        Ok(PreparedFdTable { table, entries: prepared })
    }

    /// The row's RLIMIT_NOFILE. Lowering a limit leaves already open
    /// descriptors usable.
    pub fn set_limit(&mut self, limit: u64) {
        self.limit = limit.min(MAX_FDS as u64) as usize;
    }

    fn try_from_inner(inner: FdTableInner) -> Result<Self, i32> {
        let limit = inner.allocation_limit;
        let shared = Arc::try_new(SharedFdTable {
            inner: core::cell::UnsafeCell::new(inner),
            access: AtomicU64::new(0),
        })
        .map_err(|_| ENOMEM)?;
        Ok(Self { shared, limit })
    }

    /// The table a new program starts with, or ENOMEM before anything is
    /// published (DEV-138). Init, with no parent table, gets descriptors 0,
    /// 1 and 2 on the console. A spawned child gets only its parent's
    /// descriptors 0, 1 and 2 that a fork and an exec would both keep
    /// (neither `FD_CLOFORK` nor `FD_CLOEXEC`), sharing their open file
    /// descriptions, so spawn grants no access its caller does not hold
    /// (#3420 review).
    pub(crate) fn try_for_new_program(parent: Option<&FdTable>) -> Result<Self, i32> {
        use super::fd_flags::{FD_CLOEXEC, FD_CLOFORK};
        match parent {
            None => Self::try_with_console(),
            Some(parent) => parent
                .prepare_copy_where(|fd, flags| fd <= STDERR as usize && flags & (FD_CLOEXEC | FD_CLOFORK) == 0)
                .map(PreparedFdTable::publish),
        }
    }

    /// Descriptors 0, 1 and 2 on the console, as `new` gives.
    fn try_with_console() -> Result<Self, i32> {
        Self::try_from_inner(FdTableInner::try_with_console()?)
    }

    fn from_inner(inner: FdTableInner) -> Self {
        Self {
            limit: inner.allocation_limit,
            shared: Arc::new(SharedFdTable {
                inner: core::cell::UnsafeCell::new(inner),
                access: AtomicU64::new(0),
            }),
        }
    }

    /// A reference to this table that does not keep it alive.
    pub fn downgrade(&self) -> FdTableRef {
        FdTableRef(Arc::downgrade(&self.shared))
    }

    /// Run `read` on the table without PROCESS_MANAGER (#1650). None when a
    /// hold of that lock in progress has changed the table, or another such
    /// reader keeps it past a few tries: the caller takes the lock.
    pub fn try_read_lockless<R>(&self, read: impl FnOnce(&FdTableInner) -> R) -> Option<R> {
        const TRIES: usize = 64;
        let shared = &self.shared;
        for _ in 0..TRIES {
            let now = shared.access.load(Ordering::Acquire);
            if now == LOCKLESS_READER {
                core::hint::spin_loop();
                continue;
            }
            if now != 0 && now >> 1 == crate::process::process_manager_hold() {
                return None;
            }
            if shared
                .access
                .compare_exchange(now, LOCKLESS_READER, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                // SAFETY: no change is in progress and none starts until the
                // reader releases the table (`claim_for_change`).
                let result = read(unsafe { &*shared.inner.get() });
                shared.access.store(0, Ordering::Release);
                return Some(result);
            }
        }
        None
    }

    /// Create a new file descriptor table with standard I/O pre-allocated
    pub fn new() -> Self {
        Self::from_inner(FdTableInner::new())
    }

    /// A table with no descriptors at all.
    pub fn empty() -> Self {
        Self::from_inner(FdTableInner::empty())
    }

    /// A handle to the one closed table: it has no slots, and none can be
    /// had. A thread that exits while others hold its table changes its handle
    /// for this one, which allocates nothing: the table is made at boot
    /// (`process::init`). A child that is not published yet has this one until
    /// its own is made.
    pub fn closed() -> Self {
        static CLOSED: spin::Once<FdTable> = spin::Once::new();
        CLOSED.call_once(|| {
            Self::from_inner(FdTableInner { fds: FdSlots::Heap(Vec::new()), allocation_limit: 0, reserved: Vec::new() })
        }).share()
    }

    /// Another handle to this same table (CLONE_FILES).
    pub fn share(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            limit: self.limit,
        }
    }

    /// Whether `other` is a handle to this same table.
    pub fn is_same_table(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// What stands for the table that this is a handle to (kcmp(2)).
    pub(crate) fn identity(&self) -> usize {
        Arc::as_ptr(&self.shared) as usize
    }

    /// Whether another row holds a handle to this table.
    pub fn is_shared(&self) -> bool {
        Arc::strong_count(&self.shared) > 1
    }

    /// Give this handle a table of its own: when another row shares the
    /// table (CLONE_FILES), the handle is replaced by a copy of it, whose
    /// descriptors refer to the same open file descriptions. Exec does this
    /// before it closes FD_CLOEXEC descriptors, so the closes, and every
    /// later change, leave the other rows' table alone.
    pub(crate) fn unshare(&mut self) -> Result<(), i32> {
        let mut room = ExecFdRoom::default();
        room.cover(self)?;
        self.unshare_into(room);
        Ok(())
    }

    /// `unshare` into `room`, which `ExecFdRoom::cover` grew for this table
    /// as it is now, so it makes no allocation and cannot be refused. The
    /// room goes unused when no other row shares the table any more.
    pub(crate) fn unshare_into(&mut self, room: ExecFdRoom) {
        if !self.is_shared() {
            return;
        }
        let ExecFdRoom { table, mut paths } = room;
        let mut private = table.expect("exec's descriptor room covers a shared table");
        {
            let inner = Arc::get_mut(&mut private.shared)
                .expect("private fd table")
                .inner
                .get_mut();
            for (index, slot) in self.fds.iter().enumerate() {
                let Some(source) = slot.as_ref() else {
                    continue;
                };
                let mut path = String::new();
                if let Some(owned) = source.kind.owned_path().filter(|owned| !owned.is_empty()) {
                    let at = paths
                        .iter()
                        .position(|(held, buffer)| *held == index && buffer.capacity() >= owned.len())
                        .expect("exec's descriptor room holds this descriptor's path");
                    path = core::mem::take(&mut paths[at].1);
                    path.push_str(owned);
                }
                inner.fds[index] = Some(PreparedDescriptor { source, path }.publish());
            }
        }
        private.limit = self.limit;
        *self = private;
    }
}

/// Room for exec's descriptor-table unshare (`FdTable::unshare_into`), made
/// before exec ends the other threads of its process, so the commit after
/// that kill does not allocate (E1-13, DEV-98(2)). A CLONE_FILES sharer
/// outside the process can still change the table in between, so the
/// commit grows the room again (`cover`) to what the table needs then; a
/// refusal of that growth ends the process (`syscall::exec_point`).
#[derive(Default)]
pub(crate) struct ExecFdRoom {
    /// The private table, with no descriptors and at least the shared
    /// table's slots.
    table: Option<FdTable>,
    /// A buffer for each slot whose descriptor owns a path, by slot index.
    paths: Vec<(usize, String)>,
}

impl ExecFdRoom {
    /// Room sized for `table` as it is now.
    pub(crate) fn try_prepare(table: &FdTable) -> Result<Self, i32> {
        let mut room = Self::default();
        room.cover(table)?;
        Ok(room)
    }

    /// Grow the room to what `table` needs now: no room while no other row
    /// shares it, otherwise its slots and a buffer for each owned path. A
    /// refusal keeps what was grown, which covers no less than before.
    pub(crate) fn cover(&mut self, table: &FdTable) -> Result<(), i32> {
        if !table.is_shared() {
            return Ok(());
        }
        match self.table.as_mut() {
            None => {
                self.table = Some(FdTable::try_from_inner(FdTableInner {
                    fds: table.fds.try_empty_like()?,
                    allocation_limit: table.limit,
                    reserved: Vec::new(),
                })?);
            }
            Some(private) => Arc::get_mut(&mut private.shared)
                .expect("private fd table")
                .inner
                .get_mut()
                .fds
                .grow(table.fds.len())?,
        }
        let needs = || {
            table.fds.iter().enumerate().filter_map(|(index, slot)| {
                let len = slot.as_ref()?.kind.owned_path()?.len();
                (len > 0).then_some((index, len))
            })
        };
        let missing = |paths: &[(usize, String)], index: usize, len: usize| {
            !paths.iter().any(|(held, buffer)| *held == index && buffer.capacity() >= len)
        };
        let count = needs().filter(|&(index, len)| missing(&self.paths, index, len)).count();
        self.paths.try_reserve(count).map_err(|_| ENOMEM)?;
        for (index, len) in needs() {
            if missing(&self.paths, index, len) {
                let mut buffer = String::new();
                buffer.try_reserve_exact(len).map_err(|_| ENOMEM)?;
                crate::task::fallible::push_reserved(&mut self.paths, (index, buffer));
            }
        }
        Ok(())
    }
}

/// An unpublished table and its prepared entries. The source stays borrowed
/// so its slots cannot change before the new table is filled.
pub(crate) struct PreparedFdTable<'a> {
    table: FdTable,
    entries: Vec<(usize, PreparedDescriptor<'a>)>,
}

impl PreparedFdTable<'_> {
    pub(crate) fn publish(mut self) -> FdTable {
        let inner = Arc::get_mut(&mut self.table.shared)
            .expect("private fd table")
            .inner
            .get_mut();
        for (index, entry) in self.entries {
            inner.fds[index] = Some(entry.publish());
        }
        self.table
    }
}

/// Count one more descriptor entry for the object `kind` names, as dup, dup2,
/// fork and SCM_RIGHTS do when they create a second entry for it. Pipes,
/// FIFOs and PTYs keep their own counts; everything else (sockets included)
/// is counted by its `Arc`.
pub(crate) fn add_reference(kind: &FdKind) {
    match kind {
        FdKind::PipeRead(buffer) => buffer.lock().add_reader(),
        FdKind::PipeWrite(buffer) => buffer.lock().add_writer(),
        FdKind::FifoRead(_, buffer, entry) => {
            // Increment both FIFO entry reader count and pipe buffer reader count
            entry.lock().readers += 1;
            buffer.lock().add_reader();
        }
        FdKind::FifoReadWrite(_, buffer, entry) => {
            {
                let mut e = entry.lock();
                e.readers += 1;
                e.writers += 1;
            }
            {
                let mut p = buffer.lock();
                p.add_reader();
                p.add_writer();
            }
        }
        FdKind::FifoWrite(_, buffer, entry) => {
            // Increment both FIFO entry writer count and pipe buffer writer count
            entry.lock().writers += 1;
            buffer.lock().add_writer();
        }
        FdKind::PtyMaster(pair) => {
            // No logging - this runs during fork()
            pair.master_refcount
                .fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        }
        FdKind::PtySlave(pair) => {
            pair.slave_open();
        }
        _ => {}
    }
}

/// EINTR when the calling thread may not add to a descriptor table: an
/// exec by another thread of its process has marked it to end
/// (`ThreadSignals::exec_victim`), so the thread is dying and its caller
/// does not see what it would install (E1-13, DEV-101(5)). Additions to a
/// table run under PROCESS_MANAGER (`SharedFdTable`), as the mark's store
/// does (`terminate_peers_for_exec`), and exec tops up its descriptor room
/// (`ExecFdRoom::cover`) in a later hold of that lock, after the marks are
/// published. So an addition by a thread of the process either comes
/// before the mark, and is counted in that top-up, or sees the mark and is
/// refused. A sharer outside the process can still grow the table past
/// exec's room (DEV-98(2)).
pub(crate) fn refuse_marked_installer() -> Result<(), i32> {
    if crate::task::thread::current_thread_exec_victim() {
        return Err(EINTR);
    }
    Ok(())
}

/// The table has another descriptor than before the system call, so the call is not
/// made again when it finds no memory (`memory::oom::note_changed`).
#[inline]
fn note_changed() {
    #[cfg(target_os = "breenix")]
    crate::memory::oom::note_changed();
}

/// The descriptors of an `FdTable`.
pub struct FdTableInner {
    /// The file descriptors (None = unused slot)
    fds: FdSlots,
    /// The limit of the row that makes the change in progress (`FdTable::limit`).
    allocation_limit: usize,
    /// Free slots an open holds for the descriptor it installs once it has
    /// changed the disk (`reserve_slot`). No other allocation takes them.
    reserved: alloc::vec::Vec<usize>,
}

impl FdTableInner {
    /// A table with standard I/O pre-allocated.
    fn new() -> Self {
        let mut table = Self::empty();
        // Pre-allocate stdin, stdout, stderr
        table.fds[STDIN as usize] = Some(FileDescriptor::new(FdKind::StdIo(STDIN)));
        table.fds[STDOUT as usize] = Some(FileDescriptor::new(FdKind::StdIo(STDOUT)));
        table.fds[STDERR as usize] = Some(FileDescriptor::new(FdKind::StdIo(STDERR)));
        table
    }

    /// `new`, giving ENOMEM rather than a panic when the slots or an open
    /// file description cannot be allocated.
    fn try_with_console() -> Result<Self, i32> {
        let mut table = Self::try_empty()?;
        table.fds[STDIN as usize] = Some(FileDescriptor::try_with_flags(FdKind::StdIo(STDIN), 0, 0)?);
        table.fds[STDOUT as usize] = Some(FileDescriptor::try_with_flags(FdKind::StdIo(STDOUT), 0, 0)?);
        table.fds[STDERR as usize] = Some(FileDescriptor::try_with_flags(FdKind::StdIo(STDERR), 0, 0)?);
        Ok(table)
    }

    /// A table with no descriptors.
    fn try_empty() -> Result<Self, i32> {
        Ok(Self {
            fds: FdSlots::try_empty_initial()?,
            allocation_limit: DEFAULT_LIMIT,
            reserved: Vec::new(),
        })
    }

    fn empty() -> Self {
        Self::try_empty().unwrap_or_else(|_| {
            alloc::alloc::handle_alloc_error(core::alloc::Layout::new::<
                [Option<FileDescriptor>; INITIAL_FDS],
            >())
        })
    }

    /// Take the slots, with their descriptors, out of the table, leaving it
    /// closed. An exit, which cannot fail, does this under
    /// PROCESS_MANAGER and closes the descriptors once it has released the
    /// lock, so it allocates nothing.
    pub fn take_all(&mut self) -> TakenFds {
        self.allocation_limit = 0;
        TakenFds { slots: core::mem::replace(&mut self.fds, FdSlots::Heap(Vec::new())), next: 0 }
    }

    /// Give each of descriptors 0, 1 and 2 that is closed, and not held by
    /// `reserve_slot`, one of `stdio`'s `/dev/null` descriptors.
    pub fn open_closed_stdio(&mut self, stdio: NullStdio) {
        for (fd, entry) in stdio.0.into_iter().enumerate() {
            if fd < self.fds.len() && self.fds[fd].is_none() && !self.reserved.contains(&fd) {
                self.fds[fd] = entry;
            }
        }
    }

    /// Allocate a new file descriptor with the given kind
    /// Returns the fd number on success, or an error code
    pub fn alloc(&mut self, kind: FdKind) -> Result<i32, i32> {
        self.alloc_at_least(0, kind)
    }

    /// Allocate a new file descriptor >= min_fd
    pub fn alloc_at_least(&mut self, min_fd: i32, kind: FdKind) -> Result<i32, i32> {
        let slot = self.free_slot(min_fd.max(0) as usize)?;
        self.fds[slot] = Some(FileDescriptor::new(kind));
        note_changed();
        Ok(slot as i32)
    }

    /// Hold the lowest free slot below the soft limit, growing the table now
    /// if that is what it takes, for a descriptor installed later with
    /// `install_reserved`. No other allocation takes the slot meanwhile, even
    /// one by a thread sharing the table (CLONE_FILES), so the install needs
    /// no memory and cannot fail. None at the limit or when the table cannot
    /// grow.
    pub fn reserve_slot(&mut self) -> Option<i32> {
        let slot = self.free_slot(0).ok()?;
        self.reserved.try_reserve(1).ok()?;
        self.reserved.push(slot);
        Some(slot as i32)
    }

    /// `reserve_slot`, giving the reason when no slot can be held: EMFILE at
    /// the limit, ENOMEM when the table cannot grow.
    pub fn try_reserve_slot(&mut self) -> Result<i32, i32> {
        let slot = self.free_slot(0)?;
        self.reserved.try_reserve(1).map_err(|_| 12)?;
        self.reserved.push(slot);
        Ok(slot as i32)
    }

    /// Install `entry` in slot `fd`, held by `reserve_slot`. Hands the entry
    /// back when the slot is not held, so the caller keeps what it counts.
    /// A thread exec's kill marked gives the slot back and gets the entry
    /// back (`refuse_marked_installer`).
    pub fn install_held(&mut self, fd: i32, entry: FileDescriptor) -> Result<i32, FileDescriptor> {
        if refuse_marked_installer().is_err() {
            self.release_reserved(fd);
            return Err(entry);
        }
        let Some(index) = self.reserved.iter().position(|&slot| slot as i32 == fd) else {
            return Err(entry);
        };
        let slot = self.reserved.swap_remove(index);
        self.fds[slot] = Some(entry);
        note_changed();
        Ok(fd)
    }

    /// Install `entry` in slot `fd`, held by `reserve_slot`. A slot that is
    /// not held is allocated as `alloc_with_entry` would. A thread exec's
    /// kill marked gives the slot back and gets EINTR
    /// (`refuse_marked_installer`).
    pub fn install_reserved(&mut self, fd: i32, entry: FileDescriptor) -> Result<i32, i32> {
        if let Err(errno) = refuse_marked_installer() {
            self.release_reserved(fd);
            return Err(errno);
        }
        let Some(index) = self.reserved.iter().position(|&slot| slot as i32 == fd) else {
            return self.alloc_with_entry(entry);
        };
        let slot = self.reserved.swap_remove(index);
        self.fds[slot] = Some(entry);
        note_changed();
        Ok(fd)
    }

    /// Give back slot `fd`, held by `reserve_slot` for an open that failed.
    pub fn release_reserved(&mut self, fd: i32) {
        self.reserved.retain(|&slot| slot as i32 != fd);
    }

    /// The lowest free slot from `start`, growing the table if it takes
    /// that. EINTR for a thread exec's kill marked
    /// (`refuse_marked_installer`), EMFILE at the limit, ENOMEM when the
    /// table cannot grow.
    fn free_slot(&mut self, start: usize) -> Result<usize, i32> {
        refuse_marked_installer()?;
        let end = self.allocation_limit.min(self.fds.len());
        if let Some(slots) = self.fds.get(start..end) {
            if let Some(offset) = slots.iter().enumerate().position(|(offset, slot)| {
                slot.is_none() && !self.reserved.contains(&(start + offset))
            }) {
                return Ok(start + offset);
            }
        }
        let slot = start.max(self.fds.len());
        if slot >= self.allocation_limit {
            return Err(24);
        }
        let capacity = self
            .fds
            .len()
            .saturating_mul(2)
            .max(slot + 1)
            .min(self.allocation_limit);
        self.fds.grow(capacity)?;
        Ok(slot)
    }

    /// Allocate a pre-configured entry, as used by pipe2.
    pub fn alloc_with_entry(&mut self, entry: FileDescriptor) -> Result<i32, i32> {
        let slot = self.free_slot(0)?;
        self.fds[slot] = Some(entry);
        note_changed();
        Ok(slot as i32)
    }

    /// Get a reference to a file descriptor
    pub fn get(&self, fd: i32) -> Option<&FileDescriptor> {
        if fd < 0 || fd as usize >= self.fds.len() {
            return None;
        }
        self.fds[fd as usize].as_ref()
    }

    /// Path handles remain visible to metadata and descriptor operations,
    /// but have no I/O endpoint, even when they hold a directory open.
    pub fn get_io(&self, fd: i32) -> Option<&FileDescriptor> {
        self.get(fd).filter(|entry| entry.status_flags() & super::fd_flags::O_PATH == 0)
    }

    /// The entry read(2) may use (`FileDescriptor::allows_io`), or EBADF.
    pub fn get_for_read(&self, fd: i32) -> Option<&FileDescriptor> {
        self.get(fd).filter(|entry| entry.allows_io(false))
    }

    /// The entry write(2) may use, as `get_for_read`.
    pub fn get_for_write(&self, fd: i32) -> Option<&FileDescriptor> {
        self.get(fd).filter(|entry| entry.allows_io(true))
    }

    /// A missing entry gives poll POLLNVAL and select EBADF before parking.
    pub(crate) fn poll_snapshots(
        &self,
        fds: impl ExactSizeIterator<Item = i32>,
    ) -> Result<Vec<Option<FileDescriptor>>, i32> {
        FileDescriptor::try_snapshots(fds.map(|fd| self.get_io(fd)))
    }

    /// Get a mutable reference to a file descriptor (used by fcntl)
    #[allow(dead_code)]
    pub fn get_mut(&mut self, fd: i32) -> Option<&mut FileDescriptor> {
        if fd < 0 || fd as usize >= self.fds.len() {
            return None;
        }
        self.fds[fd as usize].as_mut()
    }

    /// Close a file descriptor
    /// Returns the closed FileDescriptor on success, or an error code
    pub fn close(&mut self, fd: i32) -> Result<FileDescriptor, i32> {
        if fd < 0 || fd as usize >= self.fds.len() {
            return Err(9); // EBADF - bad file descriptor
        }
        self.fds[fd as usize].take().ok_or(9) // EBADF
    }

    /// Duplicate a file descriptor to a specific slot
    /// Used for dup2() and dup3(). The new descriptor shares the open file
    /// description and gets the supplied descriptor flags.
    pub fn dup2(
        &mut self,
        old_fd: i32,
        new_fd: i32,
        descriptor_flags: u32,
    ) -> Result<(i32, Option<FileDescriptor>), i32> {
        refuse_marked_installer()?;
        if old_fd < 0 || old_fd as usize >= self.fds.len() {
            return Err(9); // EBADF
        }
        if new_fd < 0 || new_fd as usize >= MAX_FDS {
            return Err(9); // EBADF
        }

        // Per POSIX: if old_fd == new_fd, just verify old_fd is valid and return it
        // This avoids a race condition where close_read/close_write followed by
        // add_reader/add_writer would temporarily set the count to zero
        if old_fd == new_fd {
            // Verify old_fd is valid
            if self.fds[old_fd as usize].is_none() {
                return Err(9); // EBADF
            }
            return Ok((new_fd, None));
        }

        // Equal descriptors allocate nothing, including when the limit was lowered.
        if new_fd as usize >= self.allocation_limit {
            return Err(9);
        }
        // A slot an open in progress holds is busy (Linux: EBUSY).
        if self.reserved.contains(&(new_fd as usize)) {
            return Err(16);
        }

        if self.fds[old_fd as usize].is_none() {
            return Err(9);
        }
        self.fds.grow(new_fd as usize + 1)?;
        let mut entry = self.fds[old_fd as usize]
            .as_ref()
            .ok_or(9)?
            .prepare_copy()?
            .publish();
        entry.flags = descriptor_flags;

        // The caller closes the overwritten entry outside PM, after the new
        // endpoint reference is established.
        let overwritten = self.fds[new_fd as usize].replace(entry);
        note_changed();
        Ok((new_fd, overwritten))
    }

    /// Duplicate a file descriptor to the lowest available slot
    /// Used for dup() syscall
    pub fn dup(&mut self, old_fd: i32) -> Result<i32, i32> {
        self.dup_at_least(old_fd, 0, false)
    }

    /// Duplicate a file descriptor to slot >= min_fd
    /// Used for fcntl F_DUPFD and F_DUPFD_CLOEXEC
    /// Note: POSIX says dup/F_DUPFD clear FD_CLOEXEC on the new fd
    pub fn dup_at_least(
        &mut self,
        old_fd: i32,
        min_fd: i32,
        set_cloexec: bool,
    ) -> Result<i32, i32> {
        if old_fd < 0 || old_fd as usize >= self.fds.len() {
            return Err(9); // EBADF
        }
        if min_fd < 0 || min_fd as usize >= self.allocation_limit {
            return Err(22); // EINVAL
        }

        if self.fds[old_fd as usize].is_none() {
            return Err(9);
        }
        let free_slot = self.free_slot(min_fd as usize)?;
        let mut entry = self.fds[old_fd as usize]
            .as_ref()
            .ok_or(9)?
            .prepare_copy()?
            .publish();
        entry.flags = if set_cloexec { flags::FD_CLOEXEC } else { 0 };
        self.fds[free_slot] = Some(entry);
        note_changed();
        Ok(free_slot as i32)
    }

    /// Get file descriptor flags (for F_GETFD)
    pub fn get_fd_flags(&self, fd: i32) -> Result<u32, i32> {
        self.get(fd).map(|e| e.flags).ok_or(9) // EBADF
    }

    /// Set file descriptor flags (for F_SETFD)
    pub fn set_fd_flags(&mut self, fd: i32, flags: u32) -> Result<(), i32> {
        self.get_mut(fd).map(|e| e.flags = flags).ok_or(9) // EBADF
    }

    /// Get the open file description's access mode and status flags (for F_GETFL)
    pub fn get_status_flags(&self, fd: i32) -> Result<u32, i32> {
        self.get(fd).map(|e| e.status_flags()).ok_or(9) // EBADF
    }

    /// Count the number of open file descriptors
    pub(crate) fn numbers(&self) -> impl Iterator<Item = usize> + '_ {
        self.fds
            .iter()
            .enumerate()
            .filter_map(|(n, slot)| slot.as_ref().map(|_| n))
    }

    pub fn open_fd_count(&self) -> usize {
        self.fds.iter().filter(|slot| slot.is_some()).count()
    }

    /// Count the open descriptors marked FD_CLOEXEC: those an exec closes
    /// (`close_cloexec`), and so the room its deferred closes need.
    pub fn cloexec_fd_count(&self) -> usize {
        self.fds
            .iter()
            .flatten()
            .filter(|fd| fd.flags & flags::FD_CLOEXEC != 0)
            .count()
    }

    /// The kinds of the open descriptors.
    pub fn kinds(&self) -> impl Iterator<Item = &FdKind> {
        self.fds.iter().flatten().map(|entry| &entry.kind)
    }

    /// Close all file descriptors marked with FD_CLOEXEC.
    /// Called during exec() per POSIX semantics.
    /// Properly decrements pipe/fifo reference counts.
    ///
    /// Takes them into the room `closes` holds, without allocating. Any past
    /// that room stay in the table, still marked, for the exec to close
    /// after its commit (`take_one_cloexec`, `exec::close_remaining_cloexec`).
    pub fn close_cloexec(&mut self, pid: crate::process::ProcessId, closes: &mut DeferredFdCloses) {
        for i in 0..self.fds.len() {
            if closes.entries.len() == closes.entries.capacity() {
                return;
            }
            let should_close = self.fds[i]
                .as_ref()
                .map(|fd| (fd.flags & flags::FD_CLOEXEC) != 0)
                .unwrap_or(false);
            if should_close {
                if let Some(entry) = self.fds[i].take() {
                    if let FdKind::Ipc(object) = &entry.kind {
                        object.on_close(pid);
                    }
                    crate::task::fallible::push_reserved(&mut closes.entries, (i, entry));
                }
            }
        }
    }

    /// Take the lowest descriptor still marked FD_CLOEXEC out of the table,
    /// for its caller to close outside PROCESS_MANAGER: one `close_cloexec`
    /// had no room for. `pid` is the IPC close owner, as for `close_cloexec`.
    pub fn take_one_cloexec(&mut self, pid: crate::process::ProcessId) -> Option<(usize, FileDescriptor)> {
        let index = self
            .fds
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|fd| fd.flags & flags::FD_CLOEXEC != 0))?;
        let entry = self.fds[index].take()?;
        if let FdKind::Ipc(object) = &entry.kind {
            object.on_close(pid);
        }
        Some((index, entry))
    }

    /// Set file status flags (for F_SETFL) on the open file description, so
    /// every descriptor sharing it sees them. Only modifies O_NONBLOCK and
    /// O_APPEND; the access mode and other flags are ignored.
    pub fn set_status_flags(&mut self, fd: i32, flags: u32) -> Result<(), i32> {
        self.get(fd).ok_or(9)?.set_status_flags(flags); // EBADF
        Ok(())
    }
}

/// Drop implementation for FdTable
///
/// When a process exits and its FdTable is dropped, we need to properly
/// decrement pipe reader/writer counts for any open pipe fds. This ensures
/// that when all writers close, readers get EOF instead of EAGAIN.
///
/// Sockets are released by their own Drop when the last Arc reference goes.
impl Drop for FdTableInner {
    fn drop(&mut self) {
        log::debug!("FdTable::drop() - closing all fds and decrementing pipe counts");
        for i in 0..self.fds.len() {
            if let Some(fd_entry) = self.fds[i].take() {
                match fd_entry.kind {
                    FdKind::Ipc(_) => {}
                    FdKind::PipeRead(buffer) => {
                        let notifications = buffer.lock().close_read();
                        notifications.deliver();
                        log::debug!("FdTable::drop() - closed pipe read fd {}", i);
                    }
                    FdKind::PipeWrite(buffer) => {
                        let notifications = buffer.lock().close_write();
                        notifications.deliver();
                        log::debug!("FdTable::drop() - closed pipe write fd {}", i);
                    }
                    FdKind::Socket(_) => {
                        // The last reference releases the socket; under PM
                        // the release waits for the reclamation boundary.
                    }
                    FdKind::StdIo(_) => {
                        // StdIo doesn't need cleanup
                    }
                    FdKind::RegularFile(_) => {
                        // Regular file cleanup handled by Arc refcount
                        log::debug!("FdTable::drop() - releasing regular file fd {}", i);
                    }
                    FdKind::Directory(_) => {
                        // Directory cleanup handled by Arc refcount
                        log::debug!("FdTable::drop() - releasing directory fd {}", i);
                    }
                    FdKind::Device(_) => {
                        // Device files don't need cleanup
                        log::debug!("FdTable::drop() - releasing device fd {}", i);
                    }
                    FdKind::DevfsDirectory => {
                        // Devfs directory doesn't need cleanup
                        log::debug!("FdTable::drop() - releasing devfs directory fd {}", i);
                    }
                    FdKind::DevptsDirectory => {
                        // Devpts directory doesn't need cleanup
                        log::debug!("FdTable::drop() - releasing devpts directory fd {}", i);
                    }
                    FdKind::PtyMaster(pair) => crate::tty::pty::close_master_ref(&pair),
                    FdKind::PtySlave(pair) => crate::tty::pty::close_slave_ref(&pair),
                    FdKind::FifoRead(path, buffer, entry) => {
                        // Decrement FIFO reader count and pipe buffer reader count
                        super::fifo::close_fifo_read(&entry);
                        let notifications = buffer.lock().close_read();
                        notifications.deliver();
                        log::debug!("FdTable::drop() - closed FIFO read fd {} ({})", i, path);
                    }
                    FdKind::FifoReadWrite(_, buffer, entry) => {
                        super::fifo::close_fifo_read(&entry);
                        super::fifo::close_fifo_write(&entry);
                        let read = buffer.lock().close_read();
                        read.deliver();
                        let write = buffer.lock().close_write();
                        write.deliver();
                    }
                    FdKind::FifoWrite(path, buffer, entry) => {
                        // Decrement FIFO writer count and pipe buffer writer count
                        super::fifo::close_fifo_write(&entry);
                        let notifications = buffer.lock().close_write();
                        notifications.deliver();
                        log::debug!("FdTable::drop() - closed FIFO write fd {} ({})", i, path);
                    }
                    FdKind::ProcfsFile(_) => {
                        // Procfs files are purely in-memory, nothing to clean up
                    }
                    FdKind::ProcfsDirectory { .. } => {
                        // Procfs directory doesn't need cleanup
                    }
                    FdKind::Epoll(_) => {
                        // The instance goes with its last descriptor.
                    }
                }
            }
        }
    }
}

/// Caller-owned exec cleanup, declared before any process-manager guard.
/// Reverse local destruction order releases PM before this performs cleanup,
/// including error returns after descriptors have been extracted.
#[must_use]
#[derive(Default)]
pub struct DeferredFdCloses {
    entries: alloc::vec::Vec<(usize, FileDescriptor)>,
}

impl DeferredFdCloses {
    pub fn try_reserve(&mut self, count: usize) -> Result<(), &'static str> {
        self.entries.try_reserve(count).map_err(|_| "Out of memory for exec descriptor closes")
    }

    /// The closes this holds room for beyond those it holds (boot-test exec
    /// oracles, `ExecRoom::swap_closes`).
    pub fn room(&self) -> usize {
        self.entries.capacity() - self.entries.len()
    }

    /// Grow the room `try_reserve` made to `count` closes, allocating only
    /// when it holds fewer: exec's check at its kill (`recheck_exec_room`),
    /// for a table that changed after the room was made (E1-13, DEV-98(2)).
    /// The commit does not grow it: `close_cloexec` stops at the room.
    pub fn cover(&mut self, count: usize) -> Result<(), &'static str> {
        self.try_reserve(count)
    }

    /// Drop the record locks `owner` holds on the files these descriptors
    /// referred to: closing any descriptor for a file releases them.
    pub fn release_record_locks(&self, owner: u64) {
        for (_, entry) in &self.entries {
            crate::fs::locks::release_closed(owner, &entry.kind);
        }
    }
}

impl Drop for DeferredFdCloses {
    fn drop(&mut self) {
        crate::task::process_task::close_extracted_fds(core::mem::take(&mut self.entries));
    }
}
