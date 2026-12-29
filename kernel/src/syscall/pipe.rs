//! Pipe syscall implementation
//!
//! Implements the pipe() and pipe2() syscalls for creating unidirectional communication channels.

use super::userptr::copy_to_user;
use super::SyscallResult;
use crate::ipc::fd::{flags, status_flags, FileDescriptor};
use crate::ipc::pipe::PipeUser;
use crate::ipc::{create_pipe, FdKind};
use crate::process::credentials::ProcessCredentials;
use crate::process::manager;

/// Whom a pipe that a process with `cred` makes is charged to.
fn pipe_user(cred: &ProcessCredentials) -> PipeUser {
    PipeUser { uid: cred.uid, exempt: cred.past_user_limits() }
}

/// The calling process's, or ESRCH.
pub(super) fn current_pipe_user() -> Result<PipeUser, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(3u64)?;
    let guard = manager();
    let (_, process) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)).ok_or(3u64)?;
    Ok(pipe_user(&process.cred))
}

fn close_pipe_fds_for_thread(thread_id: u64, pipefd: [i32; 2]) {
    let mut manager_guard = manager();
    if let Some(manager) = &mut *manager_guard {
        if let Some((_pid, process)) = manager.find_process_by_thread_mut(thread_id) {
            let _ = process.fd_table.close(pipefd[0]);
            let _ = process.fd_table.close(pipefd[1]);
        }
    }
}

/// sys_pipe - Create a pipe
///
/// Creates a unidirectional data channel that can be used for inter-process communication.
/// Two file descriptors are returned: pipefd[0] is the read end, pipefd[1] is the write end.
///
/// # Arguments
/// * `pipefd_ptr` - Pointer to an array of two i32s to receive the file descriptors
///
/// # Returns
/// * `Ok(0)` on success
/// * `Err(errno)` on failure:
///   - EFAULT (14): Invalid pointer
///   - EMFILE (24): Too many open files
///   - ENFILE (23): The user's hard limit on pipe memory (pipe(7))
///   - ESRCH (3): Process not found
pub fn sys_pipe(pipefd_ptr: u64) -> SyscallResult {
    log::debug!("sys_pipe: Creating pipe, pipefd_ptr={:#x}", pipefd_ptr);

    // Validate output pointer
    if pipefd_ptr == 0 {
        log::error!("sys_pipe: null pipefd pointer");
        return SyscallResult::Err(14); // EFAULT
    }

    // Get current process
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_pipe: No current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };
    let pipefd: [i32; 2] = {
        let mut manager_guard = manager();
        let process = match &mut *manager_guard {
            Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
                Some((_pid, p)) => p,
                None => {
                    log::error!("sys_pipe: Process not found for thread {}", thread_id);
                    return SyscallResult::Err(3); // ESRCH
                }
            },
            None => {
                log::error!("sys_pipe: Process manager not initialized");
                return SyscallResult::Err(3); // ESRCH
            }
        };

        // Create the pipe buffer (shared between read and write ends)
        let (read_buffer, write_buffer) = match create_pipe(pipe_user(&process.cred)) {
            Ok(ends) => {
                ends.0.lock().owner = (process.cred.euid, process.cred.egid);
                ends
            },
            Err(errno) => return SyscallResult::Err(errno as u64),
        };

        // Allocate both descriptions before publishing either descriptor.
        let read_entry = match FileDescriptor::try_with_flags(FdKind::PipeRead(read_buffer), 0, 0) {
            Ok(entry) => entry,
            Err(errno) => return SyscallResult::Err(errno as u64),
        };
        let write_entry = match FileDescriptor::try_with_flags(FdKind::PipeWrite(write_buffer), 0, 0) {
            Ok(entry) => entry,
            Err(errno) => return SyscallResult::Err(errno as u64),
        };
        let read_fd = match process.fd_table.alloc_with_entry(read_entry) {
            Ok(fd) => fd,
            Err(e) => {
                log::error!("sys_pipe: Failed to allocate read fd: {}", e);
                return SyscallResult::Err(e as u64);
            }
        };

        let write_fd = match process.fd_table.alloc_with_entry(write_entry) {
            Ok(fd) => fd,
            Err(e) => {
                // Clean up read fd on failure
                let _ = process.fd_table.close(read_fd);
                crate::memory::oom::note_undone();
                log::error!("sys_pipe: Failed to allocate write fd: {}", e);
                return SyscallResult::Err(e as u64);
            }
        };

        [read_fd, write_fd]
    };

    // Write the file descriptors to user space
    if let Err(e) = copy_to_user(pipefd_ptr as *mut [i32; 2], &pipefd) {
        // Clean up on failure
        close_pipe_fds_for_thread(thread_id, pipefd);
        log::error!("sys_pipe: Failed to copy fds to user: {}", e);
        return SyscallResult::Err(14); // EFAULT
    }

    log::debug!(
        "sys_pipe: Created pipe with read_fd={}, write_fd={}",
        pipefd[0],
        pipefd[1]
    );

    SyscallResult::Ok(0)
}

/// sys_close - Close a file descriptor
///
/// # Arguments
/// * `fd` - The file descriptor to close
///
/// # Returns
/// * `Ok(0)` on success
/// * `Err(errno)` on failure:
///   - EBADF (9): Bad file descriptor
///   - ESRCH (3): Process not found
pub fn sys_close(fd: i32) -> SyscallResult {
    log::debug!("sys_close: Closing fd={}", fd);

    // Get current process
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_close: No current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };
    let mut manager_guard = manager();
    let (process_pid, process) = match &mut *manager_guard {
        Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
            Some((pid, p)) => (pid, p),
            None => {
                log::error!("sys_close: Process not found for thread {}", thread_id);
                return SyscallResult::Err(3); // ESRCH
            }
        },
        None => {
            log::error!("sys_close: Process manager not initialized");
            return SyscallResult::Err(3); // ESRCH
        }
    };
    log::debug!(
        "sys_close: thread {} -> process {} '{}', closing fd={}",
        thread_id,
        process_pid.as_u64(),
        process.name,
        fd
    );

    // Close the file descriptor
    let close_pid = crate::ipc::object::close_owner(process.id, process.thread_group_id);
    let closed = process.fd_table.close(fd);
    let lock_owner = process.lock_owner.id();
    // #813: descriptor ownership escapes PM before any endpoint cleanup.
    drop(manager_guard);
    match closed {
        Ok(fd_entry) => {
            // Closing any descriptor for a file drops the process's record
            // locks on it (POSIX fcntl).
            crate::fs::locks::release_closed(lock_owner, &fd_entry.kind);
            // Handle cleanup for specific fd types
            match fd_entry.kind {
                FdKind::Ipc(object) => object.on_close(close_pid),
                FdKind::PipeRead(buffer) => {
                    // Mark reader as closed
                    let notifications = buffer.lock().close_read();
                    notifications.deliver();
                    log::debug!("sys_close: Closed pipe read end fd={}", fd);
                }
                FdKind::PipeWrite(buffer) => {
                    // Mark writer as closed
                    let notifications = buffer.lock().close_write();
                    notifications.deliver();
                    log::debug!("sys_close: Closed pipe write end fd={}", fd);
                }
                FdKind::StdIo(_) => {
                    log::debug!("sys_close: Closed stdio fd={}", fd);
                }
                FdKind::Socket(_) => {
                    // Dropping the entry here, with PM released, releases the
                    // socket when this was its last reference (dup/fork share it).
                    log::debug!("sys_close: Closed socket fd={}", fd);
                }
                FdKind::RegularFile(_) => {
                    // Regular file cleanup handled by Arc refcount
                    log::debug!("sys_close: Closed regular file fd={}", fd);
                }
                FdKind::Directory(_) => {
                    // Directory cleanup handled by Arc refcount
                    log::debug!("sys_close: Closed directory fd={}", fd);
                }
                FdKind::Device(_) => {
                    // Device files don't need cleanup
                    log::debug!("sys_close: Closed device fd={}", fd);
                }
                FdKind::DevfsDirectory => {
                    // Devfs directory doesn't need cleanup
                    log::debug!("sys_close: Closed devfs directory fd={}", fd);
                }
                FdKind::DevptsDirectory => {
                    // Devpts directory doesn't need cleanup
                    log::debug!("sys_close: Closed devpts directory fd={}", fd);
                }
                FdKind::PtyMaster(pair) => crate::tty::pty::close_master_ref(&pair),
                FdKind::PtySlave(pair) => crate::tty::pty::close_slave_ref(&pair),
                FdKind::FifoRead(path, buffer, entry) => {
                    // Close FIFO read end - decrement both FIFO entry and pipe buffer counts
                    crate::ipc::fifo::close_fifo_read(&entry);
                    let notifications = buffer.lock().close_read();
                    notifications.deliver();
                    log::debug!("sys_close: Closed FIFO read end fd={} ({})", fd, path);
                }
                FdKind::FifoReadWrite(_, buffer, entry) => {
                    crate::ipc::fifo::close_fifo_read(&entry);
                    crate::ipc::fifo::close_fifo_write(&entry);
                    let read = buffer.lock().close_read();
                    read.deliver();
                    let write = buffer.lock().close_write();
                    write.deliver();
                }
                FdKind::FifoWrite(path, buffer, entry) => {
                    // Close FIFO write end - decrement both FIFO entry and pipe buffer counts
                    crate::ipc::fifo::close_fifo_write(&entry);
                    let notifications = buffer.lock().close_write();
                    notifications.deliver();
                    log::debug!("sys_close: Closed FIFO write end fd={} ({})", fd, path);
                }
                FdKind::ProcfsFile(_) => {
                    log::debug!("sys_close: Closed procfs file fd={}", fd);
                }
                FdKind::ProcfsDirectory { .. } => {
                    log::debug!("sys_close: Closed procfs directory fd={}", fd);
                }
                FdKind::Epoll(_) => {
                    // The instance goes with its last descriptor.
                    log::debug!("sys_close: Closed epoll fd={}", fd);
                }
            }
            log::debug!("sys_close: returning to userspace fd={}", fd);
            SyscallResult::Ok(0)
        }
        Err(e) => SyscallResult::Err(e as u64),
    }
}

/// sys_pipe2 - Create a pipe with flags
///
/// Like pipe(), but allows setting additional flags on the pipe file descriptors.
///
/// # Arguments
/// * `pipefd_ptr` - Pointer to an array of two i32s to receive the file descriptors
/// * `flags` - Flags to apply to both file descriptors:
///   - O_CLOEXEC (0x80000): Set FD_CLOEXEC on both fds
///   - O_NONBLOCK (0x800): Set O_NONBLOCK status flag on both fds
///
/// # Returns
/// * `Ok(0)` on success
/// * `Err(errno)` on failure:
///   - EFAULT (14): Invalid pointer
///   - EINVAL (22): Invalid flags
///   - EMFILE (24): Too many open files
///   - ESRCH (3): Process not found
pub fn sys_pipe2(pipefd_ptr: u64, pipe_flags: u64) -> SyscallResult {
    log::debug!(
        "sys_pipe2: Creating pipe with flags={:#x}, pipefd_ptr={:#x}",
        pipe_flags,
        pipefd_ptr
    );

    // Validate flags - only O_CLOEXEC and O_NONBLOCK are allowed
    let flags_u32 = pipe_flags as u32;
    let valid_flags = status_flags::O_CLOEXEC | status_flags::O_NONBLOCK;
    if (flags_u32 & !valid_flags) != 0 {
        log::error!("sys_pipe2: Invalid flags {:#x}", flags_u32);
        return SyscallResult::Err(22); // EINVAL
    }

    // Validate output pointer
    if pipefd_ptr == 0 {
        log::error!("sys_pipe2: null pipefd pointer");
        return SyscallResult::Err(14); // EFAULT
    }

    // Get current process
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_pipe2: No current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };
    // Determine fd_flags and status_flags based on pipe_flags argument
    let fd_flags = if (flags_u32 & status_flags::O_CLOEXEC) != 0 {
        flags::FD_CLOEXEC
    } else {
        0
    };
    let status_flags_val = if (flags_u32 & status_flags::O_NONBLOCK) != 0 {
        status_flags::O_NONBLOCK
    } else {
        0
    };

    let pipefd: [i32; 2] = {
        let mut manager_guard = manager();
        let process = match &mut *manager_guard {
            Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
                Some((_pid, p)) => p,
                None => {
                    log::error!("sys_pipe2: Process not found for thread {}", thread_id);
                    return SyscallResult::Err(3); // ESRCH
                }
            },
            None => {
                log::error!("sys_pipe2: Process manager not initialized");
                return SyscallResult::Err(3); // ESRCH
            }
        };

        // Create the pipe buffer (shared between read and write ends)
        let (read_buffer, write_buffer) = match create_pipe(pipe_user(&process.cred)) {
            Ok(ends) => {
                ends.0.lock().owner = (process.cred.euid, process.cred.egid);
                ends
            },
            Err(errno) => return SyscallResult::Err(errno as u64),
        };

        // Create file descriptors with the appropriate flags
        let read_fd_entry = match FileDescriptor::try_with_flags(FdKind::PipeRead(read_buffer), fd_flags, status_flags_val) {
            Ok(entry) => entry,
            Err(errno) => return SyscallResult::Err(errno as u64),
        };
        let write_fd_entry = match FileDescriptor::try_with_flags(FdKind::PipeWrite(write_buffer), fd_flags, status_flags_val) {
            Ok(entry) => entry,
            Err(errno) => return SyscallResult::Err(errno as u64),
        };

        // Allocate file descriptors for both ends using alloc_with_entry
        let read_fd = match process.fd_table.alloc_with_entry(read_fd_entry) {
            Ok(fd) => fd,
            Err(e) => {
                log::error!("sys_pipe2: Failed to allocate read fd: {}", e);
                return SyscallResult::Err(e as u64);
            }
        };

        let write_fd = match process.fd_table.alloc_with_entry(write_fd_entry) {
            Ok(fd) => fd,
            Err(e) => {
                // Clean up read fd on failure
                let _ = process.fd_table.close(read_fd);
                crate::memory::oom::note_undone();
                log::error!("sys_pipe2: Failed to allocate write fd: {}", e);
                return SyscallResult::Err(e as u64);
            }
        };

        [read_fd, write_fd]
    };

    // Write the file descriptors to user space
    if let Err(e) = copy_to_user(pipefd_ptr as *mut [i32; 2], &pipefd) {
        // Clean up on failure
        close_pipe_fds_for_thread(thread_id, pipefd);
        log::error!("sys_pipe2: Failed to copy fds to user: {}", e);
        return SyscallResult::Err(14); // EFAULT
    }

    log::debug!(
        "sys_pipe2: Created pipe with read_fd={}, write_fd={}, flags={:#x}",
        pipefd[0],
        pipefd[1],
        flags_u32
    );

    SyscallResult::Ok(0)
}
