//! eventfd(2): a count behind a descriptor, by which an event loop is woken.
use super::errno::{EAGAIN, EINVAL, ENOMEM};
use super::eventfd_rules::{Count, EFD_CLOEXEC, EFD_NONBLOCK};
use super::SyscallResult;
use crate::ipc::fd::status_flags::O_RDWR;
use crate::ipc::object::IpcFile;
use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;

/// The bytes of the count that a read gives and a write takes.
const WORD: usize = 8;

pub struct EventFd {
    count: IrqSafeMutex<Count>,
    /// Readers, writers, and polls: a change of the count wakes them to look.
    waits: Arc<WaitQueue>,
}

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

    /// "The supplied buffer" of less than 8 bytes is EINVAL.
    fn read_with_status(&self, buf: u64, count: usize, nonblocking: bool) -> Result<u64, u64> {
        if count < WORD {
            return Err(EINVAL as u64);
        }
        let taken = self.change(nonblocking, Count::is_zero, Count::take)?;
        super::userptr::write_user_bytes(buf, taken.to_ne_bytes().as_ptr(), WORD)?;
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
        let file = Arc::try_new(EventFd { count, waits }).map_err(|_| ENOMEM)?;
        super::pidfd::install(file, O_RDWR | flags & (EFD_CLOEXEC | EFD_NONBLOCK))
    };
    match open() {
        Ok(fd) => SyscallResult::Ok(fd as u64),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}
