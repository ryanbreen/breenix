//! Pipe buffer implementation
//!
//! Pipes provide unidirectional byte streams for inter-process communication.
//! This module implements the kernel-side pipe buffer that connects the
//! read and write ends of a pipe.

use crate::syscall::errno::{EAGAIN, EPIPE};
use crate::task::waitqueue::WaitQueueHead;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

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
    writers: Option<Arc<WaitQueueHead>>,
}

impl CloseNotifications {
    /// Deliver an immediate wake. The caller must have already released the
    /// buffer's own lock (true by construction: `close_read()`/`close_write()`
    /// return an owned value, not a borrow) and must not be holding
    /// PROCESS_MANAGER, since this can acquire the scheduler lock directly
    /// (Level 1 under Level 2 is a lock-order violation; see `scheduler.rs`).
    pub fn deliver(self) {
        if let Some(queue) = self.writers {
            queue.wake_up();
        }
    }

    /// Deliver a wake from a context that still holds PROCESS_MANAGER (or any
    /// other lock that must not nest under SCHEDULER). Routes through the
    /// lock-free ISR wake buffer instead of acquiring the scheduler lock
    /// inline in the common case (the buffer's own full-buffer fallback can
    /// still take it); see `WaitQueueHead::wake_up_deferred()`.
    pub fn deliver_deferred(self) {
        if let Some(queue) = self.writers {
            queue.wake_up_deferred();
        }
    }
}

/// Default pipe buffer size (matches Linux)
pub const PIPE_BUF_SIZE: usize = 65536;

/// Pipe buffer - a circular buffer with reader/writer tracking
pub struct PipeBuffer {
    /// One opaque pipefs identity shared by both ends, dup, fork and SCM_RIGHTS.
    inode: u64,
    pub(crate) owner: (u32, u32),
    /// The buffer storage
    buffer: Vec<u8>,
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
    pub write_waiters: Arc<WaitQueueHead>,
    /// Changes on the read side (data written, a writer gone) and on the
    /// write side (data read, a reader gone), for edge-triggered epoll.
    rx_changes: u64,
    tx_changes: u64,
}

impl PipeBuffer {
    pub(crate) fn inode(&self) -> u64 {
        self.inode
    }

    /// Allocate an anonymous pipe with both endpoints.
    pub fn try_new() -> Result<Self, i32> {
        let mut pipe = Self::try_new_zero_refs()?;
        pipe.readers = 1;
        pipe.writers = 1;
        Ok(pipe)
    }

    /// Allocate a FIFO buffer and its writer queue with ENOMEM on exhaustion.
    pub fn try_new_zero_refs() -> Result<Self, i32> {
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(PIPE_BUF_SIZE).map_err(|_| 12)?;
        buffer.resize(PIPE_BUF_SIZE, 0);
        Ok(PipeBuffer {
            owner: (0, 0),
            inode: NEXT_PIPE_INODE.fetch_add(1, Ordering::Relaxed),
            buffer,
            read_pos: 0,
            write_pos: 0,
            len: 0,
            readers: 0,
            writers: 0,
            hangup: false,
            read_waiters: Vec::new(),
            write_waiters: Arc::try_new(WaitQueueHead::new()).map_err(|_| 12)?,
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

        // Read up to buf.len() bytes
        let to_read = buf.len().min(self.len);
        let mut read = 0;

        while read < to_read {
            buf[read] = self.buffer[self.read_pos];
            self.read_pos = (self.read_pos + 1) % PIPE_BUF_SIZE;
            read += 1;
        }

        self.len -= read;
        self.tx_changes = self.tx_changes.wrapping_add(u64::from(read > 0));
        if read > 0 {
            self.write_waiters.wake_up();
        }
        Ok(read)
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
        self.readers > 0 && (PIPE_BUF_SIZE - self.len) >= required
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
        let available = PIPE_BUF_SIZE - self.len;

        // Write up to available space
        let to_write = buf.len().min(available);
        let mut written = 0;

        while written < to_write {
            self.buffer[self.write_pos] = buf[written];
            self.write_pos = (self.write_pos + 1) % PIPE_BUF_SIZE;
            written += 1;
        }

        self.len += written;

        // Wake any threads waiting to read
        self.rx_changes = self.rx_changes.wrapping_add(u64::from(written > 0));
        if written > 0 {
            self.wake_read_waiters();
        }

        Ok(written)
    }

    /// Wake all threads waiting to read from this pipe
    fn wake_read_waiters(&mut self) {
        for tid in self.read_waiters.drain(..) {
            crate::task::scheduler::unblock_thread(tid);
        }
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
        if self.writers > 0 {
            self.writers -= 1;
            self.rx_changes = self.rx_changes.wrapping_add(1);
            if self.writers == 0 {
                self.hangup = self.readers > 0;
                self.wake_read_waiters();
            }
        }
        CloseNotifications { writers: None }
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
        PIPE_BUF_SIZE - self.len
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
}

/// Boot witness: snapshot the writer's queue membership and pipe usage together.
#[cfg(feature = "boot_tests")]
pub(crate) fn observe_pipe_writer(buffer: &ObservedPipe, tid: u64) -> PipeWriteObservation {
    let buffer = buffer.0.lock();
    PipeWriteObservation {
        queued: buffer.write_waiters.contains_waiter(tid),
        occupancy: buffer.available(),
    }
}

/// Create a new pipe
///
/// Returns (read_buffer, write_buffer) where both point to the same underlying buffer
/// wrapped in Arc<Mutex> for shared access.
pub fn create_pipe() -> Result<(
    alloc::sync::Arc<spin::Mutex<PipeBuffer>>,
    alloc::sync::Arc<spin::Mutex<PipeBuffer>>,
), i32> {
    let pipe = PipeBuffer::try_new()?;
    let buffer = alloc::sync::Arc::try_new(spin::Mutex::new(pipe)).map_err(|_| 12)?;
    Ok((buffer.clone(), buffer))
}
