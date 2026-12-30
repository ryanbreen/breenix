//! /proc/PID/mem and /proc/PID/task/TID/mem: the memory of a process as a file,
//! in which an address is an offset (proc_pid_mem(5)).
//!
//! Who may open it is decided once, by the check that ptrace(2) and the other
//! private files of /proc make (`ProcessManager::may_access`). The open file
//! then keeps to the memory that the process had: after an exec or the end of
//! the process there is nothing to read or write, and both give 0.
//!
//! The mappings' protection does not hold here, as for a tracer: code can be
//! written, in a copy for this process alone (`memory::foreign`).
use super::{Hold, ProcEntryType, TaskFile};
use crate::fs::attrs::{Kgid, Kuid};
use crate::ipc::object::{Deliver, Gather, IpcFile, Scatter, WriteAt};
use crate::ipc::shmem::{whole, PIECE};
use crate::ipc::sleep_mutex::SleepMutex;
use crate::memory::address_space::AddressSpace;
use crate::memory::foreign;
use crate::process::ptrace::Access;
use crate::process::ProcessId;
use crate::syscall::errno::{EACCES, EFAULT, EINVAL, EIO, ENOMEM, ESRCH};
use alloc::sync::Arc;
use alloc::vec::Vec;

struct ProcessMemory {
    space: Arc<AddressSpace>,
    position: SleepMutex<u64>,
    ino: u64,
    owner: (Kuid, Kgid),
}

impl core::fmt::Debug for ProcessMemory {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ProcessMemory").field("ino", &self.ino).finish_non_exhaustive()
    }
}

/// The memory that `entry` names, opened by the caller. None for another entry.
pub(crate) fn open(entry: &ProcEntryType) -> Option<Result<Arc<dyn IpcFile>, u64>> {
    let row = match *entry {
        ProcEntryType::Holds(pid, Hold::Mem) => pid,
        ProcEntryType::TaskFile(_, tid, TaskFile::Mem) => tid,
        _ => return None,
    };
    Some(opened(ProcessId::new(row), entry.inode()))
}

fn opened(target: ProcessId, ino: u64) -> Result<Arc<dyn IpcFile>, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let (space, owner) = {
        let guard = crate::process::manager();
        let manager = guard.as_ref().ok_or(ESRCH as u64)?;
        let (caller, _) = manager.find_process_by_thread(tid).ok_or(ESRCH as u64)?;
        let row = manager.get_process(target).filter(|row| !row.is_terminated()).ok_or(ESRCH as u64)?;
        if !manager.may_access(caller, target, Access::Look) {
            return Err(EACCES as u64);
        }
        (row.address_space.clone().ok_or(ESRCH as u64)?, super::owned_by(row, false))
    };
    let file = Arc::try_new(ProcessMemory { space, position: SleepMutex::new(0), ino, owner });
    Ok(file.map_err(|_| ENOMEM as u64)?)
}

/// The part of `done..length` that is in one page, for an address of `at` at 0.
fn in_page(at: u64, done: usize, length: usize) -> Option<(u64, core::ops::Range<usize>)> {
    let address = at.checked_add(done as u64)?;
    let most = foreign::PAGE - address as usize % foreign::PAGE;
    Some((address, done..length.min(done + most)))
}

impl ProcessMemory {
    /// Whether the process that this memory was opened for has left it.
    fn gone(&self) -> bool {
        self.space.tables().table.is_none()
    }

    /// Do `length` bytes from `at` a page at a time, as far as they go: EIO
    /// when not even the first page does.
    fn pages(&self, at: u64, length: usize, mut page: impl FnMut(u64, core::ops::Range<usize>) -> bool) -> Result<usize, u64> {
        let mut done = 0;
        while done < length {
            match in_page(at, done, length) {
                Some((address, part)) if page(address, part.clone()) => done = part.end,
                _ => break,
            }
        }
        if done == 0 && length != 0 && !self.gone() { Err(EIO as u64) } else { Ok(done) }
    }

    /// Up to `count` bytes from `at`, no more than a piece.
    fn copied(&self, at: u64, count: usize) -> Result<Vec<u8>, u64> {
        let mut bytes = crate::ipc::sysv::state::try_vec(count.min(PIECE), 0u8).map_err(|errno| errno as u64)?;
        let length = bytes.len();
        let done = self.pages(at, length, |address, part| foreign::read_any(&self.space, address, &mut bytes[part]))?;
        bytes.truncate(done);
        Ok(bytes)
    }

    fn put(&self, at: u64, bytes: &[u8]) -> Result<u64, u64> {
        self.pages(at, bytes.len(), |address, part| foreign::write_any(&self.space, address, &bytes[part]))
            .map(|done| done as u64)
    }
}

impl IpcFile for ProcessMemory {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        st.st_dev = crate::fs::vfs::mount::PROCFS_DEVICE;
        st.st_ino = self.ino;
        st.st_mode = crate::syscall::fs::S_IFREG | 0o600;
        st.st_nlink = 1;
        (st.st_uid, st.st_gid) = self.owner;
        st.st_blksize = 1024;
    }
    fn statfs_magic(&self) -> u64 {
        0x9fa0
    }
    fn link_text(&self) -> &'static str {
        "anon_inode:[proc]"
    }
    fn takes_offset(&self) -> bool {
        true
    }
    fn goes_on(&self) -> bool {
        true
    }
    /// lseek(2), from the start or the position: the memory has no end.
    fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        let mut position = self.position.enter()?;
        let from = match whence {
            0 => 0,
            1 => *position,
            _ => return Err(EINVAL as u64),
        };
        *position = from.checked_add_signed(offset).filter(|&to| i64::try_from(to).is_ok()).ok_or(EINVAL as u64)?;
        Ok(*position)
    }
    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        self.read_whole(count, &mut |done, bytes| {
            let written = crate::syscall::userptr::write_user_bytes(buf + done as u64, bytes.as_ptr(), bytes.len());
            if written.is_ok() { bytes.len() } else { 0 }
        })
    }
    fn read_whole(&self, count: usize, scatter: &mut Scatter) -> Result<u64, u64> {
        let mut position = self.position.enter()?;
        let read = whole(count, PIECE, |part| {
            let bytes = self.copied(position.saturating_add(part.start as u64), part.len())?;
            match scatter(part.start, &bytes) {
                0 if !bytes.is_empty() => Err(EFAULT as u64),
                taken => Ok(taken as u64),
            }
        })?;
        *position += read;
        Ok(read)
    }
    fn read_at(&self, count: usize, offset: u64, _nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        let bytes = self.copied(offset, count)?;
        deliver(&bytes)?;
        Ok(bytes.len() as u64)
    }
    fn write_whole(&self, count: usize, at: WriteAt, gather: &mut Gather) -> Result<u64, u64> {
        let mut position = match at {
            WriteAt::Offset(_) => None,
            _ => Some(self.position.enter()?),
        };
        let start = match (at, &position) {
            (WriteAt::Offset(offset), _) => offset,
            (_, Some(position)) => **position,
            _ => 0,
        };
        let written = whole(count, PIECE, |part| {
            let to = start.saturating_add(part.start as u64);
            self.put(to, &gather(part)?)
        })?;
        if let Some(position) = &mut position {
            **position = start + written;
        }
        Ok(written)
    }
    fn write(&self, bytes: &[u8], _append: bool) -> Result<u64, u64> {
        self.write_whole(bytes.len(), WriteAt::Position, &mut |part| {
            let mut copy = crate::ipc::sysv::state::try_vec(part.len(), 0u8).map_err(|errno| errno as u64)?;
            copy.copy_from_slice(&bytes[part]);
            Ok(copy)
        })
    }
    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<u64, u64> {
        self.put(offset, bytes)
    }
}
