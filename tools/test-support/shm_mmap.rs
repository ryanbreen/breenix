use crate::memory::vma::{MmapFlags, Protection};
use crate::syscall::{memory_common, SyscallResult};

/// The host fixtures supply the descriptor table. Production resolves the
/// shared-memory source under its lock and maps it after releasing the lock.
pub(crate) fn mmap_fd(
    fd: i32,
    addr: u64,
    len: u64,
    prot: Protection,
    flags: MmapFlags,
    offset: u64,
) -> Option<SyscallResult> {
    let tid = memory_common::get_current_thread_id()?;
    let source = {
        let manager = crate::process::manager();
        let (_, process) = manager.as_ref()?.find_process_by_thread(tid)?;
        let descriptor = process.fd_table.get(fd)?;
        crate::object::mmap_source(&descriptor, prot, flags)?
    };
    Some(match source {
        Ok(file) => crate::object::mmap_shm(file, addr, len, prot, flags, offset),
        Err(errno) => SyscallResult::Err(errno),
    })
}
