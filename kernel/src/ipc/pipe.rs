//! Pipe buffer implementation
//!
//! Pipes provide unidirectional byte streams for inter-process communication.
//! This module implements the kernel-side pipe buffer that connects the
//! read and write ends of a pipe.

use super::user_ledger::{Refused, UserCharge, UserLedger};
use crate::ipc::sleep_mutex::SleepMutex;
use crate::syscall::errno::{EAGAIN, EBUSY, EFAULT, ENFILE, ENOMEM, EPERM, EPIPE};
use crate::syscall::userptr::write_user_prefix;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

static NEXT_PIPE_INODE: AtomicU64 = AtomicU64::new(1000);

/// Writes at or below this limit are indivisible; this is not the capacity.
pub const PIPE_BUF: usize = 4096;

/// Transfer outcomes stay distinct from userspace mode-dependent errno.
pub enum WriteAttempt {
    WouldBlock,
    BrokenPipe,
}

/// Owned close notifications. Deliver via `deliver()` after all PM/object
/// guards drop, or via `deliver_deferred()` when the caller cannot drop its
/// PM guard first (P-2/#919; see `Process::close_all_fds()`).
#[must_use = "close notifications must be delivered via deliver() or deliver_deferred()"]
pub struct CloseNotifications {
    /// The writers of a pipe that lost its last reader, or those who wait for the bytes
    /// of one that lost its last writer.
    writers: Option<Arc<WaitQueue>>,
}

impl CloseNotifications {
    /// Deliver an immediate wake. The caller must have already released the
    /// buffer's own lock (true by construction: `close_read()`/`close_write()`
    /// return an owned value, not a borrow) and must not be holding
    /// PROCESS_MANAGER, since this can acquire the scheduler lock directly
    /// (Level 1 under Level 2 is a lock-order violation; see `scheduler.rs`).
    pub fn deliver(self) {
        if let Some(queue) = self.writers {
            queue.notify_all();
        }
    }

    /// Deliver a wake from a context that still holds PROCESS_MANAGER (or any
    /// other lock that must not nest under SCHEDULER). Routes through the
    /// lock-free ISR wake buffer instead of acquiring the scheduler lock
    /// inline in the common case (the buffer's own full-buffer fallback can
    /// still take it); see `WaitQueue::notify_all_deferred()`.
    pub fn deliver_deferred(self) {
        if let Some(queue) = self.writers {
            queue.notify_all_deferred();
        }
    }
}

/// The capacity of a new pipe: pipe(7), "the default pipe capacity is 16 pages".
pub const PIPE_BUF_SIZE: usize = 65536;

/// pipe(7) /proc/sys/fs/pipe-max-size: "The default value for this file is
/// 1048576 (1 MiB)". An unprivileged F_SETPIPE_SZ may not exceed it.
pub const PIPE_MAX_SIZE: usize = 1 << 20;

/// fcntl(2) F_SETPIPE_SZ rounds a request below "the system page size" up to it.
const PAGE_SIZE: u64 = 4096;

/// pipe(7) /proc/sys/fs/pipe-user-pages-soft and -hard: how many pages the
/// pipes of an unprivileged user may have in all. Past the soft limit, a new
/// pipe is small and no pipe grows; past the hard limit there is no new pipe
/// either. 0 is no limit. The soft limit holds 1024 pipes of the default size.
pub static USER_PAGES_SOFT: AtomicUsize = AtomicUsize::new(16384);
pub static USER_PAGES_HARD: AtomicUsize = AtomicUsize::new(0);

/// The capacity of a new pipe past the soft limit: two pages, as on Linux.
/// (pipe(7) says one, which Linux before 5.14 gave.)
pub const SMALL_PIPE_SIZE: usize = 8192;

static USER_PAGES: UserLedger = UserLedger::new();

fn within(limit: &AtomicUsize, pages: usize) -> bool {
    let limit = limit.load(Ordering::Relaxed);
    limit == 0 || pages <= limit
}

/// Who makes or resizes a pipe.
#[derive(Clone, Copy)]
pub struct PipeUser {
    /// The real user, whom a pipe's pages are charged to for as long as it is.
    pub uid: crate::fs::attrs::Kuid,
    /// Whether the limits of pipe(7) do not hold for it: "privileged:
    /// CAP_SYS_RESOURCE or CAP_SYS_ADMIN" there.
    pub exempt: bool,
}

impl PipeUser {
    /// The kernel's own pipes, which no limit holds for.
    pub const KERNEL: Self = Self { uid: crate::fs::attrs::Kuid::ROOT, exempt: true };

    /// The capacity of a new pipe, and its charge.
    fn admit_pipe(self) -> Result<(usize, UserCharge), i32> {
        for (bytes, limit) in [(PIPE_BUF_SIZE, &USER_PAGES_SOFT), (SMALL_PIPE_SIZE, &USER_PAGES_HARD)] {
            let admit = |pages| self.exempt || within(limit, pages) && within(&USER_PAGES_HARD, pages);
            match USER_PAGES.charge(self.uid, bytes / PAGE_SIZE as usize, admit) {
                Ok(charge) => return Ok((bytes, charge)),
                Err(Refused::Limit) => {}
                Err(Refused::Memory) => return Err(ENOMEM),
            }
        }
        // pipe(2): "The user hard limit on memory that can be allocated for
        // pipes has been reached and the caller is not privileged".
        Err(ENFILE)
    }
}

/// Why `capacity_for` refuses a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapacityRefused {
    /// Above pipe-max-size without privilege: fcntl(2) EPERM.
    OverLimit,
    /// No capacity of that size can be described: fcntl(2) EINVAL.
    TooLarge,
}

/// fcntl(2) F_SETPIPE_SZ: the capacity a request for `requested` bytes gets,
/// "at least arg bytes" and at least a page. As fcntl(2) describes the
/// allocation, it is "the next higher power-of-two page-size multiple of the
/// requested size". `requested` is the call's unsigned int argument.
pub fn capacity_for(requested: u32, privileged: bool) -> Result<usize, CapacityRefused> {
    let pages = (u64::from(requested).max(1) + PAGE_SIZE - 1) / PAGE_SIZE;
    let bytes = pages.next_power_of_two() * PAGE_SIZE;
    if bytes > 1 << 31 {
        return Err(CapacityRefused::TooLarge);
    }
    if bytes > PIPE_MAX_SIZE as u64 && !privileged {
        return Err(CapacityRefused::OverLimit);
    }
    Ok(bytes as usize)
}

/// A pipe as its descriptors share it.
pub type Pipe = Arc<spin::Mutex<PipeBuffer>>;

/// Pipe buffer - a circular buffer with reader/writer tracking
pub struct PipeBuffer {
    /// One opaque pipefs identity shared by both ends, dup, fork and SCM_RIGHTS.
    inode: u64,
    /// Its owner, group, and permission bits, which fchown(2) and fchmod(2)
    /// change through either end.
    pub(crate) owner: (crate::fs::attrs::Kuid, crate::fs::attrs::Kgid),
    pub(crate) mode: u32,
    /// The buffer storage
    buffer: Vec<u8>,
    /// Its pages, charged to the user who made the pipe.
    charge: UserCharge,
    /// Read position in the circular buffer
    read_pos: usize,
    /// Write position in the circular buffer
    write_pos: usize,
    /// Number of bytes currently in the buffer
    len: usize,
    /// Number of active readers (0 = broken pipe on write)
    readers: usize,
    /// Number of active writers (0 = EOF on read)
    writers: usize,
    /// Last writer closed while readers remained. A new FIFO with no writer
    /// has EOF readiness but has not hung up; writer/read-session reopen clears it.
    hangup: bool,
    /// Threads waiting to read from this pipe
    read_waiters: Vec<u64>,
    /// Data writers, distinct from FIFO open waiters and legacy pipe readers.
    pub write_waiters: Arc<WaitQueue>,
    /// Those who wait for bytes and do not read them into memory of their own
    /// (splice(2), tee(2), and vmsplice(2)), once there was one.
    data_waiters: Option<Arc<WaitQueue>>,
    /// Held by the one reader that copies bytes out, from its `peek` to its
    /// `consume`. The copy can wait for a page, so this is not the buffer's lock.
    pub(crate) reading: Arc<SleepMutex<()>>,
    /// Changes on the read side (data written, a writer gone) and on the
    /// write side (data read, a reader gone), for edge-triggered epoll.
    rx_changes: u64,
    tx_changes: u64,
}

impl PipeBuffer {
    pub(crate) fn inode(&self) -> u64 {
        self.inode
    }

    /// fchown(2) or fchmod(2) through either end.
    pub(crate) fn change(
        &mut self,
        change: crate::fs::vfs::attributes::AttributeChange,
        cred: &crate::fs::permissions::Credentials,
    ) -> Result<(), crate::fs::errno::Errno> {
        const S_IFIFO: u32 = 0o010000;
        let mut metadata = (self.owner.0, self.owner.1, self.mode);
        crate::fs::vfs::attributes::change_metadata(&mut metadata, S_IFIFO, change, cred)?;
        (self.owner, self.mode) = ((metadata.0, metadata.1), metadata.2);
        Ok(())
    }

    /// Allocate an anonymous pipe with both endpoints for `user`, or fail as
    /// `try_new_zero_refs` does.
    pub fn try_new(user: PipeUser) -> Result<Self, i32> {
        let mut pipe = Self::try_new_zero_refs(user)?;
        pipe.readers = 1;
        pipe.writers = 1;
        Ok(pipe)
    }

    /// Allocate a FIFO buffer and its writer queue for `user`: ENOMEM on
    /// exhaustion, and ENFILE past the user's hard limit.
    pub fn try_new_zero_refs(user: PipeUser) -> Result<Self, i32> {
        let (capacity, charge) = user.admit_pipe()?;
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(capacity).map_err(|_| 12)?;
        buffer.resize(capacity, 0);
        Ok(PipeBuffer {
            charge,
            owner: (crate::fs::attrs::Kuid::ROOT, crate::fs::attrs::Kgid::ROOT),
            mode: 0o600,
            inode: NEXT_PIPE_INODE.fetch_add(1, Ordering::Relaxed),
            buffer,
            read_pos: 0,
            write_pos: 0,
            len: 0,
            readers: 0,
            writers: 0,
            hangup: false,
            read_waiters: Vec::new(),
            write_waiters: Arc::try_new(WaitQueue::new()).map_err(|_| 12)?,
            data_waiters: None,
            reading: Arc::try_new(SleepMutex::new(())).map_err(|_| 12)?,
            rx_changes: 0,
            tx_changes: 0,
        })
    }

    /// Read from the pipe buffer
    ///
    /// Returns:
    /// - Ok(n) where n > 0: n bytes were read
    /// - Ok(0): EOF (no writers remaining)
    /// - Err(11): EAGAIN - would block (buffer empty but writers exist)
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, i32> {
        let read = self.peek(buf)?;
        self.consume(read);
        Ok(read)
    }

    /// `read` that leaves the bytes in the pipe. `consume` takes them out once
    /// they are where they belong. A caller that lets go of the buffer's lock
    /// between the two holds `reading`.
    pub fn peek(&self, buf: &mut [u8]) -> Result<usize, i32> {
        if self.len == 0 {
            // Buffer is empty
            if self.writers == 0 {
                // No writers - EOF
                return Ok(0);
            } else {
                // Writers exist but no data - would block
                return Err(11); // EAGAIN
            }
        }

        Ok(self.peek_at(0, buf))
    }

    /// Fill `buf` with the bytes of the pipe after the first `at`: how many there were.
    pub fn peek_at(&self, at: usize, buf: &mut [u8]) -> usize {
        let read = buf.len().min(self.len.saturating_sub(at));
        let from = (self.read_pos + at) % self.buffer.len();
        // The bytes up to the end of the storage, and then those at its start.
        let (front, back) = buf[..read].split_at_mut(read.min(self.buffer.len() - from));
        front.copy_from_slice(&self.buffer[from..][..front.len()]);
        back.copy_from_slice(&self.buffer[..back.len()]);
        read
    }

    /// Take out the first `count` of the bytes that `peek` found.
    pub fn consume(&mut self, count: usize) {
        self.read_pos = (self.read_pos + count) % self.buffer.len();
        self.len -= count;
        self.tx_changes = self.tx_changes.wrapping_add(u64::from(count > 0));
        if count > 0 {
            self.write_waiters.notify_all();
        }
    }

    /// Write to the pipe buffer
    ///
    /// Returns:
    /// - Ok(n) where n > 0: n bytes were written
    /// - Err(32): EPIPE - broken pipe (no readers)
    /// - Err(11): EAGAIN - would block (buffer full)
    pub fn write(&mut self, buf: &[u8]) -> Result<usize, i32> {
        self.try_write(buf, false).map_err(|attempt| match attempt {
            WriteAttempt::WouldBlock => EAGAIN,
            WriteAttempt::BrokenPipe => EPIPE,
        })
    }

    /// Shared readiness: poll asks for one byte; an atomic writer asks for its complete request.
    pub fn has_write_space(&self, required: usize) -> bool {
        self.readers > 0 && (self.buffer.len() - self.len) >= required
    }

    /// The caller holds the buffer mutex for this entire check and copy.
    /// `atomic_request` describes the original request, even after progress.
    pub fn try_write(&mut self, buf: &[u8], atomic_request: bool) -> Result<usize, WriteAttempt> {
        if self.readers == 0 {
            return Err(WriteAttempt::BrokenPipe);
        }
        let required = if atomic_request { buf.len() } else { 1 };
        if !self.has_write_space(required) {
            return Err(WriteAttempt::WouldBlock);
        }
        let available = self.buffer.len() - self.len;

        // Write up to available space
        let written = buf.len().min(available);
        let (front, back) = buf[..written].split_at(written.min(self.buffer.len() - self.write_pos));
        self.buffer[self.write_pos..][..front.len()].copy_from_slice(front);
        self.buffer[..back.len()].copy_from_slice(back);
        self.write_pos = (self.write_pos + written) % self.buffer.len();

        self.len += written;

        // Wake any threads waiting to read
        self.rx_changes = self.rx_changes.wrapping_add(u64::from(written > 0));
        if written > 0 {
            self.wake_read_waiters();
            if let Some(queue) = &self.data_waiters {
                queue.notify_all();
            }
        }

        Ok(written)
    }

    /// Wake all threads waiting to read from this pipe
    fn wake_read_waiters(&mut self) {
        for tid in self.read_waiters.drain(..) {
            crate::task::scheduler::unblock_thread(tid);
        }
    }

    /// The queue of those who wait for bytes without a buffer, or ENOMEM.
    pub(crate) fn data_waiters(&mut self) -> Result<Arc<WaitQueue>, i32> {
        if self.data_waiters.is_none() {
            self.data_waiters = Some(Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM)?);
        }
        self.data_waiters.clone().ok_or(ENOMEM)
    }

    /// Check if pipe is readable (has data or EOF)
    #[allow(dead_code)]
    pub fn is_readable(&self) -> bool {
        self.len > 0 || self.writers == 0
    }

    /// Check if pipe is writable (has space and readers exist)
    #[allow(dead_code)]
    pub fn is_writable(&self) -> bool {
        self.has_write_space(1)
    }

    /// Close the read end of the pipe
    #[must_use]
    pub fn close_read(&mut self) -> CloseNotifications {
        let last_reader = self.readers == 1;
        if self.readers > 0 {
            self.readers -= 1;
            self.tx_changes = self.tx_changes.wrapping_add(1);
        }
        if self.readers == 0 {
            self.hangup = false;
        }
        CloseNotifications {
            writers: last_reader.then(|| self.write_waiters.clone()),
        }
    }

    /// Preserve legacy reader EOF notification; new writer-queue notifications
    /// are returned for delivery by the caller. The two legacy fault exits retain
    /// their existing read-waiter behavior (#919), outside the writer repair.
    #[must_use]
    pub fn close_write(&mut self) -> CloseNotifications {
        let last_writer = self.writers == 1;
        if self.writers > 0 {
            self.writers -= 1;
            self.rx_changes = self.rx_changes.wrapping_add(1);
            if self.writers == 0 {
                self.hangup = self.readers > 0;
                self.wake_read_waiters();
            }
        }
        CloseNotifications { writers: if last_writer { self.data_waiters.clone() } else { None } }
    }

    /// Add a reader (used when duplicating pipe read fds)
    pub fn add_reader(&mut self) {
        self.readers += 1;
    }

    /// Add a writer (used when duplicating pipe write fds)
    pub fn add_writer(&mut self) {
        self.writers += 1;
        self.hangup = false;
    }

    pub fn has_hung_up(&self) -> bool {
        self.hangup
    }

    /// The read-side and write-side change counts.
    pub fn edges(&self) -> (u64, u64) {
        (self.rx_changes, self.tx_changes)
    }

    /// Register a thread as waiting to read from this pipe.
    pub fn try_add_read_waiter(&mut self, tid: u64) -> Result<(), i32> {
        if !self.read_waiters.contains(&tid) {
            self.read_waiters.try_reserve(1).map_err(|_| 12)?;
            self.read_waiters.push(tid);
        }
        Ok(())
    }

    pub fn has_read_waiter(&self, tid: u64) -> bool {
        self.read_waiters.contains(&tid)
    }

    /// Unregister a thread from the read wait list
    #[allow(dead_code)]
    pub fn remove_read_waiter(&mut self, tid: u64) {
        self.read_waiters.retain(|&t| t != tid);
    }

    /// Check if the pipe has data or is at EOF (used for blocking decisions)
    pub fn has_data_or_eof(&self) -> bool {
        self.len > 0 || self.writers == 0
    }

    /// Get the number of bytes available to read
    #[allow(dead_code)]
    pub fn available(&self) -> usize {
        self.len
    }

    /// Get the space available for writing
    #[allow(dead_code)]
    pub fn space(&self) -> usize {
        self.buffer.len() - self.len
    }

    /// fcntl(2) F_GETPIPE_SZ: the capacity in bytes.
    pub fn capacity(&self) -> usize {
        self.buffer.len()
    }

    /// A zeroed ring of `capacity` bytes for `replace_storage`; it fails when
    /// the ring cannot be allocated (fcntl(2) ENOMEM). Call it without this
    /// pipe's lock held.
    pub fn try_zeroed_ring(capacity: usize) -> Option<Vec<u8>> {
        let mut ring = Vec::new();
        ring.try_reserve_exact(capacity).ok()?;
        ring.resize(capacity, 0);
        Some(ring)
    }

    /// fcntl(2) F_SETPIPE_SZ: make zeroed `storage` the ring, keeping the
    /// queued bytes in order, and return the old ring for the caller to free
    /// once it has released this pipe's lock. A ring smaller than the queued
    /// bytes is refused and handed back (fcntl(2) EBUSY).
    pub fn replace_storage(&mut self, mut storage: Vec<u8>) -> Result<Vec<u8>, Vec<u8>> {
        if storage.len() < self.len || storage.is_empty() {
            return Err(storage);
        }
        let first = self.len.min(self.buffer.len() - self.read_pos);
        storage[..first].copy_from_slice(&self.buffer[self.read_pos..self.read_pos + first]);
        storage[first..self.len].copy_from_slice(&self.buffer[..self.len - first]);
        let grew = storage.len() > self.buffer.len();
        let old = core::mem::replace(&mut self.buffer, storage);
        self.read_pos = 0;
        self.write_pos = self.len % self.buffer.len();
        if grew {
            // Room for writing appeared: the write side changed.
            self.tx_changes = self.tx_changes.wrapping_add(1);
            self.write_waiters.notify_all();
        }
        Ok(old)
    }

    /// F_SETPIPE_SZ by `user`: `replace_storage`, and the pages charged with it.
    /// A pipe grows only within the limits of pipe(7) (EPERM); it may always
    /// shrink. The ring that is not in use after is returned for the caller to
    /// free once it has released this pipe's lock.
    pub fn set_capacity(&mut self, storage: Vec<u8>, user: PipeUser) -> (Result<(), i32>, Vec<u8>) {
        let (was, will) = (self.buffer.len(), storage.len());
        if will < self.len {
            return (Err(EBUSY), storage);
        }
        let admit = |pages| {
            user.exempt || will <= was || within(&USER_PAGES_SOFT, pages) && within(&USER_PAGES_HARD, pages)
        };
        if !self.charge.change(will / PAGE_SIZE as usize, admit) {
            return (Err(EPERM), storage);
        }
        match self.replace_storage(storage) {
            Ok(old) => (Ok(()), old),
            Err(unused) => (Err(EBUSY), unused),
        }
    }

    /// Check if pipe has active readers (used by write to detect broken pipe)
    #[allow(dead_code)]
    pub fn has_readers(&self) -> bool {
        self.readers > 0
    }

    /// Check if pipe has active writers (used by read to detect EOF)
    #[allow(dead_code)]
    pub fn has_writers(&self) -> bool {
        self.writers > 0
    }
}

#[cfg(feature = "boot_tests")]
pub(crate) struct ObservedPipe(Arc<spin::Mutex<PipeBuffer>>);

#[cfg(feature = "boot_tests")]
impl ObservedPipe {
    pub(crate) fn matching_writers(
        own: &super::fd::FdKind,
        other: &super::fd::FdKind,
    ) -> Result<(Self, bool), u64> {
        use super::fd::FdKind;
        use crate::syscall::errno::{EINVAL, EPERM};

        let (buffer, fifo) = match own {
            FdKind::PipeWrite(buffer) => (buffer, false),
            FdKind::FifoWrite(_, buffer, _) => (buffer, true),
            _ => return Err(EINVAL as u64),
        };
        match other {
            FdKind::PipeWrite(other) | FdKind::FifoWrite(_, other, _)
                if Arc::ptr_eq(buffer, other) => Ok((Self(buffer.clone()), fifo)),
            _ => Err(EPERM as u64),
        }
    }

    pub(crate) fn identity(&self) -> u64 {
        Arc::as_ptr(&self.0) as u64
    }
}

#[cfg(feature = "boot_tests")]
pub(crate) struct PipeWriteObservation {
    pub queued: bool,
    pub occupancy: usize,
    pub capacity: usize,
}

/// Boot witness: snapshot the writer's queue membership and pipe usage together.
#[cfg(feature = "boot_tests")]
pub(crate) fn observe_pipe_writer(buffer: &ObservedPipe, tid: u64) -> PipeWriteObservation {
    let buffer = buffer.0.lock();
    PipeWriteObservation {
        queued: buffer.write_waiters.contains_waiter(tid),
        occupancy: buffer.available(),
        capacity: buffer.capacity(),
    }
}

/// What a pipe holds, up to `count` bytes, into the caller's memory at
/// `address`, through `piece`. It waits for no data: EAGAIN when the pipe is
/// empty, and 0 at the end of file. Bytes leave the pipe only once they have
/// reached the caller, so a read that meets memory it cannot write reports what
/// came before, or EFAULT, and loses nothing. Until then they are this reader's
/// alone: another one waits, as its memory is to get only bytes that its count
/// reports.
pub(crate) fn read_to_user(
    pipe: &spin::Mutex<PipeBuffer>,
    piece: &mut [u8],
    address: u64,
    count: usize,
) -> Result<usize, i32> {
    let reading = {
        let pipe = pipe.lock();
        if pipe.available() == 0 {
            // No reader has bytes in hand that it may leave here.
            return pipe.peek(&mut []);
        }
        pipe.reading.clone()
    };
    let _reading = reading.enter().map_err(|error| error as i32)?;
    let mut read = 0;
    loop {
        let want = (count - read).min(piece.len());
        let peeked = pipe.lock().peek(&mut piece[..want]);
        let found = match peeked {
            Ok(found) => found,
            Err(_) if read > 0 => return Ok(read),
            Err(error) => return Err(error),
        };
        if found == 0 {
            return Ok(read);
        }
        let copied = write_user_prefix(address + read as u64, piece.as_ptr(), found);
        if copied == 0 {
            return if read > 0 { Ok(read) } else { Err(EFAULT) };
        }
        pipe.lock().consume(copied);
        read += copied;
        if copied < found || found < piece.len() || read == count {
            return Ok(read);
        }
    }
}

/// Create a new pipe
///
/// Returns (read_buffer, write_buffer) where both point to the same underlying buffer
/// wrapped in Arc<Mutex> for shared access.
pub fn create_pipe(user: PipeUser) -> Result<(
    alloc::sync::Arc<spin::Mutex<PipeBuffer>>,
    alloc::sync::Arc<spin::Mutex<PipeBuffer>>,
), i32> {
    let pipe = PipeBuffer::try_new(user)?;
    let buffer = alloc::sync::Arc::try_new(spin::Mutex::new(pipe)).map_err(|_| 12)?;
    Ok((buffer.clone(), buffer))
}
