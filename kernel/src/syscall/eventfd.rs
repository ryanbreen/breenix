//! eventfd(2): a count behind a descriptor, by which an event loop is woken.
use super::errno::{EAGAIN, EINVAL, ENOMEM};
use super::eventfd_rules::{Count, EFD_CLOEXEC, EFD_NONBLOCK};
use super::SyscallResult;
use crate::ipc::fd::status_flags::O_RDWR;
use crate::ipc::object::{Deliver, IpcFile};
use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering};

/// The bytes of the count that a read gives and a write takes.
const WORD: usize = 8;

pub struct EventFd {
    count: IrqSafeMutex<Count>,
    /// Readers, writers, and polls: a change of the count wakes them to look.
    waits: Arc<WaitQueue>,
    /// Its number in fdinfo, no other's.
    id: u32,
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

impl core::fmt::Debug for EventFd {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("EventFd")
    }
}

impl EventFd {
    /// `attempt`, again after each change of the count while it says EAGAIN and
    /// `blocked` holds, unless the descriptor is nonblocking.
    fn change<T>(
        &self,
        nonblocking: bool,
        blocked: impl Fn(&Count) -> bool,
        attempt: impl Fn(&mut Count) -> Result<T, i32>,
    ) -> Result<T, u64> {
        loop {
            let result = attempt(&mut self.count.lock());
            match result {
                Ok(done) => {
                    self.waits.notify_all();
                    return Ok(done);
                }
                Err(EAGAIN) if !nonblocking => {}
                Err(errno) => return Err(errno as u64),
            }
            if let WaitEnd::Interrupted(errno) =
                wait_on(&self.waits, &IpcDeadline::Never, || blocked(&self.count.lock()))
            {
                return Err(errno);
            }
        }
    }
}

impl IpcFile for EventFd {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        st.st_mode = 0o600;
        st.st_nlink = 1;
        st.st_blksize = 4096;
    }

    fn link_text(&self) -> &'static str {
        "anon_inode:[eventfd]"
    }

    /// proc_pid_fdinfo(5). The count is in hexadecimal.
    fn describe(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        let (value, semaphore) = self.count.lock().shown();
        writeln!(out, "eventfd-count: {value:16x}\neventfd-id: {}\neventfd-semaphore: {}", self.id, u32::from(semaphore))
    }

    /// Nothing to seek, and no error, as on Linux.
    fn seek(&self, _offset: i64, _whence: i32) -> Result<u64, u64> {
        Ok(0)
    }

    fn poll_events(&self) -> i16 {
        self.count.lock().events()
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.waits.clone())
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some(self.count.lock().changes())
    }

    fn has_records(&self) -> bool {
        true
    }

    /// "The supplied buffer" of less than 8 bytes is EINVAL.
    fn read_records(&self, count: usize, nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        if count < WORD {
            return Err(EINVAL as u64);
        }
        let taken = self.change(nonblocking, Count::is_zero, Count::take)?;
        deliver(&taken.to_ne_bytes())?;
        Ok(WORD as u64)
    }

    /// A byte past the word is enough to see that a write has the wrong size.
    fn write_buffer_size(&self, requested: usize) -> usize {
        requested.min(WORD + 1)
    }

    fn write_with_status(&self, bytes: &[u8], _append: bool, nonblocking: bool) -> Result<u64, u64> {
        let more = u64::from_ne_bytes(bytes.try_into().map_err(|_| EINVAL as u64)?);
        self.change(nonblocking, |count| !count.has_room(more), |count| count.add(more))?;
        Ok(WORD as u64)
    }
}

/// eventfd2(2) with a count of `initial`; the old eventfd(2) has no flags.
pub fn sys_eventfd2(initial: u32, flags: u32) -> SyscallResult {
    let open = || {
        let count = IrqSafeMutex::new(Count::new(initial, flags)?);
        let waits = Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM)?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let file = Arc::try_new(EventFd { count, waits, id }).map_err(|_| ENOMEM)?;
        super::pidfd::install(file, O_RDWR | flags & (EFD_CLOEXEC | EFD_NONBLOCK))
    };
    match open() {
        Ok(fd) => SyscallResult::Ok(fd as u64),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}
