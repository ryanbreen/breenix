//! System call handler implementations
//!
//! This module contains the actual implementation of each system call.

use super::SyscallResult;
use crate::fs::notify::{rules::{IN_ACCESS, IN_MODIFY}, transferred, Acted};
use crate::fs::attrs::{Kgid, Kuid};
use crate::ipc::object::WriteAt;
use crate::process::{credentials::ProcessCredentials, user_ns::{Over, UserNs}};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

#[path = "regular_read.rs"]
pub(super) mod regular_read;

/// Architecture-conditional reset_quantum helper.
/// Same pattern as syscall/socket.rs.
#[inline]
fn reset_quantum() {
    #[cfg(target_arch = "x86_64")]
    crate::interrupts::timer::reset_quantum();
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::timer_interrupt::reset_quantum();
}

/// Global flag to signal that userspace testing is complete and kernel should exit
pub static USERSPACE_TEST_COMPLETE: AtomicBool = AtomicBool::new(false);

/// P6a PR-2, review finding B2. Latches the one post-userspace tombstone census
/// sample so the x86 gate can pin it by exact count: the block below is entered
/// whenever the last userspace thread exits, and a second entry would emit a
/// second line with different values.
#[cfg(all(target_arch = "x86_64", feature = "boot_tests"))]
static TOMBSTONE_CENSUS_AFTER_USERSPACE: AtomicBool = AtomicBool::new(false);

/// File descriptors (legacy constants, now using FdKind-based routing)
#[allow(dead_code)]
const FD_STDIN: u64 = 0;
#[allow(dead_code)]
const FD_STDOUT: u64 = 1;
#[allow(dead_code)]
const FD_STDERR: u64 = 2;

/// Copy data from userspace memory
///
/// CRITICAL: This function works WITHOUT switching page tables.
/// The kernel mappings MUST be present in all process page tables for this to work.
/// We rely on the fact that userspace memory is mapped in the current page table.
pub(super) fn copy_from_user(user_ptr: u64, len: usize) -> Result<Vec<u8>, u64> {
    if user_ptr == 0 {
        return Err(super::errno::EFAULT as u64);
    }

    // Validate the whole [user_ptr, user_ptr+len) range against the closed
    // allow-list of legitimate userspace regions (code/data, mmap, stack) --
    // see memory::layout::is_valid_user_range's doc comment for the full
    // rationale. We deliberately do NOT use
    // userptr::validate_user_buffer's broad canonical-half bound check here:
    // on x86_64 that bound also contains the kernel's own mapped PIE image
    // and heap, which ProcessPageTable::new copies (without USER_ACCESSIBLE)
    // into every process's page table -- a userspace pointer into either
    // region still translates and is still readable by this kernel-mode
    // code, turning this function into a kernel-memory read primitive
    // (#729 review finding B4). The earlier comment here justified the
    // broad check as covering heap-allocated addresses is_valid_user_address
    // misses; that premise did not hold (#729 review finding M4): a
    // process's brk-extended heap stays under USERSPACE_CODE_DATA_END and
    // was already covered by the code/data region.
    if !crate::memory::layout::is_valid_user_range(user_ptr, len) {
        return Err(super::errno::EFAULT as u64);
    }

    let mut buffer = room(len)?;
    // An unmapped or unreadable user page is a failed copy, not a kernel fault.
    super::userptr::read_user_bytes(buffer.as_mut_ptr(), user_ptr, len)?;
    // SAFETY: read_user_bytes wrote all `len` bytes of the reserved capacity.
    unsafe { buffer.set_len(len) };

    Ok(buffer)
}

/// An empty buffer with room for `len` bytes of a transfer. It waits for memory: the
/// caller holds nothing but what it would hold in a fault of the user's memory.
pub(super) fn room(len: usize) -> Result<Vec<u8>, u64> {
    crate::memory::oom::with_memory(|| {
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(len).map_err(|_| super::errno::ENOMEM as u64)?;
        Ok(buffer)
    })
}

/// `room`, filled with zeros for a producer that takes a slice.
pub(super) fn zeros(len: usize) -> Result<Vec<u8>, u64> {
    crate::memory::oom::with_memory(|| regular_read::zeroed(len).map_err(|_| super::errno::ENOMEM as u64))
}

/// Copy data to userspace memory
///
/// CRITICAL: Like copy_from_user, this now works WITHOUT switching CR3.
/// We rely on kernel mappings being present in all process page tables.
///
/// NOTE: This function does NOT acquire the PROCESS_MANAGER lock.
/// It only validates the address range. The caller is responsible for
/// ensuring we're in a valid syscall context. This avoids deadlock when
/// called from syscall handlers that already hold the PROCESS_MANAGER lock.
pub fn copy_to_user(user_ptr: u64, kernel_ptr: u64, len: usize) -> Result<(), &'static str> {
    if user_ptr == 0 {
        return Err("null pointer");
    }

    // Validate the whole [user_ptr, user_ptr+len) range against the closed
    // allow-list of legitimate userspace regions -- see copy_from_user's
    // comment above and memory::layout::is_valid_user_range's doc comment
    // for the full rationale. copy_to_user WRITES kernel-supplied bytes to
    // user_ptr, so the broad canonical-half bound this used to check with
    // (userptr::validate_user_buffer) was not just a kernel-memory read
    // primitive like copy_from_user's (#729 review finding B4) but a kernel-
    // memory WRITE / corruption primitive: any syscall that copies a result
    // buffer back to a caller-supplied pointer (e.g. read()) would happily
    // write into the kernel's own mapped PIE image or heap if the caller
    // named an address there.
    if !crate::memory::layout::is_valid_user_range(user_ptr, len) {
        log::error!("copy_to_user: Invalid userspace address {:#x}", user_ptr);
        return Err("invalid userspace address");
    }

    // CRITICAL: Access user memory WITHOUT switching CR3
    // This works because when we're in a syscall from userspace, we're already
    // using the process's page table, which has both kernel and user mappings.
    // An unmapped or read-only user page is a failed copy, not a kernel fault.
    super::userptr::write_user_bytes(user_ptr, kernel_ptr as *const u8, len)
        .map_err(|_| "unmapped or read-only userspace address")
}

/// sys_exit - Terminate the current process
pub fn sys_exit(exit_code: i32) -> SyscallResult {
    end_thread(exit_code & 0xff)
}

/// End the calling thread with `exit_code`: exit(2)'s low 8 bits, or the
/// negative code of a death by a signal (`signal::delivery::fatal_exit_code`).
pub fn end_thread(exit_code: i32) -> SyscallResult {
    log::debug!("USERSPACE: sys_exit called with code: {}", exit_code);

    // Get current thread ID from scheduler
    if let Some(thread_id) = crate::task::scheduler::current_thread_id() {
        log::debug!("sys_exit: Current thread ID from scheduler: {}", thread_id);
        crate::tracing::providers::process::trace_thread_exit(thread_id as u16, exit_code as u16);

        // Taken under PROCESS_MANAGER, and settled after the lock is dropped,
        // because it writes to the thread's memory.
        let left = crate::process::with_process_manager(|manager| {
            let (_, process) = manager.find_process_by_thread_mut(thread_id)?;
            process.exit_started = true;
            super::thread_end::Left::take(process)
        })
        .flatten();
        if let Some(left) = left {
            left.settle();
        }

        // The calling thread's own exit, in its system call: its address
        // space is retired before its parent can reap it.
        crate::task::process_task::ProcessScheduler::handle_own_exit(thread_id, exit_code);

        // Mark current thread as terminated
        crate::task::scheduler::with_current(|scheduler| {
            if let Some(thread) = scheduler.current_thread_mut() {
                thread.set_terminated();
            }
        });

        // Check if there are any other userspace threads to run
        let has_other_userspace_threads = crate::task::scheduler::has_live_user_threads();

        if !has_other_userspace_threads {
            if !crate::task::userspace_completion::reporter_started() {
                report_userspace_completion();
            }
        }
    } else {
        log::error!("sys_exit: No current thread in scheduler");
    }

    // Force an immediate reschedule by setting the resched_wanted flag
    // This ensures the terminated thread won't continue executing
    crate::task::scheduler::set_resched_wanted();

    // The terminated thread should never run again
    // The reschedule will happen when we return from the syscall
    SyscallResult::Ok(0)
}

/// One line of the userspace report. x86 sends it through `log`, as the gate
/// scorers expect; ARM64 installs no `log` backend, so it prints to serial.
macro_rules! report_line {
    ($level:ident, $($arg:tt)*) => {{
        #[cfg(target_arch = "x86_64")]
        log::$level!($($arg)*);
        #[cfg(target_arch = "aarch64")]
        crate::serial_println!($($arg)*);
    }};
}

/// Publish the userspace verdict outside process-manager and scheduler locks.
pub(crate) fn report_userspace_completion() {
    if USERSPACE_TEST_COMPLETE.swap(true, Ordering::SeqCst) {
        return;
    }
    let failure_records = crate::task::exit_tally::snapshot_failures();
    let failures = failure_records.as_slice();
    crate::arch_without_interrupts(|| {
        // No more userspace threads remaining
        report_line!(info, "No more userspace threads remaining");

        // Signal that userspace testing is complete with clear markers
        report_line!(info, "🎯 USERSPACE TEST COMPLETE - All processes finished");
        let (exited, nonzero) = crate::task::exit_tally::totals();

        report_line!(
            info,
            "TEST_TALLY: exited={} nonzero={} failed=[{}] started={} withdrawn={}",
            exited,
            nonzero,
            crate::task::exit_tally::FailureList::new(failures, nonzero),
            crate::task::exit_tally::started(),
            crate::task::exit_tally::withdrawn()
        );
        report_line!(
            info,
            "[smp] user-thread dispatches per CPU:{}",
            crate::task::user_dispatch::PerCpu
        );
        // The scheduler milestone's stage: more than one CPU online, and every
        // one of them ran a user thread.
        let (online, ran_user_work) = crate::task::user_dispatch::coverage();
        if online > 1 && ran_user_work == online {
            report_line!(
                info,
                "[smp] user work ran on every online CPU ({} of {})",
                ran_user_work,
                online
            );
        }

        if nonzero == 0 {
            report_line!(info, "=====================================");
            report_line!(info, "✅ USERSPACE EXECUTION SUCCESSFUL ✅");
            report_line!(info, "✅ Ring 3 execution confirmed       ✅");
            report_line!(info, "✅ System calls working correctly   ✅");
            report_line!(info, "✅ Process lifecycle complete       ✅");
            report_line!(info, "=====================================");
            report_line!(
                info,
                "🏁 TEST RUNNER: All tests passed - you can exit QEMU now 🏁"
            );
        } else {
            report_line!(
                error,
                "🚨 Failing userspace processes: {} 🚨",
                crate::task::exit_tally::FailureList::new(failures, nonzero)
            );
            report_line!(
                error,
                "🚨 TEST RUNNER: FAILED - {} of {} userspace processes exited nonzero 🚨",
                nonzero,
                exited
            );
        }

        // Set flag for automated systems that want to detect completion
        USERSPACE_TEST_COMPLETE.store(true, Ordering::SeqCst);

        // #775: follow the periodic heartbeat with a final snapshot after
        // the last userspace exit has been recorded. The accounting itself
        // is lock-free and allocation-free; no formatting occurs in the
        // interrupt or context-switch path.
        #[cfg(target_arch = "x86_64")]
        crate::task::dispatch_strand_census::report_snapshot();

        // P6a PR-2, review finding B2: sample the tombstone census AFTER a
        // live reap. x86's other two census sites both fire before any user
        // process exists, so `removed` never left the join oracle's own two
        // rows and whether the rows the four live `complete_wait` reaps
        // claimed completed their join was unmeasured — the x86 half of this
        // phase's central retention claim had no evidence. This point is the
        // end of the userspace phase: no userspace thread remains, so no
        // further reap can occur, and `resident` here is retention at
        // quiesce. Boot-test profile only, on the exit path, once per boot.
        #[cfg(all(target_arch = "x86_64", feature = "boot_tests"))]
        if !TOMBSTONE_CENSUS_AFTER_USERSPACE.swap(true, Ordering::SeqCst) {
            crate::tracing::providers::teardown::emit_tombstone_census();
        }

        // Fallback BTRT finalization: if all userspace threads are gone,
        // finalize regardless of whether every registered PID called on_process_exit.
        // This handles forked children, hanging tests, etc.
        #[cfg(feature = "btrt")]
        crate::test_framework::btrt::finalize();
        report_line!(info, "USERSPACE TEST REPORT DONE");
    });
}

/// Perform context switch after process exit
/// This should never return if there's another process to run
// Note: perform_process_exit_switch function removed as part of spawn mechanism cleanup
// Process switching now happens through the scheduler and new timer interrupt system

/// Validate `fd` before a degenerate transfer answers `Ok(0)`.
///
/// `read`, `write`, `pread64` and `pwrite64` all answer a zero-length (or
/// null-buffer) request with `Ok(0)`. Linux looks the descriptor up first, so
/// such a request against a closed, negative or never-opened descriptor fails
/// with `EBADF`; ours returned success and told the caller nothing (#670).
///
/// Returns `Err(EBADF)` only when the caller has a process context whose
/// descriptor table has no such entry, or the entry is a regular file whose
/// open file description lacks the access the transfer needs (`write` says
/// which), as the ordinary path refuses it. Kernel threads have no descriptor
/// table at all, so they keep whatever fallback their handler already applied.
///
/// A regular file or device not opened for the transfer's direction fails
/// with `EBADF` too, as the ordinary path does.
///
/// This runs only on the degenerate path. The ordinary path already performs
/// the same lookup, so no non-degenerate call gains work.
pub(crate) fn validate_fd_for_degenerate_transfer(fd: i32, write: bool) -> Result<(), u64> {
    empty_transfer(fd, write).map(|_| ())
}

/// `validate_fd_for_degenerate_transfer`, with what `fd` stands for, for a call that
/// has more to ask of it; None for a kernel thread.
fn empty_transfer(fd: i32, write: bool) -> Result<Option<crate::ipc::fd::FileDescriptor>, u64> {
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return Ok(None);
    };
    crate::arch_without_interrupts(|| {
        let manager_guard = crate::process::manager();
        let Some(manager) = manager_guard.as_ref() else {
            return Ok(None);
        };
        let Some((_pid, process)) = manager.find_process_by_thread(thread_id) else {
            return Ok(None);
        };
        let entry = process.fd_table.get(fd).ok_or(super::errno::EBADF as u64)?;
        allows_empty_transfer(entry, write)?;
        entry.try_snapshot().map(Some).map_err(|errno| errno as u64)
    })
}

pub(super) fn allows_empty_transfer(entry: &crate::ipc::fd::FileDescriptor, write: bool) -> Result<(), u64> {
    let opened_for = if write { entry.writable() } else { entry.readable() };
    if entry.allows_io(write) && (opened_for || !matches!(entry.kind, crate::ipc::FdKind::RegularFile(_))) {
        Ok(())
    } else {
        Err(super::errno::EBADF as u64)
    }
}

/// The task whose name a write to this descriptor sets: /proc/<pid>/comm, or
/// that of one of its threads, opened for writing.
fn comm_task(entry: &crate::ipc::fd::FileDescriptor) -> Option<(u64, Option<u64>)> {
    use crate::fs::procfs::{Hold, ProcEntryType, TaskFile};
    let crate::ipc::FdKind::ProcfsFile(file) = &entry.kind else {
        return None;
    };
    match file.source {
        _ if !entry.writable() => None,
        ProcEntryType::Holds(pid, Hold::Comm) => Some((pid, None)),
        ProcEntryType::TaskFile(pid, tid, TaskFile::Comm) => Some((pid, Some(tid))),
        _ => None,
    }
}

/// A write of no bytes gives the task of a `comm` file an empty name, and is EINVAL to a
/// file of a user namespace, as Linux 7.0 has it. It does nothing to any other file.
fn write_empty_text(entry: Option<&crate::ipc::fd::FileDescriptor>, count: u64) -> Result<(), u64> {
    if count != 0 {
        return Ok(());
    }
    use crate::fs::procfs::ProcEntryType;
    if let Some(crate::ipc::FdKind::ProcfsFile(file)) = entry.map(|entry| &entry.kind) {
        if matches!(file.source, ProcEntryType::Holds(_, held) if held.of_user_ns()) {
            return Err(super::errno::EINVAL as u64);
        }
    }
    match entry.and_then(comm_task) {
        Some((pid, tid)) => crate::fs::procfs::write_comm(pid, tid, &[]),
        None => Ok(()),
    }
}

/// sys_write - Write to a file descriptor
///
/// Supports stdout/stderr (serial port) and pipe write ends.
pub fn sys_write(fd: u64, buf_ptr: u64, count: u64) -> SyscallResult {
    let mut written = Acted::new(IN_MODIFY);
    let result = write_with_limit(Target::Number(fd), buf_ptr, count, true, &mut written);
    if let Some(s) = crate::task::thread::current_thread_signals() {
        use core::sync::atomic::Ordering::Relaxed;
        s.usage.io[3].fetch_add(1, Relaxed);
        if let SyscallResult::Ok(n) = &result {
            s.usage.io[1].fetch_add(*n, Relaxed);
        }
    }
    written.transferred(result, IN_MODIFY)
}


/// What a transfer works on.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// What the number stands for, which the transfer looks up once.
    Number(u64),
    /// One buffer of a vectored call, which found the open file at its start. By now
    /// another thread can have given its number to another file.
    Vector { entry: &'a crate::ipc::fd::FileDescriptor, first: bool },
}

/// A vectored call that has already transferred data must not signal for its
/// next vector merely reaching the limit; it returns the successful prefix.
/// Without an open file, it is of a thread that has no process.
pub(super) fn write_vector(
    entry: Option<&crate::ipc::fd::FileDescriptor>, fd: u64, buf_ptr: u64, count: u64, first: bool,
) -> SyscallResult {
    let target = entry.map_or(Target::Number(fd), |entry| Target::Vector { entry, first });
    write_with_limit(target, buf_ptr, count, first, &mut Acted::new(0))
}

/// One buffer of readv(2). A buffer after the `first` is filled with what is there, and
/// nothing is waited for: the call has bytes to give.
pub(super) fn read_vector(
    entry: Option<&crate::ipc::fd::FileDescriptor>, fd: u64, buf_ptr: u64, count: u64, first: bool,
) -> SyscallResult {
    read_target(entry.map_or(Target::Number(fd), |entry| Target::Vector { entry, first }), buf_ptr, count)
}

fn write_with_limit(target: Target<'_>, buf_ptr: u64, count: u64, signal_limit: bool, written: &mut Acted) -> SyscallResult {
    use crate::ipc::FdKind;

    // Note: Logging removed from hot path to prevent stack overflow.
    // Each log call in interactive mode writes to the Logs terminal,
    // which adds significant stack depth during syscall handling.

    // Validate buffer pointer and count
    if buf_ptr == 0 || count == 0 {
        // Linux checks the descriptor before honouring a degenerate transfer
        // (#670): a zero-length operation on a bad descriptor is EBADF, not 0.
        let entry = match target {
            Target::Number(fd) => empty_transfer(fd as i32, true),
            // The vectored call looked at it.
            Target::Vector { .. } => Ok(None),
        };
        if let Err(e) = entry.and_then(|entry| write_empty_text(entry.as_ref(), count)) {
            return SyscallResult::Err(e);
        }
        return SyscallResult::Ok(0);
    }

    // Check the original range even when the descriptor accepts a short write.
    if !crate::memory::layout::is_valid_user_range(buf_ptr, count as usize) {
        return SyscallResult::Err(super::errno::EFAULT as u64);
    }

    // Determine the fd kind while holding the manager lock, then release it
    // before doing slow I/O operations. This prevents blocking signal delivery
    // to other processes while we're doing serial writes.
    enum WriteOperation {
        StdIo {
            is_nonblocking: bool,
        },
        Sysctl(crate::fs::procfs::sysctl::Sys, alloc::sync::Arc<crate::ipc::fd::ProcfsFile>),
        /// /proc/<pid>/oom_score_adj.
        OomScoreAdj(u64),
        /// /proc/<pid>/uid_map and its companions.
        UserNamespace(u64, crate::fs::procfs::Hold, alloc::sync::Arc<crate::ipc::fd::ProcfsFile>),
        /// /proc/<pid>/comm, or a task's.
        Comm(u64, Option<u64>),
        /// A sysfs hotplug or huge-page pool file: Breenix has neither, so
        /// the write fails with EOPNOTSUPP (K69, K70).
        Unsupported,
        Ipc {
            file: alloc::sync::Arc<dyn crate::ipc::object::IpcFile>,
            append: bool,
            is_nonblocking: bool,
            status: u32,
        },
        Pipe {
            pipe_buffer: alloc::sync::Arc<spin::Mutex<crate::ipc::pipe::PipeBuffer>>,
            is_nonblocking: bool,
        },
        Fifo {
            pipe_buffer: alloc::sync::Arc<spin::Mutex<crate::ipc::pipe::PipeBuffer>>,
            is_nonblocking: bool,
        },
        Socket {
            socket: alloc::sync::Arc<crate::socket::object::Socket>,
            is_nonblocking: bool,
        },
        RegularFile {
            file: alloc::sync::Arc<crate::ipc::fd::RegularFile>,
            description: alloc::sync::Arc<crate::ipc::fd::OpenFileDescription>,
            unprivileged: bool,
            size_limit: u64,
        },
        Device {
            device_type: crate::fs::devfs::DeviceType,
            description: alloc::sync::Arc<crate::ipc::fd::OpenFileDescription>,
            is_nonblocking: bool,
            opened: u64,
        },
        PtyMaster {
            hold: crate::tty::pty::PtyHold,
            is_nonblocking: bool,
        },
        PtySlave {
            hold: crate::tty::pty::PtyHold,
            is_nonblocking: bool,
            opened: u64,
        },
        Ebadf,
        Eisdir,     // Is a directory
        /// A file of /proc that takes no writes, on a descriptor for writing.
        Eio,
        /// A terminal revoked from this description (`tty::revoke`): EIO.
        Revoked,
    }

    let mut fifo_to_touch = None;
    // What the descriptor is for this write, read from its table entry; None
    // when that needs the process row (a regular file's write limits).
    let classify = |fd_entry: &crate::ipc::fd::FileDescriptor,
                    process: Option<&crate::process::Process>,
                    fifo_to_touch: &mut Option<_>|
     -> Option<WriteOperation> {
        Some(
            match &fd_entry.kind {
                _ if fd_entry.terminal_revoked() => WriteOperation::Revoked,
                FdKind::Ipc(_) if !fd_entry.writable() => WriteOperation::Ebadf,
                FdKind::Ipc(file) => {
                    WriteOperation::Ipc {
                        file: file.clone(),
                        append: fd_entry.status_flags() & crate::ipc::fd::status_flags::O_APPEND != 0,
                        is_nonblocking: fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0,
                        status: fd_entry.status_flags(),
                    }
                }
                FdKind::StdIo(n) if *n == 1 || *n == 2 => WriteOperation::StdIo {
                    is_nonblocking: fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0,
                },
                FdKind::StdIo(_) => WriteOperation::Ebadf, // stdin - can't write
                FdKind::PipeWrite(pipe_buffer) => WriteOperation::Pipe {
                    pipe_buffer: pipe_buffer.clone(),
                    is_nonblocking: (fd_entry.status_flags()
                        & crate::ipc::fd::status_flags::O_NONBLOCK)
                        != 0,
                },
                FdKind::PipeRead(_) => WriteOperation::Ebadf,
                FdKind::FifoWrite(_path, pipe_buffer, entry)
                | FdKind::FifoReadWrite(_path, pipe_buffer, entry) => {
                    *fifo_to_touch = Some(entry.clone());
                    WriteOperation::Fifo {
                        pipe_buffer: pipe_buffer.clone(),
                        is_nonblocking: (fd_entry.status_flags()
                            & crate::ipc::fd::status_flags::O_NONBLOCK)
                            != 0,
                    }
                }
                FdKind::FifoRead(_, _, _) => WriteOperation::Ebadf,
                FdKind::Socket(socket) => WriteOperation::Socket {
                    socket: socket.clone(),
                    is_nonblocking: (fd_entry.status_flags()
                        & crate::ipc::fd::status_flags::O_NONBLOCK)
                        != 0,
                },
                // A description opened O_RDONLY is not writable (EBADF).
                FdKind::RegularFile(_) if !fd_entry.writable() => WriteOperation::Ebadf,
                FdKind::RegularFile(file) => WriteOperation::RegularFile {
                    file: file.clone(),
                    description: fd_entry.open_description(),
                    unprivileged: !process?.cred.has(crate::process::capability::FSETID, Over::First),
                    size_limit: process?.limits.get(crate::process::limits::FSIZE).soft,
                },
                FdKind::Directory(_) => WriteOperation::Eisdir,
                FdKind::Device(device_type) => WriteOperation::Device {
                    device_type: device_type.clone(),
                    description: fd_entry.open_description(),
                    is_nonblocking: fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0,
                    opened: fd_entry.opened(),
                },
                FdKind::DevfsDirectory => WriteOperation::Eisdir,
                FdKind::DevptsDirectory => WriteOperation::Eisdir,
                // A description opened O_RDONLY is not writable (EBADF).
                FdKind::PtyMaster(_) | FdKind::PtySlave(_) if !fd_entry.writable() => WriteOperation::Ebadf,
                FdKind::PtyMaster(pair) => WriteOperation::PtyMaster {
                    hold: crate::tty::pty::PtyHold::master(pair),
                    is_nonblocking: (fd_entry.status_flags()
                        & crate::ipc::fd::status_flags::O_NONBLOCK)
                        != 0,
                },
                FdKind::PtySlave(pair) => WriteOperation::PtySlave {
                    hold: crate::tty::pty::PtyHold::slave(pair),
                    is_nonblocking: (fd_entry.status_flags()
                        & crate::ipc::fd::status_flags::O_NONBLOCK)
                        != 0,
                    opened: fd_entry.opened(),
                },
                FdKind::ProcfsFile(file) => {
                    use crate::fs::procfs::ProcEntryType;
                    match file.source {
                        ProcEntryType::Sysctl(node) if node.writable() => {
                            WriteOperation::Sysctl(node, file.clone())
                        }
                        ProcEntryType::PidOomScoreAdj(pid) => WriteOperation::OomScoreAdj(pid),
                        ProcEntryType::Holds(pid, held) if held.of_user_ns() && fd_entry.writable() => {
                            WriteOperation::UserNamespace(pid, held, file.clone())
                        }
                        ProcEntryType::Sysfs(node) if node.writable() && fd_entry.writable() => WriteOperation::Unsupported,
                        _ if !fd_entry.writable() => WriteOperation::Ebadf,
                        _ => comm_task(fd_entry).map_or(WriteOperation::Eio, |(pid, tid)| WriteOperation::Comm(pid, tid)),
                    }
                }
                FdKind::ProcfsDirectory { .. } => WriteOperation::Eisdir,
                FdKind::Epoll(_) => WriteOperation::Ebadf,
            }
        )
    };
    let write_op = 'classify: {
        let thread_id = match crate::task::scheduler::current_thread_id() {
            Some(id) => id,
            None => break 'classify WriteOperation::StdIo { is_nonblocking: true },
        };
        let fd = match target {
            Target::Number(fd) => fd,
            // A regular file, which alone needs the row, is written as a whole.
            Target::Vector { entry, .. } => {
                break 'classify match entry.allows_io(true) {
                    true => classify(entry, None, &mut fifo_to_touch).unwrap_or(WriteOperation::Ebadf),
                    false => WriteOperation::Ebadf,
                }
            }
        };
        // x86_64: the descriptor from the thread's own reference to its table,
        // without PROCESS_MANAGER (#1650), unless the write needs the row.
        #[cfg(target_arch = "x86_64")]
        let quick = current_fd_table().and_then(|table| {
            table.try_read_lockless(|inner| match inner.get_for_write(fd as i32) {
                Some(fd_entry) => classify(fd_entry, None, &mut fifo_to_touch).inspect(|_| written.on(fd_entry)),
                None => Some(WriteOperation::Ebadf),
            })
        });
        #[cfg(not(target_arch = "x86_64"))]
        let quick: Option<Option<WriteOperation>> = None;
        match quick.flatten() {
            Some(write_op) => write_op,
            None => {
                let manager_guard = crate::process::manager();
                let process = match &*manager_guard {
                    Some(manager) => match manager.find_process_by_thread(thread_id) {
                        Some((_pid, p)) => p,
                        None => {
                            // Fall back to stdio behavior for kernel threads,
                            // which do not wait for a stopped terminal.
                            break 'classify WriteOperation::StdIo { is_nonblocking: true };
                        }
                    },
                    None => {
                        break 'classify WriteOperation::StdIo { is_nonblocking: true };
                    }
                };

                // Look up the file descriptor
                let fd_entry = match process.fd_table.get_for_write(fd as i32) {
                    Some(entry) => entry,
                    None => {
                        return SyscallResult::Err(9); // EBADF
                    }
                };

                written.on(fd_entry);
                match classify(fd_entry, Some(process), &mut fifo_to_touch) {
                    Some(write_op) => write_op,
                    None => WriteOperation::Ebadf,
                }
                // manager_guard dropped here, releasing the lock before I/O
            }
        }
    };

    if let WriteOperation::Socket {
        socket,
        is_nonblocking,
    } = &write_op
    {
        if matches!(&socket.proto, crate::socket::object::SocketProto::Tcp(_)) {
            return super::socket::tcp_socket_write(
                socket,
                buf_ptr,
                count as usize,
                *is_nonblocking,
            );
        }
    }

    // A large write to a file takes its bytes from the caller's pages (#3044).
    if count as usize > super::user_bytes::COPIED {
        if let WriteOperation::RegularFile { file, description, unprivileged, size_limit } = &write_op {
            let vector = [super::iovec_range::IoVec { iov_base: buf_ptr, iov_len: count }];
            return super::iovec::transfer_result(write_user_file(
                file, description, *unprivileged, *size_limit, &vector, count as usize, signal_limit,
            ));
        }
    }

    if let WriteOperation::Ipc { file, append, status, .. } = &write_op {
        if let Some(served) = file.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
            return super::iovec::transfer_result(served.write_call(count as usize, *status, &mut |part| {
                copy_from_user(buf_ptr + part.start as u64, part.len())
            }));
        }
        if file.goes_on() {
            let at = if *append { WriteAt::End } else { WriteAt::Position };
            return super::iovec::transfer_result(file.write_whole(count as usize, at, &mut |part| {
                copy_from_user(buf_ptr + part.start as u64, part.len())
            }));
        }
    }

    // Only byte-stream descriptors opt into a bounded snapshot. In particular,
    // do not split a pipe's atomic write, a socket message or a device record.
    let bounded = matches!(write_op, WriteOperation::Pipe { .. } | WriteOperation::Fifo { .. });
    let copy_length = match &write_op {
        WriteOperation::Ipc { file, .. } => file.write_buffer_size(count as usize),
        _ if bounded => (count as usize).min(regular_read::CHUNK),
        _ => count as usize,
    };
    let mut small = [0u8; regular_read::SMALL];
    let mut large;
    let buffer: &mut [u8] = match small.get_mut(..copy_length) {
        Some(small) => {
            if let Err(errno) = super::userptr::read_user_bytes(small.as_mut_ptr(), buf_ptr, copy_length) {
                return SyscallResult::Err(errno);
            }
            small
        }
        None => {
            large = match copy_from_user(buf_ptr, copy_length) {
                Ok(buf) => buf,
                Err(errno) => return SyscallResult::Err(errno),
            };
            &mut large
        }
    };

    // Now perform the actual I/O operation without holding the manager lock
    let result = match write_op {
        WriteOperation::Sysctl(node, file) => match file.write(buffer.len(), |position| node.write(position, &buffer)) {
            Ok(()) => SyscallResult::Ok(count),
            Err(e) => SyscallResult::Err(e),
        },
        WriteOperation::UserNamespace(pid, held, file) => {
            let store = |position| crate::fs::procfs::write_user_ns(pid, held, position, &buffer, &file.opener);
            match file.write(buffer.len(), store) {
                Ok(()) => SyscallResult::Ok(count),
                Err(e) => SyscallResult::Err(e),
            }
        }
        WriteOperation::Comm(pid, tid) => match crate::fs::procfs::write_comm(pid, tid, &buffer) {
            Ok(()) => SyscallResult::Ok(count),
            Err(e) => SyscallResult::Err(e),
        },
        WriteOperation::OomScoreAdj(pid) => match crate::fs::procfs::write_oom_score_adj(pid, &buffer) {
            Ok(()) => SyscallResult::Ok(count),
            Err(e) => SyscallResult::Err(e),
        },
        WriteOperation::Ipc { file, append, is_nonblocking, status } => super::iovec::transfer_result(
            match file.as_any().downcast_ref::<crate::fs::devfs::disk_file::DiskFile>() {
                Some(disk) => disk.write_synced(&buffer, status),
                None => file.write_with_status(&buffer, append, is_nonblocking),
            },
        ),
        WriteOperation::StdIo { is_nonblocking } => {
            if let Some(tty) = crate::tty::console() {
                use crate::tty::{ctty::TtyRef, jobctl::{check, JobOp}};
                if let Err(e) = check(&TtyRef::Vt(tty), JobOp::Write) {
                    return SyscallResult::Err(e as u64);
                }
            }
            // vhangup does not take tty1 from the initial streams.
            write_to_stdio(&buffer, is_nonblocking, u64::MAX)
        }
        WriteOperation::Ebadf => SyscallResult::Err(9), // EBADF
        WriteOperation::Unsupported => SyscallResult::Err(super::errno::EOPNOTSUPP as u64),
        WriteOperation::Eisdir => SyscallResult::Err(super::errno::EISDIR as u64),
        WriteOperation::Eio => SyscallResult::Err(super::errno::EIO as u64),
        WriteOperation::Revoked => SyscallResult::Err(super::errno::EIO as u64),
        WriteOperation::PtyMaster { hold, is_nonblocking } => {
            crate::tty::pty::io::write_master(hold.pair(), &buffer, is_nonblocking)
        }
        WriteOperation::PtySlave { hold, is_nonblocking, opened } => {
            crate::tty::pty::io::write_slave(hold.pair(), &buffer, is_nonblocking, opened)
        }
        WriteOperation::Pipe {
            pipe_buffer,
            is_nonblocking,
        }
        | WriteOperation::Fifo {
            pipe_buffer,
            is_nonblocking,
        } => super::blocking_io::write_pipe_from(&pipe_buffer, buffer, buf_ptr, count as usize, is_nonblocking),
        WriteOperation::Socket {
            socket,
            is_nonblocking,
        } => super::socket::socket_write(&socket, &buffer, is_nonblocking),
        WriteOperation::Device { device_type, description: _description, is_nonblocking, opened } => {
            use crate::fs::devfs::DeviceType;
            match device_type {
                DeviceType::Console | DeviceType::Tty0 | DeviceType::Vt(_) => {
                    crate::tty::vt_ioctl::write(device_type, &buffer, is_nonblocking, opened)
                }
                DeviceType::Tty => write_to_stdio(&buffer, is_nonblocking, opened),
                device => super::iovec::transfer_result(super::device_io::write(device, &buffer)),
            }
        }
        WriteOperation::RegularFile {
            file,
            description,
            unprivileged,
            size_limit,
        } => match write_regular_file(
            &file,
            &description,
            unprivileged,
            size_limit,
            (&*buffer).into(),
            signal_limit,
        ) {
            Ok(bytes) => SyscallResult::Ok(bytes),
            Err(error) => SyscallResult::Err(error),
        },
    };
    if matches!(result, SyscallResult::Ok(n) if n > 0) {
        if let Some(entry) = fifo_to_touch {
            super::fs::touch_fifo(&entry, false);
        }
    }
    result
}

/// Write a file from the caller's buffers at the description's cursor.
pub(super) fn write_user_file(
    file: &crate::ipc::fd::RegularFile,
    description: &crate::ipc::fd::OpenFileDescription,
    unprivileged: bool,
    size_limit: u64,
    vectors: &[super::iovec_range::IoVec],
    length: usize,
    signal_limit: bool,
) -> Result<u64, u64> {
    // The bytes are taken before the cursor's gate is entered.
    let taken = super::user_bytes::take(&file.open.node, vectors, length, true)?;
    write_regular_file(file, description, unprivileged, size_limit, taken.bytes(), signal_limit)
}

/// One write at the file's end that leaves its position alone (pwritev2(2) with O_APPEND
/// and an offset). `description` has O_APPEND.
pub(super) fn append_user_file(
    file: &crate::ipc::fd::RegularFile,
    description: &crate::ipc::fd::OpenFileDescription,
    vectors: &[super::iovec_range::IoVec],
    length: usize,
) -> Result<u64, u64> {
    let unprivileged = crate::fs::permissions::Credentials::current(false)?.clears_set_id();
    let taken = super::user_bytes::take(&file.open.node, vectors, length, true)?;
    write_from(file, description, &mut 0, unprivileged, super::resource::current_fsize(), taken.bytes(), true)
}

/// Write to one open description, including EOF selection for an append.
pub(crate) fn write_regular_file(
    file: &crate::ipc::fd::RegularFile,
    description: &crate::ipc::fd::OpenFileDescription,
    unprivileged: bool,
    size_limit: u64,
    bytes: crate::fs::vfs::WriteBytes<'_>,
    signal_limit: bool,
) -> Result<u64, u64> {
    let mut position = file.position.enter()?;
    write_from(file, description, &mut position, unprivileged, size_limit, bytes, signal_limit)
}

fn write_from(
    file: &crate::ipc::fd::RegularFile,
    description: &crate::ipc::fd::OpenFileDescription,
    position: &mut u64,
    unprivileged: bool,
    size_limit: u64,
    bytes: crate::fs::vfs::WriteBytes<'_>,
    signal_limit: bool,
) -> Result<u64, u64> {
    // Read once: F_SETFL meanwhile changes nothing for this call.
    let status = description.status_flags();
    super::synced::whole(
        position,
        |position| write_entered_file(file, status, position, unprivileged, size_limit, bytes, signal_limit),
        |at, bytes| super::synced::file(status, file.open.fs.as_ref(), &file.open.node, at, bytes),
    )
}

/// One piece of `write_regular_file`, for a caller that has entered the file's
/// `position`, that ends all its pieces as `synced` says, and that read the
/// description's `status` flags once for all of them.
pub(crate) fn write_entered_file(
    file: &crate::ipc::fd::RegularFile,
    status: u32,
    position: &mut u64,
    unprivileged: bool,
    size_limit: u64,
    bytes: crate::fs::vfs::WriteBytes<'_>,
    signal_limit: bool,
) -> Result<u64, u64> {
    use crate::fs::vfs::{WriteAt, WriteReq};

    let append = status & crate::ipc::fd::status_flags::O_APPEND != 0;
    // Where an append begins is known only under the filesystem's lock.
    let direct = super::direct_io::asked(status, if append { 0 } else { *position }, bytes.len() as u64)?;
    may_write_contents(file.open.fs.as_ref(), file.open.node.ino, append)?;
    let req = WriteReq {
        at: match (append, direct) {
            (false, _) => WriteAt::Offset(*position),
            (true, false) => WriteAt::Append,
            (true, true) => WriteAt::AlignedAppend(super::direct_io::UNIT as u32),
        },
        limit: size_limit,
        clear_setid: unprivileged,
    };
    if bytes.len() != 0 {
        crate::fs::vfs::capability::end(&file.open.node)?;
    }
    // The backend chooses append EOF under inode write exclusion, including
    // when another open description writes to the same inode.
    match write_with_memory(file.open.fs.as_ref(), &file.open.node, req, bytes) {
        Ok(written) => {
            crate::memory::oom::note_changed();
            *position = written.offset + written.bytes as u64;
            Ok(written.bytes as u64)
        }
        Err(error) => {
            if matches!(error, crate::fs::vfs::WriteError::FileSizeLimit) && signal_limit {
                super::resource::signal_fsize();
            }
            Err(error.errno().into())
        }
    }
}

/// One write to a filesystem, which waits for memory where that is known to have
/// changed nothing. The others say ENOMEM.
fn write_with_memory(
    fs: &dyn crate::fs::vfs::FileSystem,
    node: &crate::fs::vfs::VNode,
    req: crate::fs::vfs::WriteReq,
    bytes: crate::fs::vfs::WriteBytes<'_>,
) -> Result<crate::fs::vfs::WriteResult, crate::fs::vfs::WriteError> {
    if fs.refuses_unchanged() {
        crate::memory::oom::with_memory(|| fs.write_from(node, req, bytes))
    } else {
        fs.write_from(node, req, bytes)
    }
}

/// Helper function to write to stdio through TTY layer
///
/// This is the POSIX-correct way to write stdout/stderr. All output goes through
/// the TTY layer which handles:
/// - OPOST output processing
/// - ONLCR (NL -> CR-NL conversion when enabled)
/// - Carriage return handling (\r moves to start of line without newline)
fn write_to_stdio(buffer: &[u8], nonblocking: bool, opened: u64) -> SyscallResult {
    // Route all stdout/stderr writes through the TTY layer for POSIX-compliant
    // output processing. The TTY layer handles:
    // - OPOST flag processing
    // - ONLCR (newline -> carriage return + newline conversion)
    // - Direct output of control characters like \r
    match crate::tty::write_output(buffer, nonblocking, opened) {
        Ok(written) => {
            crate::tty::times::vt_was_written(1, written);
            SyscallResult::Ok(written as u64)
        }
        Err(e) => SyscallResult::Err(e as u64),
    }
}

/// Testing-only pipe-wake handshake (pipe_test): 0 queries state, 1 arms
/// this reader, and 2 releases it after the writer requests a reschedule.
/// States: 0 idle, 1 armed, 2 committed to waiting, 3 held, 4 released,
/// 5 watchdog expired. Preemption remains disabled while held.
#[cfg(feature = "testing")]
pub(super) const PIPE_WAKE_HOLD: u64 = 0xB813_0005;
#[cfg(feature = "testing")]
static PIPE_WAKE_HOLD_TID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "testing")]
static PIPE_WAKE_STATE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "testing")]
pub(super) fn arm_pipe_wake_hold(command: u64) -> SyscallResult {
    match command {
        0 => SyscallResult::Ok(PIPE_WAKE_STATE.load(Ordering::Acquire)),
        1 => {
            let Some(tid) = crate::task::scheduler::current_thread_id() else {
                return SyscallResult::Err(3); // ESRCH
            };
            PIPE_WAKE_STATE.store(1, Ordering::Relaxed);
            PIPE_WAKE_HOLD_TID.store(tid, Ordering::Release);
            SyscallResult::Ok(0)
        }
        2 => match PIPE_WAKE_STATE.compare_exchange(3, 4, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => SyscallResult::Ok(0),
            Err(_) => SyscallResult::Err(16), // EBUSY: reader was not held
        },
        _ => SyscallResult::Err(22), // EINVAL
    }
}

#[cfg(feature = "testing")]
fn hold_pipe_wake(thread_id: u64) {
    if PIPE_WAKE_HOLD_TID.load(Ordering::Acquire) != thread_id {
        return;
    }
    PIPE_WAKE_STATE.store(3, Ordering::Release);
    let now = || {
        let (secs, nanos) = crate::time::get_monotonic_time_ns();
        secs * 1_000_000_000 + nanos
    };
    let end = now() + 30_000_000_000;
    while PIPE_WAKE_STATE.load(Ordering::Acquire) == 3 {
        if now() >= end {
            // A timeout is observable and cannot count as a released hold.
            let _ = PIPE_WAKE_STATE.compare_exchange(3, 5, Ordering::AcqRel, Ordering::Acquire);
            break;
        }
        core::hint::spin_loop();
    }
    PIPE_WAKE_HOLD_TID.store(0, Ordering::Release);
}

/// sys_read - Read from a file descriptor
///
/// Supports stdin (with blocking), stdout/stderr (error), and pipe read ends.
/// A pipe's read end, read without PROCESS_MANAGER held: what is buffered,
/// or a wait for data, end of file or a signal (`sys_read`).
fn read_pipe(
    pipe_buffer_clone: alloc::sync::Arc<spin::Mutex<crate::ipc::pipe::PipeBuffer>>,
    is_nonblocking: bool,
    buf_ptr: u64,
    count: u64,
) -> SyscallResult {
    // The bytes go through a bounded buffer: what the pipe holds, not what
    // the caller asks for, says how much there is to read (#2400).
    let mut small = [0u8; regular_read::SMALL];
    let mut large;
    let user_buf = match small.get_mut(..count as usize) {
        Some(small) => small,
        None => {
            large = match zeros((count as usize).min(regular_read::CHUNK)) {
                Ok(buffer) => buffer,
                Err(errno) => return SyscallResult::Err(errno),
            };
            &mut large[..]
        }
    };

    // Try to read - if empty and blocking, we'll enter blocking path
    loop {
        match crate::ipc::pipe::read_to_user(&pipe_buffer_clone, user_buf, buf_ptr, count as usize) {
            Ok(n) => {
                log::debug!("sys_read: Read {} bytes from pipe", n);
                return SyscallResult::Ok(n as u64);
            }
            Err(11) => {
                // EAGAIN - buffer empty but writers exist
                if is_nonblocking {
                    log::debug!("sys_read: Pipe empty, O_NONBLOCK set - returning EAGAIN");
                    return SyscallResult::Err(11); // EAGAIN
                }

                // === BLOCKING PATH ===
                let thread_id = match crate::task::scheduler::current_thread_id() {
                    Some(tid) => tid,
                    None => return SyscallResult::Err(3), // ESRCH
                };

                log::debug!(
                    "sys_read: Pipe empty, thread {} entering blocking path",
                    thread_id
                );

                // Register as waiter BEFORE setting blocked state (race condition fix)
                let place = crate::memory::oom::with_memory(|| pipe_buffer_clone.lock().try_add_read_waiter(thread_id));
                if let Err(e) = place {
                    return SyscallResult::Err(e as u64);
                }

                // Block the thread
                crate::task::scheduler::with_current(|sched| {
                    sched.block_current_in_syscall();
                });

                // Check if data arrived during setup (race condition fix)
                let data_ready = {
                    let pipe = pipe_buffer_clone.lock();
                    pipe.has_data_or_eof()
                };

                if data_ready {
                    // Data arrived during setup - unblock and retry immediately
                    crate::task::scheduler::with_current(|sched| {
                        if let Some(thread) = sched.current_thread_mut() {
                            thread.blocked_in_syscall = false;
                            thread.set_ready();
                        }
                    });
                    continue; // Retry read
                }

                #[cfg(feature = "testing")]
                if PIPE_WAKE_HOLD_TID.load(Ordering::Acquire) == thread_id {
                    // Published after the setup race check, so a writer that
                    // sees 2 makes this reader pass through hold_pipe_wake.
                    PIPE_WAKE_STATE.store(2, Ordering::Release);
                }

                // Preemption stays disabled until the signal check below has run (#1230):
                // see `blocking_io::wait_prepared`.

                // HLT loop - wait for data or EOF
                loop {
                    // Check for pending signals that should interrupt this syscall
                    if let Some(e) = crate::syscall::check_signals_for_restartable_wait() {
                        // Signal pending - clean up and return EINTR
                        {
                            let mut pipe = pipe_buffer_clone.lock();
                            pipe.remove_read_waiter(thread_id);
                        }
                        crate::task::scheduler::with_current(|sched| {
                            if let Some(thread) = sched.current_thread_mut() {
                                thread.blocked_in_syscall = false;
                                thread.set_ready();
                            }
                        });
                        log::debug!(
                            "sys_read: Pipe thread {} interrupted by signal (EINTR)",
                            thread_id
                        );
                        return SyscallResult::Err(e as u64);
                    }

                    crate::per_cpu::preemption_release();
                    crate::task::scheduler::yield_current();
                    crate::arch_halt_while_blocked();
                    crate::per_cpu::preemption_hold();

                    // Once woken, the thread is no longer blocked in a system call.
                    let still_blocked = crate::task::scheduler::with_current(|sched| {
                        sched.current_thread_mut().is_some_and(|thread| {
                            let blocked = thread.state == crate::task::thread::ThreadState::Blocked;
                            thread.blocked_in_syscall &= blocked;
                            blocked
                        })
                    })
                    .unwrap_or(false);

                    if !still_blocked {
                        log::debug!(
                            "sys_read: Pipe thread {} woken from blocking",
                            thread_id
                        );
                        break;
                    }
                }
                #[cfg(feature = "testing")]
                hold_pipe_wake(thread_id);

                // A reschedule requested since the wake stays pending for the
                // syscall return (#1753).
                reset_quantum();

                // Continue loop to retry read
                continue;
            }
            Err(e) => {
                log::debug!("sys_read: Pipe read error: {}", e);
                return SyscallResult::Err(e as u64);
            }
        }
    }
}

/// x86_64: what `sys_read` found without PROCESS_MANAGER.
#[cfg(target_arch = "x86_64")]
enum QuickRead {
    Pipe(alloc::sync::Arc<spin::Mutex<crate::ipc::pipe::PipeBuffer>>, bool),
    Ipc(alloc::sync::Arc<dyn crate::ipc::object::IpcFile>, bool),
}

/// x86_64: the calling thread's descriptor table, from the reference its row
/// publishes (`Process::publish_fd_table`), without PROCESS_MANAGER (#1650).
#[cfg(target_arch = "x86_64")]
pub(super) fn current_fd_table() -> Option<crate::ipc::FdTable> {
    let thread = crate::per_cpu::current_thread()?;
    let reference = thread.signals.fd_table.try_lock()?.clone()?;
    reference.upgrade()
}

pub fn sys_read(fd: u64, buf_ptr: u64, count: u64) -> SyscallResult {
    read_target(Target::Number(fd), buf_ptr, count)
}

fn read_target(target: Target<'_>, buf_ptr: u64, count: u64) -> SyscallResult {
    // A buffer after the first waits for nothing.
    let later = matches!(target, Target::Vector { first: false, .. });
    // Keep the blocking routes in sys_read. The closure funnels early
    // returns through the same accounting as the final descriptor match.
    let mut found = Acted::new(IN_ACCESS);
    let mut read = || -> SyscallResult {
    use crate::ipc::FdKind;

    // Validate buffer pointer and count
    if count == 0 {
        // Linux checks the descriptor before honouring a degenerate transfer
        // (#670): a zero-length operation on a bad descriptor is EBADF, not 0.
        let entry = match target {
            Target::Number(fd) => empty_transfer(fd as i32, false),
            Target::Vector { .. } => Ok(None),
        };
        let entry = match entry {
            Ok(Some(entry)) => entry,
            Ok(None) => return SyscallResult::Ok(0),
            Err(e) => return SyscallResult::Err(e),
        };
        let nonblocking = entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0;
        return match &entry.kind {
            FdKind::Ipc(file) if file.answers_empty_read() => {
                super::iovec::transfer_result(file.read_with_status(buf_ptr, 0, nonblocking))
            }
            FdKind::Epoll(_) => SyscallResult::Err(super::errno::EINVAL as u64),
            FdKind::PipeWrite(_) | FdKind::FifoWrite(..) => SyscallResult::Err(super::errno::EBADF as u64),
            FdKind::Directory(_) | FdKind::DevfsDirectory | FdKind::DevptsDirectory | FdKind::ProcfsDirectory { .. } => {
                SyscallResult::Err(super::errno::EISDIR as u64)
            }
            _ => SyscallResult::Ok(0),
        };
    }

    // Get current process to look up fd
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            // Fall back to stdin behavior for kernel threads
            return SyscallResult::Ok(0);
        }
    };
    // x86_64: a pipe or IPC object's descriptor from the thread's own
    // reference to its table, without PROCESS_MANAGER (#1650).
    #[cfg(target_arch = "x86_64")]
    if let Some(found) = current_fd_table().and_then(|table| {
        let Target::Number(fd) = target else { return None };
        table.try_read_lockless(|inner| {
            inner.get_for_read(fd as i32).inspect(|fd_entry| {
                if matches!(fd_entry.kind, FdKind::Ipc(_)) && fd_entry.readable() {
                    found.on(fd_entry);
                }
            }).map(|fd_entry| match &fd_entry.kind {
                FdKind::PipeRead(pipe_buffer) => Some(QuickRead::Pipe(
                    pipe_buffer.clone(),
                    fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0,
                )),
                FdKind::Ipc(file) if fd_entry.readable() => Some(QuickRead::Ipc(file.clone(), fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0)),
                _ => None,
            })
        })
    }) {
        match found {
            None => return SyscallResult::Err(9), // EBADF
            Some(Some(QuickRead::Pipe(pipe_buffer, is_nonblocking))) => {
                return read_pipe(pipe_buffer, is_nonblocking, buf_ptr, count);
            }
            Some(Some(QuickRead::Ipc(file, nonblocking))) => {
                return match file.read_with_status(buf_ptr, count as usize, nonblocking) {
                    Ok(n) => SyscallResult::Ok(n),
                    Err(e) => SyscallResult::Err(e),
                };
            }
            Some(None) => {}
        }
    }
    let manager_guard = matches!(target, Target::Number(_)).then(crate::process::manager);
    let fd_entry = match (target, &manager_guard) {
        (Target::Vector { entry, .. }, _) => match entry.allows_io(false) {
            true => entry,
            false => return SyscallResult::Err(9), // EBADF
        },
        (Target::Number(fd), guard) => {
            let row = guard.as_ref().and_then(|guard| guard.as_ref()?.find_process_by_thread(thread_id));
            // Fall back to stdin behavior for kernel threads
            let Some((_, process)) = row else { return SyscallResult::Ok(0) };
            // Look up the file descriptor
            match process.fd_table.get_for_read(fd as i32) {
                Some(entry) => entry,
                None => {
                    log::error!("sys_read: Bad fd {}", fd);
                    return SyscallResult::Err(9); // EBADF
                }
            }
        }
    };
    found.on(fd_entry);

    if let FdKind::Device(device) = &fd_entry.kind {
        if !device.is_terminal() {
            let device = *device;
            let entry = match fd_entry.try_snapshot() {
                Ok(entry) => entry,
                Err(error) => return SyscallResult::Err(error as u64),
            };
            drop(manager_guard);
            return super::iovec::transfer_result(super::device_io::read(&entry, device, buf_ptr, count));
        }
    }

    match &fd_entry.kind {
        FdKind::Ipc(file) => {
            if !fd_entry.readable() {
                return SyscallResult::Err(super::errno::EBADF as u64);
            }
            let nonblocking = later || fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0;
            let file = file.clone();
            drop(manager_guard);
            match file.read_with_status(buf_ptr, count as usize, nonblocking) {
                Ok(n) => SyscallResult::Ok(n),
                Err(e) => SyscallResult::Err(e),
            }
        }
        FdKind::StdIo(0) => {
            let is_nonblocking =
                later || fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0;
            drop(manager_guard);
            let mut user_buf = match zeros((count as usize).min(regular_read::CHUNK)) {
                Ok(buffer) => buffer,
                Err(errno) => return SyscallResult::Err(errno),
            };
            // Inherited stdin needs the same guarded check-and-park as an
            // opened console: input arriving before park must keep it awake.
            match super::blocking_io::read_console(&mut user_buf, is_nonblocking, &|| true) {
                Ok(n) => {
                    if n > 0 && copy_to_user(buf_ptr, user_buf.as_ptr() as u64, n).is_err() {
                        return SyscallResult::Err(14);
                    }
                    SyscallResult::Ok(n as u64)
                }
                Err(error) => SyscallResult::Err(error as u64),
            }
        }
        FdKind::StdIo(_) => {
            // stdout/stderr - can't read
            SyscallResult::Err(9) // EBADF
        }
        FdKind::PipeRead(pipe_buffer) => {
            // Check O_NONBLOCK status flag
            let is_nonblocking =
                later || (fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK) != 0;
            let pipe_buffer_clone = pipe_buffer.clone();

            // CRITICAL: Release process manager lock before potentially blocking!
            // If we hold the lock while blocked in the HLT loop, timer interrupts
            // cannot perform context switches to other threads (like the child
            // process that needs to write to the pipe).
            drop(manager_guard);

            read_pipe(pipe_buffer_clone, is_nonblocking, buf_ptr, count)
        }
        FdKind::PipeWrite(_) => {
            // Can't read from write end of pipe
            SyscallResult::Err(9) // EBADF
        }
        FdKind::FifoRead(_path, pipe_buffer, entry)
        | FdKind::FifoReadWrite(_path, pipe_buffer, entry) => {
            // FIFO read - with blocking support
            let is_nonblocking =
                later || (fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK) != 0;
            let pipe_buffer_clone = pipe_buffer.clone();
            let entry = entry.clone();

            // CRITICAL: Release process manager lock before blocking!
            // If we hold the lock while blocked in the HLT loop, timer interrupts
            // cannot perform context switches to other threads (like the child
            // process that needs to write to the FIFO).
            drop(manager_guard);

            let read_count = (count as usize).min(crate::ipc::pipe::PIPE_BUF_SIZE);
            let mut user_buf = match zeros(read_count) {
                Ok(buffer) => buffer,
                Err(errno) => return SyscallResult::Err(errno),
            };

            // Try to read - if empty and blocking, we'll enter blocking path
            loop {
                match crate::ipc::pipe::read_to_user(&pipe_buffer_clone, &mut user_buf, buf_ptr, read_count) {
                    Ok(n) => {
                        log::debug!("sys_read: Read {} bytes from FIFO", n);
                        if n > 0 {
                            super::fs::touch_fifo(&entry, true);
                        }
                        return SyscallResult::Ok(n as u64);
                    }
                    Err(11) => {
                        // EAGAIN - buffer empty but writers exist
                        if is_nonblocking {
                            log::debug!("sys_read: FIFO empty, O_NONBLOCK set - returning EAGAIN");
                            return SyscallResult::Err(11); // EAGAIN
                        }

                        // === BLOCKING PATH ===
                        let thread_id = match crate::task::scheduler::current_thread_id() {
                            Some(tid) => tid,
                            None => return SyscallResult::Err(3), // ESRCH
                        };

                        log::debug!(
                            "sys_read: FIFO empty, thread {} entering blocking path",
                            thread_id
                        );

                        // Register as waiter BEFORE setting blocked state (race condition fix)
                        let place = crate::memory::oom::with_memory(|| {
                            pipe_buffer_clone.lock().try_add_read_waiter(thread_id)
                        });
                        if let Err(e) = place {
                            return SyscallResult::Err(e as u64);
                        }

                        // Block the thread
                        crate::task::scheduler::with_current(|sched| {
                            sched.block_current_in_syscall();
                        });

                        // Check if data arrived during setup (race condition fix)
                        let data_ready = {
                            let pipe = pipe_buffer_clone.lock();
                            pipe.has_data_or_eof()
                        };

                        if data_ready {
                            // Data arrived during setup - unblock and retry immediately
                            crate::task::scheduler::with_current(|sched| {
                                if let Some(thread) = sched.current_thread_mut() {
                                    thread.blocked_in_syscall = false;
                                    thread.set_ready();
                                }
                            });
                            continue; // Retry read
                        }

                        // Preemption stays disabled until the signal check below has run (#1230):
                        // see `blocking_io::wait_prepared`.

                        // HLT loop - wait for data or EOF
                        loop {
                            // Check for pending signals that should interrupt this syscall
                            if let Some(e) = crate::syscall::check_signals_for_restartable_wait() {
                                // Signal pending - clean up and return EINTR
                                {
                                    let mut pipe = pipe_buffer_clone.lock();
                                    pipe.remove_read_waiter(thread_id);
                                }
                                crate::task::scheduler::with_current(|sched| {
                                    if let Some(thread) = sched.current_thread_mut() {
                                        thread.blocked_in_syscall = false;
                                        thread.set_ready();
                                    }
                                });
                                log::debug!(
                                    "sys_read: FIFO thread {} interrupted by signal (EINTR)",
                                    thread_id
                                );
                                return SyscallResult::Err(e as u64);
                            }

                            crate::per_cpu::preemption_release();
                            crate::task::scheduler::yield_current();
                            crate::arch_halt_while_blocked();
                            crate::per_cpu::preemption_hold();

                            let still_blocked = crate::task::scheduler::with_current(|sched| {
                                if let Some(thread) = sched.current_thread_mut() {
                                    thread.state == crate::task::thread::ThreadState::Blocked
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);

                            if !still_blocked {
                                log::debug!(
                                    "sys_read: FIFO thread {} woken from blocking",
                                    thread_id
                                );
                                break;
                            }
                        }

                        // Clear blocked state
                        crate::task::scheduler::with_current(|sched| {
                            if let Some(thread) = sched.current_thread_mut() {
                                thread.blocked_in_syscall = false;
                            }
                        });
                        // A reschedule requested since the wake stays pending
                        // for the syscall return (#1753).
                        reset_quantum();

                        // Continue loop to retry read
                        continue;
                    }
                    Err(e) => {
                        log::debug!("sys_read: FIFO read error: {}", e);
                        return SyscallResult::Err(e as u64);
                    }
                }
            }
        }
        FdKind::FifoWrite(_, _, _) => {
            // Can't read from write end of FIFO
            SyscallResult::Err(9) // EBADF
        }
        FdKind::Socket(socket) => {
            // read(2) on a socket is a receive with no flags.
            let socket = socket.clone();
            let is_nonblocking =
                later || (fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK) != 0;
            drop(manager_guard);
            super::socket::socket_read(&socket, buf_ptr, count as usize, is_nonblocking)
        }
        // A description opened O_WRONLY is not readable (EBADF).
        FdKind::RegularFile(_) if !fd_entry.readable() => SyscallResult::Err(9),
        FdKind::RegularFile(file_ref) => {
            // Keep the open description alive and release PM before waiting
            // for its cursor or doing I/O.
            let (atime, status) = (fd_entry.updates_atime(), fd_entry.status_flags());
            let file = file_ref.clone();
            drop(manager_guard);
            let mut position = match file.position.enter() {
                Ok(position) => position,
                Err(error) => return SyscallResult::Err(error),
            };
            let (fs, node) = (file.open.fs.as_ref(), &file.open.node);
            let count = match super::direct_io::begin_read(status, fs, node, *position, count) {
                Ok(count) => count,
                Err(error) => return SyscallResult::Err(error),
            };
            let bytes_read = match read_file_at(fs, node, *position, buf_ptr, count, atime, false) {
                Ok(bytes) => bytes,
                Err(error) => return SyscallResult::Err(error),
            };

            crate::memory::oom::note_changed();
            *position += bytes_read;
            drop(position);

            log::debug!(
                "sys_read: Read {} bytes from regular file (inode {})",
                bytes_read,
                node.ino
            );
            SyscallResult::Ok(bytes_read)
        }
        FdKind::Directory(_) => {
            // Cannot read from directory with read() - must use getdents
            log::debug!("sys_read: Cannot read from directory, use getdents instead");
            SyscallResult::Err(super::errno::EISDIR as u64)
        }
        FdKind::Device(device_type) => {
            // Read from devfs device: a terminal, as the others went to device_io
            let device_type = *device_type;
            let is_nonblocking =
                later || (fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK) != 0;
            let opened = fd_entry.opened();
            // Contract 4.1. Hold the description through a concurrent close.
            // Resolve tty0 once for the queue and subsequent revocation checks.
            let _description = fd_entry.open_description();
            let terminal = device_type.terminal();
            drop(manager_guard);
            // A revoked terminal reads as end of file, also once a blocked
            // read is woken by the revocation (`tty::revoke`).
            let live = || {
                !terminal.is_some_and(|number| crate::tty::revoke::vt_revoked_since(number, opened))
            };
            if !live() {
                return SyscallResult::Ok(0);
            }
            let mut user_buf = match zeros((count as usize).min(regular_read::CHUNK)) {
                Ok(buffer) => buffer,
                Err(errno) => return SyscallResult::Err(errno),
            };
            let result = match device_type {
                crate::fs::devfs::DeviceType::Console | crate::fs::devfs::DeviceType::Tty => {
                    super::blocking_io::read_console(&mut user_buf, is_nonblocking, &live).map_err(|e| -e)
                }
                // A virtual terminal reads its own input queue; /dev/tty0 the
                // foreground terminal's at the time of the read.
                _ => {
                    let Some(n) = terminal else { return SyscallResult::Err(super::errno::ENXIO as u64) };
                    super::blocking_io::read_terminal(crate::fs::devfs::DeviceType::Vt(n as u8),
                        &mut user_buf, is_nonblocking, &live).map_err(|e| -e)
                }
            };
            match result {
                Ok(n) => {
                    if n > 0 {
                        // Copy to userspace
                        if copy_to_user(buf_ptr, user_buf.as_ptr() as u64, n).is_err() {
                            return SyscallResult::Err(14); // EFAULT
                        }
                    }
                    log::debug!("sys_read: Read {} bytes from device {:?}", n, device_type);
                    SyscallResult::Ok(n as u64)
                }
                Err(e) => {
                    log::debug!("sys_read: Device read error: {}", e);
                    SyscallResult::Err((-e) as u64)
                }
            }
        }
        FdKind::DevfsDirectory => {
            // Cannot read from directory with read() - must use getdents
            log::debug!("sys_read: Cannot read from /dev directory, use getdents instead");
            SyscallResult::Err(super::errno::EISDIR as u64)
        }
        FdKind::DevptsDirectory => {
            // Cannot read from directory with read() - must use getdents
            log::debug!("sys_read: Cannot read from /dev/pts directory, use getdents instead");
            SyscallResult::Err(super::errno::EISDIR as u64)
        }
        // A description opened O_WRONLY is not readable (EBADF).
        FdKind::PtyMaster(_) | FdKind::PtySlave(_) if !fd_entry.readable() => {
            SyscallResult::Err(super::errno::EBADF as u64)
        }
        FdKind::PtyMaster(pair) | FdKind::PtySlave(pair) => {
            let is_nonblocking =
                later || (fd_entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK) != 0;
            let hold = if matches!(fd_entry.kind, FdKind::PtyMaster(_)) {
                crate::tty::pty::PtyHold::master(pair)
            } else {
                crate::tty::pty::PtyHold::slave(pair)
            };
            let opened = fd_entry.opened();
            drop(manager_guard);
            if hold.is_master() {
                crate::tty::pty::io::read_master(hold.pair(), buf_ptr, count, is_nonblocking)
            } else {
                crate::tty::slave_read::read(hold.pair(), buf_ptr, count, is_nonblocking, opened)
            }
        }
        FdKind::ProcfsFile(file) => {
            let file = file.clone();
            drop(manager_guard);
            let cred = match crate::fs::permissions::Credentials::current(false) {
                Ok(cred) => cred,
                Err(errno) => return SyscallResult::Err(errno),
            };
            let end = file.source.readable_end(cred.has(crate::process::capability::SYS_ADMIN, Over::First));
            match crate::memory::oom::with_memory(|| file.read(end, count as usize, |offset, chunk| {
                copy_to_user(buf_ptr + offset as u64, chunk.as_ptr() as u64, chunk.len())
            })) {
                Ok(copied) => SyscallResult::Ok(copied as u64),
                Err(errno) => SyscallResult::Err(errno),
            }
        }
        FdKind::ProcfsDirectory { .. } => {
            // Cannot read from directory with read() - must use getdents
            log::debug!("sys_read: Cannot read from /proc directory, use getdents instead");
            SyscallResult::Err(super::errno::EISDIR as u64)
        }
        FdKind::Epoll(_) => {
            // Cannot read from epoll fd directly
            SyscallResult::Err(super::errno::EINVAL as u64)
        }
    }
    };
    let result = read();
    if let Some(s) = crate::task::thread::current_thread_signals() {
        use core::sync::atomic::Ordering::Relaxed;
        s.usage.io[2].fetch_add(1, Relaxed);
        if let SyscallResult::Ok(n) = &result {
            s.usage.io[0].fetch_add(*n, Relaxed);
        }
    }
    found.transferred(result, IN_ACCESS)
}

/// sys_yield - Yield CPU to another task
pub fn sys_yield() -> SyscallResult {
    // log::trace!("sys_yield called");

    // With another CPU online and no thread queued on any CPU, there is no
    // thread to yield to, and the scheduling pass would pick this thread
    // again (#1172). That pass runs under the scheduler lock (x86_64: and
    // PROCESS_MANAGER), which timer expiry and dispatch on each CPU need: a
    // process polling with sched_yield kept it held much of the time, and a
    // timed wake waited out any stall of the polling CPU there (#1401). On
    // aarch64 the suite runner's wait for each case yields this way, and its
    // passes were most of the scheduler lock's hold time (#2038). With one
    // CPU online the pass is kept: it switches this thread to idle, the only
    // place idle's housekeeping runs there.
    #[cfg(target_arch = "x86_64")]
    let other_cpu_online = crate::arch_impl::x86_64::smp::cpus_online() > 1;
    #[cfg(target_arch = "aarch64")]
    let other_cpu_online = crate::arch_impl::aarch64::smp::cpus_online() > 1;
    if other_cpu_online && !crate::task::scheduler::thread_queued_anywhere() {
        return SyscallResult::Ok(0);
    }

    // Behind the other threads of its priority, then to the scheduler.
    crate::task::scheduler::note_sched_yield();
    crate::task::scheduler::yield_current();

    // Note: The actual context switch will happen on the next timer interrupt
    // We don't force an immediate switch here because:
    // 1. Software interrupts from userspace context are complex
    // 2. The timer interrupt will fire soon anyway (every 100ms)
    // 3. This matches typical OS behavior where yield is a hint, not a guarantee

    SyscallResult::Ok(0)
}

/// sys_get_time - Get current system time in milliseconds since boot
pub fn sys_get_time() -> SyscallResult {
    let millis = crate::time::get_monotonic_time();
    // log::info!("USERSPACE: sys_get_time called, returning {} ms", millis);
    SyscallResult::Ok(millis)
}

/// sys_fork - Basic fork implementation
/// sys_fork with syscall frame - provides access to actual userspace context
#[cfg(target_arch = "x86_64")]
pub fn sys_fork_with_frame(frame: &super::handler::SyscallFrame) -> SyscallResult {
    // Create a CpuContext from the syscall frame - this captures the ACTUAL register
    // values at the time of the syscall, not the stale values from the last context switch
    let parent_context = crate::task::thread::CpuContext::from_syscall_frame(frame);

    // Call fork with the complete parent context
    super::clone::Made::result(crate::memory::swap::forking(None, Err, || {
        sys_fork_with_parent_context(parent_context.clone(), super::clone::ForkClone::FORK)
    }))
}

/// clone(2), clone3(2), and vfork(2): the child goes on from the caller's
/// registers (`clone::create`).
#[cfg(target_arch = "x86_64")]
pub fn sys_clone_with_frame(
    frame: &super::handler::SyscallFrame,
    request: Result<super::clone_rules::Request, u64>,
) -> SyscallResult {
    let registers = || crate::task::thread::CpuContext::from_syscall_frame(frame);
    super::clone::create(request, registers, |clone| {
        let mut parent_context = registers();
        clone.apply_to_context(&mut parent_context);
        crate::memory::swap::forking(clone.child_set_tid, Err, || {
            sys_fork_with_parent_context(parent_context.clone(), clone.clone())
        })
    })
}

/// sys_fork with full parent context - captures all registers from syscall frame
///
/// NOTE: No `arch_without_interrupts`/`without_interrupts` wrapper around
/// this function's body (#745 precheck C1). x86's PROCESS_MANAGER lock is a
/// bare spinlock with no interrupt masking of its own
/// (`process/mod.rs`'s `#[cfg(not(target_arch = "aarch64"))] manager()` arm).
///
/// Timer dispatch uses non-blocking process-manager acquisition and re-arms
/// resched_wanted when the lock is held. Fault handlers also use try_manager,
/// except the user page-fault and GPF termination arms. Those blocking arms
/// cannot be reached by a kernel-mode fork on the same CPU; on another CPU
/// the runnable fork holder can release the lock. See interrupts.rs and
/// interrupts/context_switch.rs for the acquisition sites.
///
/// This is the same unmasked shape `sys_spawn`'s Window 2 has run in
/// production since #713. Wrapping the whole operation in a hardware
/// interrupt mask would be a STRICTLY LARGER change than anything aarch64's
/// fork ever needed (aarch64 keeps every PM window IRQ-off already) and
/// would make the ENTIRE fork non-preemptible; what masks inside this window
/// today is only what masks everywhere in the kernel -- the heap allocator's
/// own `arch_without_interrupts` bracket around each allocation
/// (`memory/heap.rs:34`-`57`; 1 of the 6 `without_interrupts` occurrences under
/// `kernel/src/memory` and `kernel/src/process`, and the only one this window
/// reaches now that TLS registration is hoisted out). It would also reproduce
/// the interrupt-masking
/// anti-pattern aarch64's own fork history already proved causes a
/// single-CPU deadlock (see
/// `arch_impl/aarch64/syscall_entry.rs::sys_fork_aarch64`'s postmortem
/// comment) -- just with a different lock inventory. See
/// `planning/745-x86-fork/` for the full analysis.
/// claim-lint:ok: "aarch64 keeps every PM window IRQ-off" is the
/// `#[cfg(target_arch = "aarch64")]` arm of `manager()` in
/// kernel/src/process/mod.rs -- one arm, not a survey.
#[cfg(target_arch = "x86_64")]
fn sys_fork_with_parent_context(
    parent_context: crate::task::thread::CpuContext,
    clone: super::clone::ForkClone,
) -> Result<super::clone::Made, u64> {
    use super::errno::{EINVAL, ENOMEM, ESRCH};

    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) if id != 0 => id,
        _ => {
            log::error!("sys_fork: No current thread in scheduler (or idle thread)");
            return Err(EINVAL as u64);
        }
    };

    // Window 1: look up the caller's PID under the PM lock, then drop it --
    // no I/O and no scheduler call inside this lock (mirrors sys_spawn's
    // own Window 1, #713 precheck C6).
    let parent_pid = {
        let manager_guard = crate::process::manager();
        match *manager_guard {
            Some(ref manager) => match manager.find_process_by_thread(current_thread_id) {
                Some((pid, _)) => pid,
                None => {
                    log::error!(
                        "sys_fork: Current thread {} not found in any process",
                        current_thread_id
                    );
                    return Err(ESRCH as u64);
                }
            },
            None => {
                log::error!("sys_fork: Process manager not available");
                return Err(ENOMEM as u64);
            }
        }
    };

    // Reclaim quiesced process resources AND scheduler-owned kernel stacks
    // before consuming another finite kernel-stack-pool slot -- mirrors
    // aarch64 fork's ordering and sys_spawn's own (#713 C8; #745 precheck
    // section 3.2 -- the process-resource reclaim call was missing here
    // entirely). No PM guard is live across either call (#745 precheck C4).
    // claim-lint:ok: guard-liveness across both calls is ratchet-pinned, with
    // its own delete mutations, in tests/fork_lock_order_structure.rs.
    crate::task::process_task::reclaim_deferred_process_resources();
    crate::task::scheduler::reclaim_terminated_threads();

    // Create the child page table OUTSIDE the PM lock -- heap/frame
    // allocation must not run with PM held (creation.rs's documented
    // MEMORY_INFO lock-order rationale, same as sys_spawn).
    let child_page_table = match crate::memory::process_memory::ProcessPageTable::new()
        .and_then(|pt| crate::memory::process_memory::UnpublishedPageTable::new(pt, parent_pid.as_u64()))
    {
        Ok(pt) => pt,
        Err(e) => {
            log::error!("sys_fork: Failed to create child page table: {}", e);
            return Err(ENOMEM as u64);
        }
    };

    // Everything admitting the child's thread allocates, and its thread-index
    // slot, before any of the child is published (DEV-68(2)).
    let admission = match crate::task::scheduler::reserve_admission(
        crate::task::thread::ThreadPrivilege::User,
    ) {
        Ok(admission) => admission,
        Err(refused) => return Err(refused.errno()),
    };
    // The child's exit's room on the reclaim queue, reserved before the child
    // is published and outside PROCESS_MANAGER, because the queue's lock is not
    // taken under it (E1-13c).
    let reclaim_room = match crate::task::process_task::reserve_process_reclaim() {
        Ok(room) => room,
        Err(_) => return Err(ENOMEM as u64),
    };

    // Window 2: take what the fork needs from the parent under the PM lock
    // and claim the parent's address space for the copy (`begin_fork`,
    // `memory::fork_copy`).
    let fork = {
        let mut manager_guard = crate::process::manager().after_fork_copy(|manager| {
            manager.get_process(parent_pid).and_then(|parent| parent.cr3_value())
        });
        match *manager_guard {
            Some(ref mut manager) => {
                if !crate::process::limits::fork_allowed(manager, parent_pid) {
                    return Err(super::errno::EAGAIN as u64);
                }
                manager.begin_fork(parent_pid, child_page_table, &clone, Some(reclaim_room))
            }
            None => Err("Process manager not available"),
        }
    };
    let mut fork = match fork {
        Ok(fork) => fork,
        Err(e) => {
            log::error!("sys_fork: Failed to fork process: {}", e);
            return Err(ENOMEM as u64);
        }
    };

    // Window 3: copy the parent's page tables into the child's without the
    // PM lock, so the other CPUs keep dispatching, and with interrupts enabled,
    // as the whole syscall runs (design §4.3). Preemption stays disabled, as
    // for the whole syscall, so this CPU holds the parent's claim until the
    // copy gives it up, before Window 4 takes the lock (`memory::fork_copy`).
    let copied = fork.copy();

    // Window 4: publish the child under the PM lock. `finish_fork` and
    // `complete_fork` contain no logging of their own -- they run entirely
    // inside this lock, and x86's PM lock is a bare spinlock that blocks all
    // dispatch while held (#745 precheck C9); see their own doc comments in
    // manager.rs, which also name the one callee inside this window that
    // still does log (#756).
    // claim-lint:ok: "entirely inside this lock" is a statement about these two
    // functions, both reached from the call below; the one callee that
    // escapes the no-logging property is #756.
    // Declared before the guard: an abandoned child is released after the PM
    // unlock.
    let mut abandoned = None;
    let mut manager_guard = crate::process::manager();
    let fork_result = match *manager_guard {
        Some(ref mut manager) => manager.finish_fork(fork, copied, parent_context, &mut abandoned),
        None => Err("Process manager not available"),
    };

    match fork_result {
        Ok((child_pid, child_thread)) => {
            // `finish_fork` made the scheduler's copy of the child's main
            // thread before it published the row.
            let child_thread_id = child_thread.id;
            let child_tls_block = child_thread.tls_block;

            // `finish_fork` stored CLONE_CHILD_SETTID before it published the
            // row (`ProcessManager::store_child_set_tid`).
            // Drop the PM lock BEFORE any logging or scheduler operations
            // (mirrors aarch64 fork's own ordering, and is required by the
            // creation-publication lock-order census, #745 precheck C5).
            let made = super::clone::Made::new(child_pid);
            drop(manager_guard);
            clone.store_results(made, child_thread.own_number(), child_thread.address_space.as_deref());

            // TLS registration for the child, hoisted OUT of `complete_fork`
            // (#745 precheck C9/C10, review round 2 B2). `register_thread_tls`
            // masks interrupts, takes the global TLS_MANAGER lock and logs at
            // debug level; running it under the PM lock was an x86-only
            // divergence -- `complete_fork_aarch64` registers no TLS at all.
            // Here is both correct and the latest safe point: the child cannot
            // be dispatched until `spawn_front` below puts it on the ready
            // queue, and `context_switch`'s `switch_tls(thread_id)` (the only
            // consumer of this registration) runs on that dispatch, aborting
            // it if the thread is unregistered. `complete_fork` reserved its
            // room before it published the child, so it does not allocate.
            if let Err(e) = crate::tls::register_thread_tls(child_thread_id, child_tls_block) {
                log::warn!(
                    "sys_fork: Failed to register TLS for child thread {}: {}",
                    child_thread_id,
                    e
                );
            }

            crate::tracing::providers::process::trace_spawn_front(
                current_thread_id as u16,
                child_thread_id as u16,
            );
            crate::task::scheduler::spawn_front_admitted(child_thread, admission);

            log::debug!(
                "sys_fork: Fork successful - parent {} gets child PID {}, thread {}",
                parent_pid.as_u64(),
                child_pid.as_u64(),
                child_thread_id
            );

            Ok(made)
        }
        Err(e) => {
            drop(manager_guard);
            log::error!("sys_fork: Failed to fork process: {}", e);
            Err(ENOMEM as u64)
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub fn sys_fork() -> SyscallResult {
    // DEPRECATED: This function should not be used - use sys_fork_with_frame instead
    // to get the actual register values at syscall time.
    log::error!("sys_fork() called without frame - this path is deprecated and broken!");
    log::error!(
        "The syscall handler should use sys_fork_with_frame() to capture registers correctly."
    );
    SyscallResult::Err(22) // EINVAL - invalid argument
}

/// Load an ELF binary from a filesystem path into a new exec page table.
///
/// Returns the mapped image (or the `#!` line) on success, or an errno on failure.
///
/// NOTE: This function intentionally has NO logging to avoid timing overhead.
/// It's called on every exec syscall, and serial I/O causes CI timing issues.
#[cfg(all(target_arch = "x86_64", feature = "testing"))]
/// The program image at `path`, the identity its set-ID bits confer, and its
/// file.
fn load_elf_from_ext2(
    path: impl AsRef<[u8]>,
) -> Result<(crate::exec_elf::Image, crate::process::credentials::ExecIdentity, alloc::sync::Arc<crate::fs::vfs::exec::Executable>), i32> {
    let cred = crate::fs::permissions::Credentials::current(false).map_err(|errno| errno as i32)?;
    crate::fs::vfs::exec::load_image(path, &cred, crate::syscall::exec::caller_killed,
        crate::exec_elf::Purpose::Exec)
        .map_err(|errno| match errno.0 {
            crate::syscall::errno::EISDIR => crate::syscall::errno::EACCES,
            errno => errno,
        })
}

/// sys_execv_with_frame - Replace the current process with a new program (with argv support)
///
/// This is the extended implementation that supports passing command-line arguments.
/// The kernel sets up argc/argv on the new process's stack following Linux ABI.
///
/// Parameters:
/// - frame: mutable reference to the syscall frame (to update RIP/RSP on success)
/// - request: the program, as execve(2) or execveat(2) names it
/// - argv_ptr: pointer to argv array (array of pointers to null-terminated strings, ending with NULL)
///
/// The argv array should be laid out in user memory as:
///   argv[0] -> pointer to first string (usually program name)
///   argv[1] -> pointer to second string
///   ...
///   argv[n] -> NULL (end of array)
///
/// Load an exec's new page-table root on this CPU now, and make it the root
/// the system call's return restores (`saved_process_cr3`). The CPU then has
/// left the roots the exec superseded, so they can be retired before the
/// return (`retire_superseded_roots`); deferring the load to the return stub
/// (`next_cr3`) would keep the old root in CR3 until then. One CR3 write, as
/// before: the stub restores `saved_process_cr3` only when CR3 differs.
#[cfg(target_arch = "x86_64")]
fn install_exec_root(new_cr3: u64) {
    use x86_64::registers::control::{Cr3, Cr3Flags};
    use x86_64::structures::paging::PhysFrame;
    use x86_64::PhysAddr;

    crate::memory::tlb::note_root_load(new_cr3);
    // SAFETY: the committed root is a `ProcessPageTable` root, which maps the
    // kernel half this code runs on, and its user half is the new image this
    // thread runs next.
    unsafe {
        Cr3::write(PhysFrame::containing_address(PhysAddr::new(new_cr3)), Cr3Flags::empty());
        core::arch::asm!(
            "mov gs:[80], {}",
            in(reg) new_cr3,
            options(nostack, preserves_flags)
        );
    }
    crate::per_cpu::set_next_cr3(0);
}

/// Retire the roots a committed exec superseded here, in the exec, when
/// `retire_now_or_queue` finds that no CPU still holds them; otherwise queue
/// them into the room reserved before the commit. Called once the commit's
/// masked section has ended, with no lock held.
#[cfg(target_arch = "x86_64")]
fn retire_superseded_roots(
    superseded: Option<crate::task::process_task::PendingProcessReclaim>,
    thread_id: u64,
    room: Option<crate::task::process_task::ReclaimRoom>,
) {
    if let Some(reclaim) = superseded.and_then(|reclaim| {
        crate::task::process_task::retire_now_or_queue(
            reclaim,
            thread_id,
            crate::task::process_task::RetireOrigin::Exec,
        )
    }) {
        crate::task::process_task::enqueue_reserved_process_reclaim(reclaim, room);
    }
}

/// Returns: Never returns on success (frame is modified to jump to new program)
/// Returns: Error code on failure
#[cfg(target_arch = "x86_64")]
pub(crate) fn sys_execv_with_frame(
    frame: &mut super::handler::SyscallFrame,
    request: Result<super::exec::Request, u64>,
    argv_ptr: u64,
    envp_ptr: u64,
) -> SyscallResult {
    // The FD_CLOEXEC descriptors a committed exec closed, closed as the
    // last step, outside PROCESS_MANAGER.
    let mut closed: Option<crate::ipc::fd::DeferredFdCloses> = None;
    // The roots a committed exec superseded, retired or queued once the
    // commit's masked section has ended (`retire_superseded_roots`).
    let mut superseded_roots: Option<crate::task::process_task::PendingProcessReclaim> = None;
    // IMPORTANT: Do NOT wrap the entire function in without_interrupts()!
    // ELF loading from ext2 filesystem requires interrupts for VirtIO I/O.
    // Only the final frame manipulation needs to be interrupt-safe.

    log::debug!(
        "sys_execv_with_frame called: argv_ptr={:#x}",
        argv_ptr
    );

    // Get current process and thread
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_execv: No current thread");
            return SyscallResult::Err(22); // EINVAL
        }
    };

    // The whole pathname, up to PATH_MAX, reaches the resolver, which
    // reports ENAMETOOLONG for one that is too long.
    let mut request = match request {
        Ok(request) => request,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let program_name = request.take_path();
    let program_name = program_name.as_slice();


    let mut arguments =
        match super::exec::Arguments::copy_from_user(program_name, argv_ptr, envp_ptr) {
            Ok(arguments) => arguments,
            Err(errno) => return SyscallResult::Err(errno),
        };

    #[cfg(feature = "testing")]
    {
        // Load ELF binary WITH interrupts enabled - ext2 I/O needs timer interrupts
        // for proper VirtIO operation
        let (elf_vec, (image_identity, exe)) =
            match super::exec::read_image(program_name, &mut arguments, |path| {
                match request.load(path, |path| load_elf_from_ext2(path)) {
                    Ok((data, identity, exe)) => Ok((data, (identity, Some(exe)))),
                    // A test image has no pathname in the filesystem.
                    Err(errno) if errno == super::errno::ENOENT && !program_name.contains(&b'/') => {
                        core::str::from_utf8(program_name).ok()
                            .and_then(|name| crate::userspace_test::load_test_binary_from_disk(name).ok())
                            .map(|data| (crate::exec_elf::Image::Bytes(data), (Default::default(), None)))
                            .ok_or(errno)
                    }
                    Err(errno) => Err(errno),
                }
            }) {
                Ok(data) => data,
                Err(errno) => return SyscallResult::Err(errno),
            };

        // Find current process
        // The new image's credentials are decided before its stack is built,
        // so the auxiliary vector reports them; the commit refuses if they change.
        let (current_pid, image_cred, old_gpu_owner) = {
            let manager_guard = crate::process::manager();
            if let Some(ref manager) = *manager_guard {
                if let Some((pid, row)) = manager.find_process_by_thread(current_thread_id) {
                    match manager.credentials_after_exec(pid, image_identity) {
                        Ok(cred) => (pid, cred, row.thread_group_id.unwrap_or(pid.as_u64())),
                        Err(errno) => return SyscallResult::Err(errno as u64),
                    }
                } else {
                    log::error!(
                        "sys_execv: Thread {} not found in any process",
                        current_thread_id
                    );
                    return SyscallResult::Err(3); // ESRCH
                }
            } else {
                log::error!("sys_execv: Process manager not available");
                return SyscallResult::Err(12); // ENOMEM
            }
        };

        log::debug!(
            "sys_execv: Replacing process {} (thread {}) with new program",
            current_pid.as_u64(),
            current_thread_id
        );

        // Borrow the prepared arguments and environment for the stack builder
        let (argv_slices, envp_slices) = match arguments.slices() {
            Ok(slices) => slices,
            Err(errno) => return SyscallResult::Err(errno),
        };
        let process_name = match request.process_name(program_name, exe.as_ref()) {
            Ok(name) => name,
            Err(errno) => return SyscallResult::Err(errno),
        };
        let prepared = match crate::process::manager::ProcessManager::prepare_exec_image(
            current_pid,
            elf_vec,
            Some(&process_name),
            exe,
            program_name,
            &argv_slices,
            &envp_slices,
            image_identity,
            image_cred,
        ) {
            Ok(image) => image,
            Err(error) => return SyscallResult::Err(super::exec::manager_errno(error)),
        };
        // Room on the reclaim queue for the roots the commit supersedes, held
        // before the commit and before any peer is ended: after the commit a
        // queue that cannot grow would abandon them (E1-13).
        let reclaim_room = core::cell::Cell::new(match crate::task::process_task::reserve_process_reclaim() {
            Ok(room) => Some(room),
            Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
        });
        // `attempt` gives back `GroupRunning` while another thread of the
        // process still runs (`ProcessManager::exec_blocked_by_group`);
        // `exec_point::run` waits for that thread and tries again.
        // CRITICAL SECTION: manager call, scheduler commit, CR3 install and frame patch —
        // masked together, same shape as the production arm below (#721 K3/K10).
        let attempt = |current_pid: crate::process::ProcessId,
                       room: &mut crate::process::manager::ExecRoom| crate::arch_without_interrupts(|| {
            let mut manager_guard = crate::process::manager();
            let Some(manager) = manager_guard.as_mut() else {
                log::error!("sys_execv: Process manager not available");
                return super::exec_point::Attempt::Refused; // which ends the process
            };

            let (new_entry_point, new_rsp, commit, superseded) =
                match manager.exec_process_with_argv(current_pid, room) {
                    Ok(value) => value,
                    Err(e) if e == crate::process::manager::EXEC_GROUP_RUNNING => {
                        return super::exec_point::Attempt::GroupRunning;
                    }
                    Err(e) if e == crate::process::manager::EXEC_PAST_POINT_OF_NO_RETURN => {
                        return super::exec_point::Attempt::PastNoReturn;
                    }
                    Err(e) => {
                        log::error!("sys_execv: Failed to exec process: {}", e);
                        return super::exec_point::Attempt::Refused;
                    }
                };

            let new_cr3 = commit.new_page_table_root();

            // #721 K3/X1: read everything needed off the receipt above, then release PM
            // before taking the SCHEDULER lock inside commit.apply() — never read the
            // process manager again after this drop.
            drop(manager_guard);

            // Reset the live state and its backing before publishing the new context.
            crate::arch_impl::x86_64::fpu::reset_current();
            commit.apply();
            crate::tls::install_exec_fs_base(current_thread_id);

            log::debug!(
                "sys_execv: Successfully replaced process address space, entry={:#x}, rsp={:#x}",
                new_entry_point,
                new_rsp
            );

            // Modify the syscall frame to jump to the new program
            frame.rip = new_entry_point;
            frame.rsp = new_rsp;
            frame.rflags = 0x202;

            // Clear all registers for security
            frame.rax = 0;
            frame.rbx = 0;
            frame.rcx = 0;
            frame.rdx = 0;
            frame.rsi = 0;
            frame.rdi = 0;
            frame.rbp = 0;
            frame.r8 = 0;
            frame.r9 = 0;
            frame.r10 = 0;
            frame.r11 = 0;
            frame.r12 = 0;
            frame.r13 = 0;
            frame.r14 = 0;
            frame.r15 = 0;

            // Set up CR3 for the new process page table, off the commit receipt.
            log::debug!("sys_execv: installing root {:#x}", new_cr3);
            install_exec_root(new_cr3);

            // The roots exec superseded retire once no CPU can still walk
            // them, after this masked section (`retire_superseded_roots`).
            superseded_roots = superseded.and_then(|mut receipt| receipt.take_contents());

            log::debug!(
                "sys_execv: Frame updated - RIP={:#x}, RSP={:#x}",
                frame.rip,
                frame.rsp
            );

            closed = Some(room.take_closes());
            super::exec_point::Attempt::Committed(SyscallResult::Ok(0))
        });
        // The room the commit takes is made before the other threads are
        // ended; past that kill a refusal ends the process (DEV-98(2)).
        let result = super::exec_point::run(
            current_pid,
            |pid| crate::process::manager::ProcessManager::prepare_exec_room(pid, prepared),
            |pid, room| super::exec::kill_other_threads(pid, room),
            |pid| super::exec::wait_for_other_threads(pid),
            attempt,
            |pid| super::exec::end_exec_past_point_of_no_return(pid, reclaim_room.take()),
        );
        // Only a commit sets the superseded roots, so whatever `run` returns
        // they are retired or queued here.
        retire_superseded_roots(superseded_roots.take(), current_thread_id, reclaim_room.take());
        let result = match result {
            Ok(result) => result,
            Err(errno) => return SyscallResult::Err(errno),
        };
        // The old image's windows also end after a committed exec, outside PM.
        if matches!(result, SyscallResult::Ok(0)) {
            crate::window::exec_done_current();
        }
        // Exec, like exit, drops the old image's GPU handles outside the manager lock.
        if matches!(result, SyscallResult::Ok(0)) {
            crate::gpu::owner_ended(old_gpu_owner);
        }
        // The FD_CLOEXEC descriptors past the commit's close room, outside PM.
        if matches!(result, SyscallResult::Ok(0)) {
            super::exec::close_remaining_cloexec();
            super::futex::pi_thread_exec(current_thread_id);
        }
        drop(closed);
        result
    }

    #[cfg(not(feature = "testing"))]
    {
        // #721: production exec. Resolve the /bin/ prefix inline and load via the
        // production-safe, zero-feature ext2 reader — mirrors sys_spawn's already-landed
        // pattern (#713); load_elf_from_ext2 above stays #[cfg(feature = "testing")]-only,
        // so calling it here would leave this arm silently ENOSYS-shaped again (#721 spec
        // section 2.1, #713 anti-vacuity / precheck section 4.6). This read happens with
        // interrupts enabled, before any lock is taken — see this function's own
        // top-of-file comment; do not move it inside the masked section below (X2).
        let (elf_vec, (image_identity, exe)) =
            match super::exec::read_image(program_name, &mut arguments, |path| {
                request.load(path, |path| crate::boot::init_image::read_program_image(path))
                    .map(|(data, identity, exe)| (data, (identity, exe)))
            }) {
                Ok(data) => data,
                Err(errno) => return SyscallResult::Err(errno),
            };

        // #721 K12: reclaim scheduler-owned kernel stacks and deferred process resources
        // before exec runs, mirroring sys_spawn's identical ordering (#713 precheck C8).
        // exec maps its user stack as pages the new page table owns (#583), so it takes no
        // stack address range and leaves no stack frames behind. The PM lock is not held
        // across either reclaim call.
        crate::task::process_task::reclaim_deferred_process_resources();
        crate::task::scheduler::reclaim_terminated_threads();

        // Find current process (unmasked PM window, matches the testing arm above)
        // The new image's credentials are decided before its stack is built,
        // so the auxiliary vector reports them; the commit refuses if they change.
        let (current_pid, image_cred, old_gpu_owner) = {
            let manager_guard = crate::process::manager();
            if let Some(ref manager) = *manager_guard {
                if let Some((pid, row)) = manager.find_process_by_thread(current_thread_id) {
                    match manager.credentials_after_exec(pid, image_identity) {
                        Ok(cred) => (pid, cred, row.thread_group_id.unwrap_or(pid.as_u64())),
                        Err(errno) => return SyscallResult::Err(errno as u64),
                    }
                } else {
                    log::error!(
                        "sys_execv: Thread {} not found in any process",
                        current_thread_id
                    );
                    return SyscallResult::Err(3); // ESRCH
                }
            } else {
                log::error!("sys_execv: Process manager not available");
                return SyscallResult::Err(12); // ENOMEM
            }
        };

        log::debug!(
            "sys_execv: Replacing process {} (thread {}) with new program",
            current_pid.as_u64(),
            current_thread_id
        );

        let (argv_slices, envp_slices) = match arguments.slices() {
            Ok(slices) => slices,
            Err(errno) => return SyscallResult::Err(errno),
        };
        let process_name = match request.process_name(program_name, Some(&exe)) {
            Ok(name) => name,
            Err(errno) => return SyscallResult::Err(errno),
        };
        let prepared = match crate::process::manager::ProcessManager::prepare_exec_image(
            current_pid,
            elf_vec,
            Some(&process_name),
            Some(exe),
            program_name,
            &argv_slices,
            &envp_slices,
            image_identity,
            image_cred,
        ) {
            Ok(image) => image,
            Err(error) => return SyscallResult::Err(super::exec::manager_errno(error)),
        };
        // Room on the reclaim queue for the roots the commit supersedes, held
        // before the commit and before any peer is ended: after the commit a
        // queue that cannot grow would abandon them (E1-13).
        let reclaim_room = core::cell::Cell::new(match crate::task::process_task::reserve_process_reclaim() {
            Ok(room) => Some(room),
            Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
        });
        // `attempt` gives back `GroupRunning` while another thread of the
        // process still runs (`ProcessManager::exec_blocked_by_group`);
        // `exec_point::run` waits for that thread and tries again.
        // Mask only publication, scheduler commit, CR3 install and frame patch.
        // The replacement image and arguments were built above without PM held.
        let attempt = |current_pid: crate::process::ProcessId,
                       room: &mut crate::process::manager::ExecRoom| crate::arch_without_interrupts(|| {
            let mut manager_guard = crate::process::manager();
            let Some(manager) = manager_guard.as_mut() else {
                log::error!("sys_execv: Process manager not available");
                return super::exec_point::Attempt::Refused; // which ends the process
            };

            let (new_entry_point, new_rsp, commit, superseded) =
                match manager.exec_process_with_argv(current_pid, room) {
                    Ok(value) => value,
                    Err(e) if e == crate::process::manager::EXEC_GROUP_RUNNING => {
                        return super::exec_point::Attempt::GroupRunning;
                    }
                    Err(e) if e == crate::process::manager::EXEC_PAST_POINT_OF_NO_RETURN => {
                        return super::exec_point::Attempt::PastNoReturn;
                    }
                    Err(e) => {
                        log::error!("sys_execv: Failed to exec process: {}", e);
                        return super::exec_point::Attempt::Refused;
                    }
                };

            let new_cr3 = commit.new_page_table_root();

            // #721 K3/X1: read everything needed off the receipt above, then release PM
            // before taking the SCHEDULER lock inside commit.apply() — the process manager
            // must never be touched again after this drop (mirrors aarch64's
            // sys_exec_aarch64: drop(manager_guard) before commit.apply() and before the
            // CR3 install below).
            drop(manager_guard);

            // Reset the live state and its backing before publishing the new context.
            crate::arch_impl::x86_64::fpu::reset_current();
            commit.apply();
            crate::tls::install_exec_fs_base(current_thread_id);

            log::debug!(
                "sys_execv: Successfully replaced process address space, entry={:#x}, rsp={:#x}",
                new_entry_point,
                new_rsp
            );

            // Modify the syscall frame to jump to the new program
            frame.rip = new_entry_point;
            frame.rsp = new_rsp;
            frame.rflags = 0x202;

            // Clear all registers for security
            frame.rax = 0;
            frame.rbx = 0;
            frame.rcx = 0;
            frame.rdx = 0;
            frame.rsi = 0;
            frame.rdi = 0;
            frame.rbp = 0;
            frame.r8 = 0;
            frame.r9 = 0;
            frame.r10 = 0;
            frame.r11 = 0;
            frame.r12 = 0;
            frame.r13 = 0;
            frame.r14 = 0;
            frame.r15 = 0;

            // Set up CR3 for the new process page table, off the commit receipt (K3: never
            // read the process manager after drop).
            log::debug!("sys_execv: installing root {:#x}", new_cr3);
            install_exec_root(new_cr3);

            // The roots exec superseded retire once no CPU can still walk
            // them, after this masked section (`retire_superseded_roots`).
            superseded_roots = superseded.and_then(|mut receipt| receipt.take_contents());

            log::debug!(
                "sys_execv: Frame updated - RIP={:#x}, RSP={:#x}",
                frame.rip,
                frame.rsp
            );

            closed = Some(room.take_closes());
            super::exec_point::Attempt::Committed(SyscallResult::Ok(0))
        });
        // The room the commit takes is made before the other threads are
        // ended; past that kill a refusal ends the process (DEV-98(2)).
        let result = super::exec_point::run(
            current_pid,
            |pid| crate::process::manager::ProcessManager::prepare_exec_room(pid, prepared),
            |pid, room| super::exec::kill_other_threads(pid, room),
            |pid| super::exec::wait_for_other_threads(pid),
            attempt,
            |pid| super::exec::end_exec_past_point_of_no_return(pid, reclaim_room.take()),
        );
        // Only a commit sets the superseded roots, so whatever `run` returns
        // they are retired or queued here.
        retire_superseded_roots(superseded_roots.take(), current_thread_id, reclaim_room.take());
        let result = match result {
            Ok(result) => result,
            Err(errno) => return SyscallResult::Err(errno),
        };
        // The old image's windows also end after a committed exec, outside PM.
        if matches!(result, SyscallResult::Ok(0)) {
            crate::window::exec_done_current();
        }
        // Exec, like exit, drops the old image's GPU handles outside the manager lock.
        if matches!(result, SyscallResult::Ok(0)) {
            crate::gpu::owner_ended(old_gpu_owner);
        }
        // The FD_CLOEXEC descriptors past the commit's close room, outside PM.
        if matches!(result, SyscallResult::Ok(0)) {
            super::exec::close_remaining_cloexec();
            super::futex::pi_thread_exec(current_thread_id);
        }
        drop(closed);
        result
    }
}

/// sys_spawn - Create a new process directly from an ELF path (no fork).
///
/// x86_64 counterpart to aarch64's `sys_spawn_aarch64`
/// (`kernel/src/arch_impl/aarch64/syscall_entry.rs`). Avoids fork+exec
/// entirely: the child's address space, ELF image and argv/envp/auxv stack
/// are built directly by `ProcessManager::spawn_process`, and the child is
/// handed to the scheduler only after its main thread is confirmed to
/// exist (#713 precheck C2 — a process created but never scheduled is a
/// hard error, not a degraded success: init's `waitpid` loop has no exit arm
/// for a child that never runs).
///
/// arg1 = path_ptr (null-terminated C string to ELF binary path)
/// arg2 = argv_ptr (null-terminated array of string pointers, or NULL)
/// arg3 = envp_ptr (the child's environment, likewise)
///
/// Returns: child PID on success, or `SyscallResult::Err(errno)` with a
/// positive errno (the negative-`i64`-as-`u64` return convention belongs to
/// aarch64's raw-syscall encoding, not this arch's `SyscallResult`).
#[cfg(target_arch = "x86_64")]
pub fn sys_spawn(path_ptr: u64, argv_ptr: u64, envp_ptr: u64) -> SyscallResult {
    use super::errno::{EFAULT, ENOMEM, ESRCH};

    if path_ptr == 0 {
        return SyscallResult::Err(EFAULT as u64);
    }

    // Read the whole pathname, up to PATH_MAX, as sys_execv_with_frame does.
    let program_path = match super::userptr::copy_cstr_from_user(path_ptr) {
        Ok(path) => path,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let program_path = program_path.as_str();

    // execve(2)'s limit: a list over ARG_MAX is E2BIG.
    let arguments = match super::exec::Arguments::for_spawn(program_path, argv_ptr, envp_ptr) {
        Ok(arguments) => arguments,
        Err(errno) => return SyscallResult::Err(errno),
    };

    // Resolve the /bin/ prefix inline (mirrors sys_spawn_aarch64's own inline
    // resolution) and load via the production-safe, zero-feature ext2 reader.
    // Deliberately NOT load_elf_from_ext2 above: that helper is
    // #[cfg(feature = "testing")]-gated, and calling it here would make
    // sys_spawn silently ENOSYS-shaped in the zero-feature production build
    // while looking implemented (#713 anti-vacuity / precheck section 4.6).
    let mut resolved_path = alloc::string::String::new();
    let prefix = if program_path.contains('/') { "" } else { "/bin/" };
    if resolved_path.try_reserve_exact(prefix.len() + program_path.len()).is_err() {
        return SyscallResult::Err(ENOMEM as u64);
    }
    // Both inputs are UTF-8, and the buffer holds their combined length.
    unsafe {
        super::staging::append_bytes(resolved_path.as_mut_vec(), prefix.as_bytes());
        super::staging::append_bytes(resolved_path.as_mut_vec(), program_path.as_bytes());
    }

    let (elf_vec, exe) = match crate::boot::init_image::read_program(&resolved_path) {
        Ok(image) => image,
        Err(errno) => return SyscallResult::Err(errno as u64),
    };

    // Reclaim scheduler-owned kernel stacks and deferred process resources
    // BEFORE consuming another finite kernel-stack pool slot (#713 precheck
    // C8, mirrors sys_fork_with_parent_context's ordering and its own comment
    // above; the PM lock is not held across either call).
    crate::task::process_task::reclaim_deferred_process_resources();
    crate::task::scheduler::reclaim_terminated_threads();

    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return SyscallResult::Err(ESRCH as u64),
    };

    // Window 1: look up the caller's PID under the PM lock, then drop it — no
    // I/O and no scheduler call inside this lock (#713 precheck C6).
    let parent_pid = {
        let manager_guard = crate::process::manager();
        match *manager_guard {
            Some(ref manager) => match manager.find_process_by_thread(current_thread_id) {
                Some((pid, _)) => pid,
                None => return SyscallResult::Err(ESRCH as u64),
            },
            None => return SyscallResult::Err(ENOMEM as u64),
        }
    };

    let short_name = program_path
        .rsplit('/')
        .next()
        .unwrap_or(program_path)
        .trim_end_matches(".elf");
    let process_name = match super::exec::copy_string(short_name) {
        Ok(name) => name,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let (argv_slices, envp_slices) = match arguments.slices() {
        Ok(slices) => slices,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // Everything admitting the child's thread allocates, and its thread-index
    // slot, before any of the child is published (DEV-68(2)).
    let admission = match crate::task::scheduler::reserve_admission(
        crate::task::thread::ThreadPrivilege::User,
    ) {
        Ok(admission) => admission,
        Err(refused) => return SyscallResult::Err(refused.errno()),
    };
    // The child's exit's room on the reclaim queue, reserved before the child
    // is published and outside PROCESS_MANAGER, because the queue's lock is not
    // taken under it (E1-13c).
    let reclaim_room = match crate::task::process_task::reserve_process_reclaim() {
        Ok(room) => room,
        Err(_) => return SyscallResult::Err(ENOMEM as u64),
    };

    // Window 2: create the child under the PM lock. No arch_without_interrupts
    // / without_interrupts wrapper here — matches creation.rs's documented
    // reasoning (masking around process creation risks a MEMORY_INFO
    // lock-order deadlock against concurrent frame allocation) and
    // sys_spawn_aarch64's own comment that the PM lock alone is sufficient
    // synchronization (#713 precheck C5/C6).
    let child = {
        let mut manager_guard = crate::process::manager();
        match *manager_guard {
            Some(ref mut manager) => {
                manager.spawn_process(parent_pid, process_name, elf_vec, program_path.as_bytes(), &argv_slices, &envp_slices, Some(exe), reclaim_room)
                    .map(|(child, thread)| (super::clone::Made::new(child), thread))
            }
            None => Err("Process manager not available"),
        }
    };

    let (made, scheduler_thread) = match child {
        Ok(child) => child,
        Err("Process limit exceeded") => return SyscallResult::Err(super::errno::EAGAIN as u64),
        Err("Parent process not found") => return SyscallResult::Err(ESRCH as u64),
        Err(error) => return SyscallResult::Err(super::exec::manager_errno(error)),
    };

    // Window 3: publish the child's main thread to the scheduler, into the
    // room `admission` reserved. `spawn_process` made the scheduler's copy
    // before it published the row, so this step cannot fail. Outside the PM
    // windows, matching #713 precheck C6 and creation.rs's own "spawn()
    // internally uses without_interrupts" note.
    crate::task::scheduler::spawn_admitted(scheduler_thread, admission);

    super::clone::Made::result(Ok(made))
}

/// sys_exit_group - end every thread of the calling process with `exit_code`
/// (#1033). The other threads of the group are killed first, each with the
/// group's status, then the calling thread exits.
pub fn sys_exit_group(exit_code: i32) -> SyscallResult {
    let exit_code = exit_code & 0xff;
    end_thread_group_peers(exit_code);
    sys_exit(exit_code)
}

/// The calling thread's process is ending with `exit_code`: kill its other
/// threads with that status. Called with no process-manager lock held.
pub(crate) fn end_thread_group_peers(exit_code: i32) {
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    let pid = crate::process::with_process_manager(|manager| {
        manager
            .find_process_by_thread(thread_id)
            .map(|(pid, _)| pid)
    })
    .flatten();
    if let Some(pid) = pid {
        crate::signal::delivery::terminate_thread_group_peers(pid, exit_code);
    }
}

/// sys_set_tid_address - Store TID address for thread exit notification
///
/// Records `tidptr` as the calling thread's clear_child_tid word, which the
/// exit path zeroes and wakes, exactly as CLONE_CHILD_CLEARTID does; 0 stops
/// the notification. Returns the caller's thread ID.
pub fn sys_set_tid_address(tidptr: u64) -> SyscallResult {
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Ok(0);
    };
    crate::process::with_process_manager(|manager| {
        if let Some((_, process)) = manager.find_process_by_thread_mut(thread_id) {
            process.clear_child_tid = (tidptr != 0).then_some(tidptr);
        }
    });
    SyscallResult::Ok(crate::task::thread::current_number().unwrap_or(thread_id))
}

/// sys_dup2 - Duplicate a file descriptor to a specific number
///
/// dup2(old_fd, new_fd) creates a copy of old_fd using the file descriptor
/// number specified in new_fd. If new_fd was previously open, it is silently
/// closed before being reused.
///
/// Per POSIX: if old_fd == new_fd, dup2 just validates old_fd and returns it.
/// This avoids a race condition where the reference count would temporarily
/// go to zero.
///
/// Returns: new_fd on success, negative error code on failure
pub fn sys_dup2(old_fd: u64, new_fd: u64) -> SyscallResult {
    // The descriptors are 32-bit (`unsigned int`) in the syscall ABI; the
    // register's upper half is not part of the argument.
    dup_to(old_fd as u32, new_fd as u32, 0)
}

/// sys_dup3 - dup2 with flags
///
/// The new descriptor takes its close-on-exec and close-on-fork state from
/// flags. Equal descriptor numbers are invalid.
///
/// Returns: new_fd on success, negative error code on failure
pub fn sys_dup3(old_fd: u64, new_fd: u64, flags: u64) -> SyscallResult {
    use crate::ipc::fd::status_flags::{O_CLOEXEC, O_CLOFORK};

    // The ABI types are `unsigned int` descriptors and an `int` flags word.
    // Take the 32-bit values before any check, so an upper register half can
    // neither hide old_fd == new_fd nor count as an unknown flag.
    let (old_fd, new_fd, flags) = (old_fd as u32, new_fd as u32, flags as u32);
    if flags & !(O_CLOEXEC | O_CLOFORK) != 0 || old_fd == new_fd {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    dup_to(old_fd, new_fd, crate::ipc::fd_flags::from_open_flags(flags))
}

/// Shared body of dup2 and dup3: duplicate old_fd onto new_fd, closing what
/// new_fd held and assigning the new entry's descriptor flags.
fn dup_to(old_fd: u32, new_fd: u32, descriptor_flags: u32) -> SyscallResult {
    log::debug!(
        "sys_dup2: old_fd={}, new_fd={}, descriptor_flags={}",
        old_fd,
        new_fd,
        descriptor_flags
    );

    // Get current thread to find process
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_dup2: No current thread");
            return SyscallResult::Err(9); // EBADF
        }
    };

    // Get mutable access to process manager
    let mut manager_guard = crate::process::manager();
    let process = match &mut *manager_guard {
        Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
            Some((_pid, p)) => p,
            None => {
                log::error!("sys_dup2: Thread {} not in any process", thread_id);
                return SyscallResult::Err(9); // EBADF
            }
        },
        None => {
            log::error!("sys_dup2: No process manager");
            return SyscallResult::Err(9); // EBADF
        }
    };

    // Call the fd_table's dup2 implementation
    let close_pid = crate::ipc::object::close_owner(process.id, process.thread_group_id);
    let duplicated = process
        .fd_table
        .dup2(old_fd as i32, new_fd as i32, descriptor_flags);
    let lock_owner = process.lock_owner.id();
    drop(manager_guard);
    match duplicated {
        Ok((fd, overwritten)) => {
            if let Some(entry) = overwritten {
                if let crate::ipc::FdKind::Ipc(object) = &entry.kind {
                    object.on_close(close_pid);
                }
                // dup2 closes new_fd first, and that close drops record locks.
                crate::fs::locks::release_closed(lock_owner, &entry.kind);
                crate::task::process_task::close_extracted_fd(entry);
            }
            log::debug!("sys_dup2: Successfully duplicated fd {} to {}", old_fd, fd);
            SyscallResult::Ok(fd as u64)
        }
        Err(e) => {
            log::debug!("sys_dup2: Failed with error {}", e);
            SyscallResult::Err(e as u64)
        }
    }
}

/// sys_dup - Duplicate a file descriptor
///
/// dup(old_fd) creates a copy of old_fd using the lowest-numbered unused
/// file descriptor.
///
/// Returns: new fd on success, negative error code on failure
pub fn sys_dup(old_fd: u64) -> SyscallResult {
    log::debug!("sys_dup: old_fd={}", old_fd);

    // Get current thread to find process
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_dup: No current thread");
            return SyscallResult::Err(9); // EBADF
        }
    };

    // Get mutable access to process manager
    let mut manager_guard = crate::process::manager();
    let process = match &mut *manager_guard {
        Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
            Some((_pid, p)) => p,
            None => {
                log::error!("sys_dup: Thread {} not in any process", thread_id);
                return SyscallResult::Err(9); // EBADF
            }
        },
        None => {
            log::error!("sys_dup: No process manager");
            return SyscallResult::Err(9); // EBADF
        }
    };

    // Call the fd_table's dup implementation
    match process.fd_table.dup(old_fd as i32) {
        Ok(fd) => {
            log::debug!("sys_dup: Successfully duplicated fd {} to {}", old_fd, fd);
            SyscallResult::Ok(fd as u64)
        }
        Err(e) => {
            log::debug!("sys_dup: Failed with error {}", e);
            SyscallResult::Err(e as u64)
        }
    }
}

/// fcntl(2) F_GETPIPE_SZ, and F_SETPIPE_SZ with the call's unsigned int
/// `requested`: the capacity is the result. A capacity above pipe-max-size
/// needs privilege (EPERM), as growth past the user's limits does (pipe(7)); one
/// that cannot be described is EINVAL, one that cannot be allocated ENOMEM, and
/// one below the queued bytes EBUSY.
fn fcntl_pipe_size(
    pipe: &alloc::sync::Arc<spin::Mutex<crate::ipc::pipe::PipeBuffer>>,
    set: bool,
    requested: u32,
) -> SyscallResult {
    use super::errno::{EINVAL, ENOMEM};
    use crate::ipc::pipe::{capacity_for, CapacityRefused};
    if !set {
        return SyscallResult::Ok(pipe.lock().capacity() as u64);
    }
    let capacity = match capacity_for(requested, false) {
        Ok(capacity) => capacity,
        Err(CapacityRefused::TooLarge) => return SyscallResult::Err(EINVAL as u64),
        Err(CapacityRefused::OverLimit) => {
            if let Err(errno) = crate::process::privilege::require(crate::process::privilege::Operation::PipeSize) {
                return SyscallResult::Err(errno);
            }
            match capacity_for(requested, true) {
                Ok(capacity) => capacity,
                Err(_) => return SyscallResult::Err(EINVAL as u64),
            }
        }
    };
    let user = match super::pipe::current_pipe_user() {
        Ok(user) => user,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // The new ring is allocated and zeroed before the pipe's lock is taken,
    // and the ring it replaces is freed after the lock is released.
    let Some(storage) = crate::ipc::pipe::PipeBuffer::try_zeroed_ring(capacity) else {
        return SyscallResult::Err(ENOMEM as u64);
    };
    let (set, unused) = pipe.lock().set_capacity(storage, user);
    drop(unused);
    match set {
        Ok(()) => SyscallResult::Ok(capacity as u64),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

/// F_SETOWN, F_GETOWN, and their _EX forms (POSIX fcntl), which are for sockets:
/// EINVAL for another descriptor, since nothing else here signals an owner. A
/// process group below 4096 that F_GETOWN returns reads as an error number to
/// the C library, so libraries ask with F_GETOWN_EX.
fn fcntl_owner(fd: i32, cmd: i32, arg: u64) -> Result<u64, u64> {
    use crate::ipc::fd::fcntl_cmd::*;
    use crate::socket::owner::{self, Target};
    use super::errno::{EINVAL, ENOTSOCK};

    let errno = |errno: i32| if errno == ENOTSOCK { EINVAL as u64 } else { errno as u64 };
    let (socket, _) = crate::socket::object::socket_from_fd(fd).map_err(errno)?;
    let own = crate::task::thread::current_pid_ns();
    match cmd {
        F_GETOWN => return Ok(i64::from(Target::to_int(socket.common.owner(), &own)) as u64),
        F_GETOWN_EX => {
            let owner = Target::to_ex(socket.common.owner(), &own);
            super::userptr::copy_to_user(arg as *mut [i32; 2], &owner)?;
        }
        F_SETOWN => owner::set(&socket, Target::from_int(arg as i32, &own).map_err(errno)?).map_err(errno)?,
        _ => {
            let owner = super::userptr::copy_from_user(arg as *const [i32; 2])?;
            owner::set(&socket, Target::from_ex(owner, &own).map_err(errno)?).map_err(errno)?;
        }
    }
    Ok(0)
}

/// fcntl - file control operations
///
/// Performs various operations on file descriptors:
/// - F_DUPFD: Duplicate fd to lowest available >= arg
/// - F_DUPFD_CLOEXEC: Same as F_DUPFD but sets FD_CLOEXEC
/// - F_GETFD: Get fd flags (FD_CLOEXEC)
/// - F_SETFD: Set fd flags
/// - F_GETFL: Get file status flags (O_NONBLOCK, etc.)
/// - F_SETFL: Set file status flags
/// - F_GETLK, F_SETLK, F_SETLKW: POSIX advisory record locks
/// - F_SETOWN, F_GETOWN, F_SETOWN_EX, F_GETOWN_EX: who a socket's SIGURG and SIGIO go to
pub fn sys_fcntl(fd: u64, cmd: u64, arg: u64) -> SyscallResult {
    use crate::ipc::fd::fcntl_cmd::*;

    let fd = fd as i32;
    let cmd = cmd as i32;
    // The record-lock commands take a `struct flock *` and the _EX ones a
    // `struct f_owner_ex *`, so they see the whole argument; every other command
    // takes an int.
    let flock_ptr = arg;
    let arg = arg as i32;

    log::debug!("sys_fcntl: fd={}, cmd={}, arg={}", fd, cmd, arg);

    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_fcntl: No current thread!");
            return SyscallResult::Err(9); // EBADF
        }
    };

    if matches!(cmd, F_GETLK | F_SETLK | F_SETLKW) {
        return fcntl_record_lock(thread_id, fd, cmd, flock_ptr);
    }
    if matches!(cmd, F_SETOWN | F_GETOWN | F_SETOWN_EX | F_GETOWN_EX) {
        return match fcntl_owner(fd, cmd, flock_ptr) {
            Ok(value) => SyscallResult::Ok(value),
            Err(errno) => SyscallResult::Err(errno),
        };
    }

    // #796: this used to be `try_manager()` with an `EAGAIN` arm, which made a
    // momentarily contended process-manager lock look to userspace like an fcntl
    // error. POSIX permits `[EAGAIN]` from `fcntl()` only in the `F_SETLK`
    // record-locking arm, which returns above, so no command reachable through
    // the dispatch below has a legal `EAGAIN`; the observed
    // failure was `fcntl(F_SETFD)` reporting it before `set_fd_flags` -- whose
    // only error is `EBADF` -- was ever reached.
    //
    // Blocking here is the discipline this file already follows: `sys_dup` and
    // `sys_dup2` directly above take `crate::process::manager()` for the same
    // `process.fd_table` mutation from the same context. The safety argument,
    // re-derived at these bytes rather than cited:
    //
    //   * This function is reachable only from the syscall dispatcher, i.e. from
    //     a trap taken at EL0/ring 3. That is the same context class in which
    //     `arch_impl/aarch64/exception.rs:2331` takes the blocking `manager()`
    //     for a CoW abort, with the same justification: a CPU that was running
    //     userspace when it trapped cannot already own PROCESS_MANAGER.
    //   * An asynchronous bottom half CAN block on this lock, so the guard is
    //     not "no asynchronous waiter for PM exists": `net/udp.rs`'s
    //     `handle_udp` takes the blocking `with_process_manager()`, and
    //     it is reached from `net/mod.rs`'s `receive_deferred`, which
    //     `task::deferred_work::run_deferred()` runs at IRQ exit on both architectures
    //     (`arch_impl/aarch64/exception.rs`'s `handle_irq`, `per_cpu.rs`'s
    //     `device_irq_end`). What makes waiting here safe is narrower: no bottom half
    //     can run on THIS CPU while this frame awaits or owns the lock.
    //     - aarch64: `manager()` executes `msr daifset, #0xf` before it takes
    //       the mutex and restores DAIF only in `Drop` (`process/mod.rs`), so no
    //       IRQ -- hence no softirq -- is taken across the wait or the hold.
    //     - x86_64: `manager()` masks no interrupt state, but `rust_syscall_handler`
    //       brackets the whole syscall in `preemption_hold`/`preemption_release`
    //       (`syscall/handler.rs`), and `per_cpu::device_irq_end()` runs
    //       `run_deferred()` only when `context_count() == 0`.
    //     A peer CPU's softirq that blocks on PM waits this window out; the wait
    //     is one-directional, so it cannot close a cycle: 0 of the 2 operations
    //     inside this window (the process lookup and the `fd_table` mutation)
    //     waits on the network stack.
    //     claim-lint:ok: the window's 2 operations are the
    //     `find_process_by_thread_mut` lookup and the `match cmd` arms directly
    //     below this comment; neither reaches the network stack.
    //   * A holder is not preempted away from under the waiter, but the two
    //     architectures reach that by different mechanisms -- they are not the
    //     same refusal. aarch64's `manager()` masks DAIF for the guard's
    //     lifetime, so its holder cannot be preempted at all. x86's timer
    //     dispatch instead refuses to switch when it cannot get PM, "leaving the
    //     lock-holding context -- the only one that can release it -- running"
    //     (`interrupts/context_switch.rs`); that comment's "both entry paths"
    //     are the two x86 dispatch entry paths, not an x86/aarch64 pair. The
    //     aarch64 dispatch's `TtbrResult::PmLockBusy` arm does something else:
    //     it redirects this CPU to idle and requeues the INCOMING thread, which
    //     leaves no lock-holding context running. The DAIF argument covers
    //     `manager()` holders only; a `try_manager()` holder masks no interrupt
    //     state and is outside it -- filed as #812, not repaired here.
    //     claim-lint:ok: #812 carries the reachability chain and its citations.
    //   * The window is not free, and the cost is named rather than left
    //     implicit. On aarch64 it is DAIF-masked across both the wait and the
    //     critical section below, including this function's per-arm
    //     `log::debug!` calls, which do reach COM2 (this build sets no
    //     `release_max_level_*` feature and `logger.rs:977-978` admits each of
    //     the 5 levels below `Trace`). The wait's worst case is the longest PM hold in the
    //     tree -- `ProcessManager::exec_process_with_argv` holds PM across
    //     `load_elf_into_page_table` -- not a short one. `sys_dup`/`sys_dup2`
    //     directly above already pay exactly this cost, so it is not new here.
    //     claim-lint:ok: 2 of 2 precedents are `handlers.rs:3774` and `:3821`;
    //     the cost is itemised in the #796 doc's STEP 2 point 6.
    //   * The window opened here takes no scheduler lock and publishes no
    //     thread, so it cannot trip the PM->SCHEDULER order marker
    //     (`SCHED_AFTER_PM_VIOLATIONS`).
    //
    // Census and per-site reasoning:
    // planning/green-program/syscalls/796-FCNTL-EAGAIN-2026-09-05.md
    let mut manager_guard = crate::process::manager();

    let process = match manager_guard
        .as_mut()
        .and_then(|m| m.find_process_by_thread_mut(thread_id))
        .map(|(_, p)| p)
    {
        Some(p) => p,
        None => {
            log::error!("sys_fcntl: Failed to find process for thread {}", thread_id);
            return SyscallResult::Err(9); // EBADF
        }
    };

    if matches!(cmd, F_GETPIPE_SZ | F_SETPIPE_SZ) {
        use crate::ipc::FdKind;
        // fcntl(2): these act on "the pipe referred to by fd"; a FIFO is one.
        // Another descriptor is EBADF, as a Linux reference answers.
        let pipe = match process.fd_table.get(fd).map(|entry| &entry.kind) {
            Some(FdKind::PipeRead(pipe) | FdKind::PipeWrite(pipe))
            | Some(FdKind::FifoRead(_, pipe, _) | FdKind::FifoWrite(_, pipe, _))
            | Some(FdKind::FifoReadWrite(_, pipe, _)) => pipe.clone(),
            _ => return SyscallResult::Err(super::errno::EBADF as u64),
        };
        drop(manager_guard);
        return fcntl_pipe_size(&pipe, cmd == F_SETPIPE_SZ, flock_ptr as u32);
    }

    if matches!(cmd, F_ADD_SEALS | F_GET_SEALS) {
        let (object, writable) = match process.fd_table.get(fd) {
            Some(entry) if entry.status_flags() & crate::ipc::fd_flags::O_PATH != 0 => return SyscallResult::Err(9),
            Some(entry) => match &entry.kind {
                crate::ipc::FdKind::Ipc(object) => (Some(object.clone()), entry.writable()),
                _ => (None, entry.writable()),
            },
            None => return SyscallResult::Err(9),
        };
        drop(manager_guard);
        return fcntl_seals(object.as_deref(), (cmd == F_ADD_SEALS).then_some(flock_ptr as u32), writable);
    }

    if cmd == F_SETFL {
        let entry = match process.fd_table.get(fd) {
            Some(entry) if entry.status_flags() & crate::ipc::fd_flags::O_PATH != 0 => return SyscallResult::Err(9),
            Some(entry) => match entry.try_snapshot() {
                Ok(snapshot) => snapshot,
                Err(error) => return SyscallResult::Err(error as u64),
            },
            None => return SyscallResult::Err(9),
        };
        drop(manager_guard);
        // fcntl(2): EPERM clearing O_APPEND on an append-only file (ioctl_iflags(2)).
        use crate::ipc::fd::status_flags::O_APPEND;
        if let crate::ipc::fd::FdKind::RegularFile(file) = &entry.kind {
            if entry.status_flags() & O_APPEND != 0 && arg as u32 & O_APPEND == 0 {
                match file.open.fs.getattr(file.inode_num) {
                    Ok(attrs) if attrs.flags & crate::fs::attrs::inode_flags::APPEND != 0 => {
                        return SyscallResult::Err(super::errno::EPERM as u64);
                    }
                    Ok(_) => {}
                    Err(error) => return SyscallResult::Err(error.into()),
                }
            }
        }
        // fcntl(2), O_DIRECT: only what can be read and written past the cache
        // takes it. A pipe here has no packets, and goes on without it.
        use crate::ipc::fd::status_flags::O_DIRECT;
        let mut flags = arg as u32;
        if flags & O_DIRECT != 0 {
            match &entry.kind {
                crate::ipc::fd::FdKind::RegularFile(_) => {}
                crate::ipc::fd::FdKind::Ipc(file) if file.as_any().is::<crate::fs::devfs::disk_file::DiskFile>() => {}
                crate::ipc::fd::FdKind::PipeRead(_) | crate::ipc::fd::FdKind::PipeWrite(_)
                | crate::ipc::fd::FdKind::FifoRead(..) | crate::ipc::fd::FdKind::FifoWrite(..)
                | crate::ipc::fd::FdKind::FifoReadWrite(..) => flags &= !O_DIRECT,
                _ => return SyscallResult::Err(super::errno::EINVAL as u64),
            }
        }
        entry.set_async(arg as u32 & crate::ipc::fd::status_flags::O_ASYNC != 0);
        let mut update = || entry.set_status_flags(flags);
        if let crate::ipc::fd::FdKind::Ipc(file) = &entry.kind {
            file.update_status_flags(&mut update);
        } else {
            update();
        }
        return SyscallResult::Ok(0);
    }

    match cmd {
        F_DUPFD => match process.fd_table.dup_at_least(fd, arg, false) {
            Ok(new_fd) => {
                log::debug!("sys_fcntl F_DUPFD: {} -> {}", fd, new_fd);
                SyscallResult::Ok(new_fd as u64)
            }
            Err(e) => SyscallResult::Err(e as u64),
        },
        F_DUPFD_CLOEXEC => match process.fd_table.dup_at_least(fd, arg, true) {
            Ok(new_fd) => {
                log::debug!("sys_fcntl F_DUPFD_CLOEXEC: {} -> {}", fd, new_fd);
                SyscallResult::Ok(new_fd as u64)
            }
            Err(e) => SyscallResult::Err(e as u64),
        },
        F_GETFD => match process.fd_table.get_fd_flags(fd) {
            Ok(flags) => {
                log::debug!("sys_fcntl F_GETFD: fd={} flags={}", fd, flags);
                SyscallResult::Ok(flags as u64)
            }
            Err(e) => SyscallResult::Err(e as u64),
        },
        F_SETFD => match process.fd_table.set_fd_flags(fd, arg as u32) {
            Ok(()) => {
                log::debug!("sys_fcntl F_SETFD: fd={} flags={}", fd, arg);
                SyscallResult::Ok(0)
            }
            Err(e) => SyscallResult::Err(e as u64),
        },
        F_GETFL => match process.fd_table.get_status_flags(fd) {
            Ok(flags) => {
                log::debug!("sys_fcntl F_GETFL: fd={} flags={:#x}", fd, flags);
                SyscallResult::Ok(flags as u64)
            }
            Err(e) => SyscallResult::Err(e as u64),
        },
        _ => {
            log::warn!("sys_fcntl: Unknown command {}", cmd);
            SyscallResult::Err(22) // EINVAL
        }
    }
}

/// fcntl `F_ADD_SEALS` and `F_GET_SEALS`: EPERM to add one through a descriptor
/// that does not write, whatever it holds, and EINVAL on what has no seals.
fn fcntl_seals(object: Option<&dyn crate::ipc::object::IpcFile>, add: Option<u32>, writable: bool) -> SyscallResult {
    if add.is_some() && !writable {
        return SyscallResult::Err(super::errno::EPERM as u64);
    }
    let file = object.and_then(|object| object.as_any().downcast_ref::<crate::ipc::shmem::ShmFile>());
    let result = match (file, add) {
        (Some(file), Some(seals)) => file.add_seals(seals).map(|()| 0),
        (Some(file), None) => Ok(file.object().seals().into()),
        (None, _) => Err(super::errno::EINVAL as u64),
    };
    match result {
        Ok(seals) => SyscallResult::Ok(seals),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// `struct flock`, identical on x86_64 and aarch64.
#[repr(C)]
#[derive(Clone, Copy)]
struct Flock {
    l_type: i16,
    l_whence: i16,
    l_start: i64,
    l_len: i64,
    l_pid: i32,
}

/// fcntl `F_GETLK`, `F_SETLK` and `F_SETLKW` on a regular file.
///
/// The descriptor's file, lock owner (the thread group's) and access mode are
/// read under PM; the lock table is used only after PM is released, because
/// `F_SETLKW` sleeps. The `struct flock` is copied through the fault-tolerant
/// user-copy routine, so a bad pointer is EFAULT.
fn fcntl_record_lock(thread_id: u64, fd: i32, cmd: i32, flock_ptr: u64) -> SyscallResult {
    use super::errno::{EBADF, EINVAL, EOVERFLOW};
    use super::fs::{O_RDONLY, O_WRONLY, SEEK_CUR, SEEK_END, SEEK_SET};
    use super::userptr::{copy_from_user, copy_to_user};
    use crate::fs::locks::{self, FileKey, LockKind, F_RDLCK, F_UNLCK, F_WRLCK, OFFSET_MAX};
    use crate::ipc::fd::fcntl_cmd::{F_GETLK, F_SETLKW};
    use crate::ipc::FdKind;

    let (owner, key, access, file) = {
        let manager_guard = crate::process::manager();
        let Some((_pid, process)) = manager_guard
            .as_ref()
            .and_then(|m| m.find_process_by_thread(thread_id))
        else {
            return SyscallResult::Err(EBADF as u64);
        };
        let Some(entry) = process.fd_table.get_io(fd) else {
            return SyscallResult::Err(EBADF as u64);
        };
        match &entry.kind {
            FdKind::RegularFile(file) => (
                process.lock_owner.id(),
                FileKey {
                    mount_id: file.mount_id,
                    inode: file.inode_num,
                },
                entry.status_flags() & crate::ipc::fd::status_flags::O_ACCMODE,
                file.clone(),
            ),
            // A descriptor for anything but a regular file does not support locking.
            _ => return SyscallResult::Err(EINVAL as u64),
        }
    };

    let user = flock_ptr as *mut Flock;
    let mut flock = match copy_from_user(user as *const Flock) {
        Ok(flock) => flock,
        Err(e) => return SyscallResult::Err(e),
    };

    let kind = match flock.l_type {
        F_RDLCK => Some(LockKind::Read),
        F_WRLCK => Some(LockKind::Write),
        F_UNLCK if cmd != F_GETLK => None,
        _ => return SyscallResult::Err(EINVAL as u64),
    };

    let base = match flock.l_whence as i32 {
        SEEK_SET => 0,
        SEEK_CUR => {
            let position = match file.position.enter() {
                Ok(position) => *position,
                Err(error) => return SyscallResult::Err(error),
            };
            match i64::try_from(position) {
                Ok(position) => position,
                Err(_) => return SyscallResult::Err(EOVERFLOW as u64),
            }
        }
        SEEK_END => match file.open.fs.getattr(file.inode_num) {
            Ok(attrs) => attrs.size as i64,
            Err(error) => return SyscallResult::Err(error.into()),
        },
        _ => return SyscallResult::Err(EINVAL as u64),
    };
    drop(file);
    let range = match flock_range(base, flock.l_start, flock.l_len) {
        Ok(range) => range,
        Err(e) => return SyscallResult::Err(e as u64),
    };

    if cmd == F_GETLK {
        let kind = kind.expect("F_GETLK rejected F_UNLCK above");
        match locks::get(key, owner, kind, range) {
            Some(conflict) => {
                flock.l_type = conflict.kind.l_type();
                flock.l_whence = SEEK_SET as i16;
                flock.l_start = conflict.range.start;
                flock.l_len = if conflict.range.end == OFFSET_MAX {
                    0
                } else {
                    conflict.range.end - conflict.range.start + 1
                };
                flock.l_pid = crate::task::thread::current_pid_ns().number(crate::process::ProcessId::new(conflict.owner)) as i32;
            }
            None => flock.l_type = F_UNLCK,
        }
        return match copy_to_user(user, &flock) {
            Ok(()) => SyscallResult::Ok(0),
            Err(e) => SyscallResult::Err(e),
        };
    }

    // A read lock needs a descriptor open for reading, a write lock one open
    // for writing.
    let permitted = match kind {
        Some(LockKind::Read) => access != O_WRONLY,
        Some(LockKind::Write) => access != O_RDONLY,
        None => true,
    };
    if !permitted {
        return SyscallResult::Err(EBADF as u64);
    }

    match locks::set(key, owner, kind, range, cmd == F_SETLKW) {
        Ok(()) => SyscallResult::Ok(0),
        Err(e) => SyscallResult::Err(e as u64),
    }
}

/// The inclusive byte range a `struct flock` names, from the offset its
/// `l_whence` selects. `l_len` of 0 runs to the largest offset; a negative
/// `l_len` names the bytes before `l_start`.
fn flock_range(base: i64, l_start: i64, l_len: i64) -> Result<crate::fs::locks::Range, i32> {
    use super::errno::{EINVAL, EOVERFLOW};
    use crate::fs::locks::{Range, OFFSET_MAX};

    let start = base.checked_add(l_start).ok_or(EOVERFLOW)?;
    if start < 0 {
        return Err(EINVAL);
    }
    if l_len > 0 {
        let end = start.checked_add(l_len - 1).ok_or(EOVERFLOW)?;
        Ok(Range { start, end })
    } else if l_len == 0 {
        Ok(Range {
            start,
            end: OFFSET_MAX,
        })
    } else {
        match start.checked_add(l_len) {
            Some(first) if first >= 0 => Ok(Range {
                start: first,
                end: start - 1,
            }),
            _ => Err(EINVAL),
        }
    }
}

/// sys_poll - Poll file descriptors for I/O readiness
///
/// This implements the poll() syscall which monitors multiple file descriptors
/// for I/O readiness.
///
/// Arguments:
/// - fds_ptr: Pointer to array of pollfd structures
/// - nfds: Number of file descriptors to poll
/// - timeout: Timeout in milliseconds (-1 = infinite, 0 = non-blocking)
///
/// Returns:
/// - On success: Number of fds with non-zero revents
/// - On timeout: 0
/// - On error: negative errno
///
pub fn sys_poll(fds_ptr: u64, nfds: u64, timeout: i32) -> SyscallResult {
    super::multiplex::poll(fds_ptr, nfds, timeout)
}

/// A blocking `poll()` shorter than this does not get the informational timeout
/// line. A program that looks at a connected TCP fd again and again, 100 ms
/// at a time, as Breenix's first SSH client and server did, times out on
/// most calls by design, so a line each would be noise. 101 would exclude
/// that too: what 120 is, is the
/// LARGEST bound that still ADMITS `poll_tcp_oracle`'s stage 1, which asks for
/// exactly 120 ms.
///
/// That is the property this constant needs. `poll_tcp_oracle`'s stage 1 asks
/// for exactly 120 ms and stage 4 for 150 ms, and both are built to time out,
/// so a boot that runs the oracle emits this line twice. That is the point: a reporting
/// path that runs only on the rare failure is a path whose death goes unnoticed
/// until the failure arrives and the path stays silent.
const POLL_TIMEOUT_REPORT_MS: i32 = 120;
/// The ordinary timeouts still to be reported. Init's poll oracle has two at
/// boot, which show that the path works; a program that polls all day would
/// fill the log with the rest.
static POLL_TIMEOUT_REPORTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(2);

/// Report what the kernel knows at the instant a blocking `poll()` gives up.
///
/// #693 is a `poll()` on a connected TCP fd that returned `ready=0`,
/// `revents=0x0000` after its full 5 s timeout while a peer process wrote and
/// exited. Two explanations fit that description -- the kernel lost a readiness
/// publication, or the peer had not published one yet -- and no line the boot
/// emitted separated them, so the issue stalled. The separating fact is the
/// publication instant of the polled connection, which lives in the kernel and
/// was simply not stated.
///
/// Both lines go to the console via `serial_println!`, not through `log::`, and
/// that is load-bearing rather than a style choice: on aarch64 the `log::` sink
/// is a second UART, and the aarch64 gate scripts boot QEMU with a single
/// `-serial file:` (3 of 3 checked: the service-sequence, strict and
/// prod-profile gates), so a marker emitted with `log::error!` is invisible to
/// the gates that are supposed to fail on it. The #584 futex oracle marker in
/// `syscall/futex_oracle.rs` is emitted the same way for the same reason.
///
/// Two lines come out of here, and they mean different things:
///
/// * `[POLL_TCP_READY_LOST]` -- bytes were published into this connection's
///   receive buffer strictly inside this poll's own window, they are STILL in
///   that buffer now, and this poll is nevertheless returning without `POLLIN`
///   for the fd. The last in-loop scan ran at the deadline and reads the buffer
///   live through the same connection lock, so it had to have seen those bytes.
///   That is a contradiction in kernel state, it is the genuine lost wake, and
///   gates fail on it. The "still in the buffer" clause is what keeps it sound:
///   without it, a publication consumed by another thread on the same fd before
///   the deadline would be reported as a loss. The strict `< deadline_ns` is the
///   other half: bytes that land in the microseconds between the last scan and
///   this report arrived after the poll's deadline, and reporting them would
///   make an on-time timeout look like a defect.
/// * `[POLL_TCP_TIMEOUT]` -- the ordinary case, emitted only for the first two
///   polls of a boot that asked for at least `POLL_TIMEOUT_REPORT_MS`. It carries the publication
///   instant relative to entry, so "the peer had not published yet" is legible
///   directly rather than being reconstructed afterwards from two userspace
///   stamps and the interleaving of console prints, which is what the #693
///   investigation had to do.
pub(super) fn poll_report_timeout(
    pollfds: &[crate::ipc::poll::PollFd],
    snapshots: &[Option<crate::ipc::fd::FileDescriptor>],
    entry_ns: u64,
    deadline_ns: u64,
    timeout_ms: i32,
) {
    use crate::ipc::poll::events;
    use core::sync::atomic::Ordering;

    let mut reported_ordinary = false;
    for (i, pollfd) in pollfds.iter().enumerate() {
        if pollfd.fd < 0 || (pollfd.events & events::POLLIN) == 0 {
            continue;
        }
        let fd_entry = match snapshots.get(i).and_then(|s| s.as_ref()) {
            Some(entry) => entry,
            None => continue,
        };
        let (publish_ns, rx_len) = match crate::ipc::poll::tcp_rx_publication(fd_entry) {
            Some(state) => state,
            None => continue,
        };

        let published_in_window = publish_ns > entry_ns && publish_ns < deadline_ns;
        if published_in_window && rx_len > 0 && (pollfd.revents & events::POLLIN) == 0 {
            crate::serial_println!(
                "[POLL_TCP_READY_LOST] fd={} timeout_ms={} publish_after_entry_us={} before_deadline_us={} rx_len={} revents={:#06x}",
                pollfd.fd,
                timeout_ms,
                (publish_ns - entry_ns) / 1_000,
                (deadline_ns - publish_ns) / 1_000,
                rx_len,
                pollfd.revents
            );
            continue;
        }

        if timeout_ms >= POLL_TIMEOUT_REPORT_MS && !reported_ordinary {
            reported_ordinary = true;
            let left = |left: u32| left.checked_sub(1);
            if POLL_TIMEOUT_REPORTS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, left).is_err() {
                continue;
            }
            if published_in_window {
                crate::serial_println!(
                    "[POLL_TCP_TIMEOUT] fd={} timeout_ms={} publish=in_window publish_after_entry_us={} rx_len={} revents={:#06x}",
                    pollfd.fd,
                    timeout_ms,
                    (publish_ns - entry_ns) / 1_000,
                    rx_len,
                    pollfd.revents
                );
            } else {
                crate::serial_println!(
                    "[POLL_TCP_TIMEOUT] fd={} timeout_ms={} publish=none_in_window rx_len={} revents={:#06x}",
                    pollfd.fd,
                    timeout_ms,
                    rx_len,
                    pollfd.revents
                );
            }
        }
    }
}

/// Restore TTBR0 after blocking in poll. Same pattern as nanosleep/waitpid.
#[cfg(target_arch = "aarch64")]
pub(super) fn poll_ensure_address_space() {
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return,
    };
    let manager_guard = crate::process::manager();
    if let Some(ref manager) = *manager_guard {
        if let Some((_pid, process)) = manager.find_process_by_thread(thread_id) {
            // The table of the address space the thread runs on (E2.8).
            let ttbr0_value = process.cr3_value();
            if let Some(ttbr0_value) = ttbr0_value {
                crate::arch_impl::aarch64::ttbr0::restore_process_ttbr0(ttbr0_value);
            }
        }
    }
}

pub fn sys_ppoll(fds_ptr: u64, nfds: u64, timeout: u64, mask: u64, size: u64) -> SyscallResult {
    super::multiplex::ppoll(fds_ptr, nfds, timeout, mask, size)
}

pub fn sys_select(nfds: i32, read: u64, write: u64, except: u64, timeout: u64) -> SyscallResult {
    super::multiplex::select(nfds, read, write, except, timeout)
}

pub fn sys_pselect6(
    nfds: i32,
    read: u64,
    write: u64,
    except: u64,
    timeout: u64,
    mask: u64,
) -> SyscallResult {
    super::multiplex::pselect6(nfds, read, write, except, timeout, mask)
}

/// CowStats structure returned by sys_cow_stats
/// Matches the layout expected by userspace
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CowStatsResult {
    pub total_faults: u64,
    pub manager_path: u64,
    pub direct_path: u64,
    pub pages_copied: u64,
    pub sole_owner_opt: u64,
}

/// Take over the display from the kernel.
/// After this syscall, the calling process is responsible for rendering
/// to the framebuffer.
pub fn sys_take_over_display() -> SyscallResult {
    // The display goes with the caller's terminal, its controlling terminal
    // when that is a virtual terminal, else tty1; EBUSY while that terminal
    // is not in the foreground (`docs/console/contract.md` section 4.2).
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3);
    };
    let owner = {
        let guard = crate::process::manager();
        guard.as_ref().and_then(|manager| {
            let (pid, row) = manager.find_process_by_thread(tid)?;
            let group = manager.thread_group_of(pid).unwrap_or(pid.as_u64());
            let vt = match row.ctty {
                Some(crate::tty::ctty::TtyId::Vt(n)) => usize::from(n),
                _ => 1,
            };
            Some((group, vt))
        })
    };
    let Some((group, vt)) = owner else {
        return SyscallResult::Err(3);
    };
    // Display ownership grants cross-window access, including other
    // accounts' pixels and input. Apply the GPU core's rule, root or the
    // seat's owner (`fs::devfs::seat`), to the legacy framebuffer/VirGL path
    // as well, before any ownership or screen change.
    let Some(admission) = crate::fs::devfs::seat::admit_current() else {
        return SyscallResult::Err(super::errno::EPERM as u64);
    };
    // The boot splash gives way before the new owner's first frame (bounded).
    #[cfg(target_arch = "aarch64")]
    crate::console::await_splash();
    #[cfg(target_arch = "x86_64")]
    if crate::gk208::takeover_started() {
        return crate::gpu::take_display(vt);
    }
    if crate::gpu::display_active() {
        return crate::gpu::take_display(vt);
    }
    if let Err(errno) = crate::console::vt::take_display(group, vt) {
        return SyscallResult::Err(errno as u64);
    }
    // Quiesce the console before publishing authority to the new owner's
    // other threads, which can issue framebuffer syscalls concurrently.
    crate::console::take_display();
    // Quiesce the boot screen before publishing authority to either the
    // owner's other threads or the cursor presenter.
    #[cfg(target_arch = "aarch64")]
    let _ = crate::graphics::boot_screen::stop_drawing();
    {
        // Mark the calling process as the display owner. Ownership moves: a
        // previous owner's whole-screen mapping can no longer draw.
        use crate::syscall::memory_common::get_current_thread_id;
        if let Some(tid) = get_current_thread_id() {
            let mut mgr_guard = crate::process::manager();
            if let Some(ref mut mgr) = *mgr_guard {
                if let Some((pid, process)) = mgr.find_process_by_thread_mut(tid) {
                    process.has_display_ownership = true;
                    let group = process.thread_group_id.unwrap_or(pid.as_u64());
                    crate::syscall::display::DISPLAY_OWNER_GROUP
                        .store(group, core::sync::atomic::Ordering::Release);
                    crate::syscall::display::DISPLAY_OWNER_PID
                        .store(pid.as_u64(), core::sync::atomic::Ordering::Release);
                }
            }
        }
        #[cfg(target_arch = "aarch64")]
        crate::gpu::console::owner_took_display();
    }
    // Published: an assignment from here on takes the display back; one since
    // the admission raised the seat's generation, and the caller gives it up.
    if !admission.holds() {
        crate::fs::devfs::seat::revoke_display_of(group);
        return SyscallResult::Err(super::errno::EPERM as u64);
    }
    SyscallResult::Ok(0)
}

/// Give back the display to the kernel.
/// Called by init when BWM crashes so the kernel can resume rendering.
pub fn sys_give_back_display() -> SyscallResult {
    // The core restores the previous owner's frame, or the kernel's screen and console.
    if crate::gpu::display_active() {
        return crate::gpu::give_display();
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3);
    };
    {
        let mut guard = crate::process::manager();
        let Some((pid, process)) = guard.as_mut().and_then(|manager| manager.find_process_by_thread_mut(tid)) else {
            return SyscallResult::Err(3);
        };
        let owner = &crate::syscall::display::DISPLAY_OWNER_PID;
        if owner.load(core::sync::atomic::Ordering::Acquire) != pid.as_u64() && !process.cred.has(crate::process::capability::SYS_ADMIN, Over::First) {
            return SyscallResult::Err(1);
        }
        process.has_display_ownership = false;
        owner.store(u64::MAX, core::sync::atomic::Ordering::Release);
    }
    crate::console::give_back_display();
    SyscallResult::Ok(0)
}

/// Process group `group`'s last row exited: its virtual terminals return to
/// `VT_AUTO` and `KD_TEXT`, and a display it held is given back.
pub(crate) fn console_owner_exited(group: u64) {
    if crate::console::vt::process_exited(group) {
        // The core's ownership stack publishes the next owner and restores the screen
        // (`gpu::owner_ended`).
        if crate::gpu::display_active() {
            return;
        }
        crate::syscall::display::DISPLAY_OWNER_PID.store(u64::MAX, core::sync::atomic::Ordering::Release);
        crate::console::give_back_display();
    }
}

/// sys_cow_stats - Get Copy-on-Write statistics (for testing)
///
/// This syscall is used to verify that the CoW optimization paths are working.
/// It returns the current CoW statistics to userspace.
///
/// Parameters:
/// - stats_ptr: pointer to a CowStatsResult structure in userspace
///
/// Returns: 0 on success, negative error code on failure
pub fn sys_cow_stats(stats_ptr: u64) -> SyscallResult {
    use crate::memory::cow_stats;

    let stats = cow_stats::get_stats();
    let result = CowStatsResult {
        total_faults: stats.total_faults,
        manager_path: stats.manager_path,
        direct_path: stats.direct_path,
        pages_copied: stats.pages_copied,
        sole_owner_opt: stats.sole_owner_opt,
    };
    if let Err(errno) = crate::syscall::userptr::copy_to_user(stats_ptr as *mut CowStatsResult, &result) {
        return SyscallResult::Err(errno);
    }

    log::debug!(
        "sys_cow_stats: total={}, manager={}, direct={}, copied={}, sole_owner={}",
        stats.total_faults,
        stats.manager_path,
        stats.direct_path,
        stats.pages_copied,
        stats.sole_owner_opt
    );

    SyscallResult::Ok(0)
}

/// sys_simulate_oom - Enable or disable OOM simulation (for testing)
///
/// This syscall is used to test the kernel's behavior when frame allocation fails
/// during Copy-on-Write page faults. When OOM simulation is enabled, all frame
/// allocations will return None, causing CoW faults to fail and processes to be
/// terminated with SIGSEGV.
///
/// Parameters:
/// - enable: 1 to enable OOM simulation, 0 to disable
///
/// Returns: 0 on success, -ENOSYS if testing feature is not compiled in
///
/// # Safety
/// Only enable OOM simulation briefly for testing! Extended OOM simulation will
/// crash the kernel because it affects ALL frame allocations.
///
/// # Expected behavior when OOM is active
/// 1. Fork succeeds (CoW sharing, no new frames needed)
/// 2. Child writes to shared page (triggers CoW fault)
/// 3. CoW fault handler tries to allocate frame, fails
/// 4. handle_cow_fault() returns false
/// 5. page_fault_handler() kills the process with exit code -11 (SIGSEGV)
/// 6. Parent receives SIGCHLD and can waitpid() for the child
pub fn sys_simulate_oom(enable: u64) -> SyscallResult {
    #[cfg(feature = "testing")]
    {
        if enable != 0 {
            crate::memory::frame_allocator::enable_oom_simulation();
            log::info!("sys_simulate_oom: OOM simulation ENABLED");
        } else {
            crate::memory::frame_allocator::disable_oom_simulation();
            log::info!("sys_simulate_oom: OOM simulation disabled");
        }
        SyscallResult::Ok(0)
    }

    #[cfg(not(feature = "testing"))]
    {
        let _ = enable; // suppress unused warning
        log::warn!("sys_simulate_oom: testing feature not compiled in");
        SyscallResult::Err(38) // ENOSYS - function not implemented
    }
}

// =============================================================================
// Resource Limits and System Information
// =============================================================================

/// getrlimit and setrlimit use the same atomic per-process operation as prlimit64.
pub fn sys_getrlimit(resource: u64, rlim_ptr: u64) -> SyscallResult {
    if rlim_ptr == 0 {
        return SyscallResult::Err(super::errno::EFAULT as u64);
    }
    sys_prlimit64(0, resource, 0, rlim_ptr)
}

pub fn sys_setrlimit(resource: u64, rlim_ptr: u64) -> SyscallResult {
    if rlim_ptr == 0 {
        return SyscallResult::Err(super::errno::EFAULT as u64);
    }
    sys_prlimit64(0, resource, rlim_ptr, 0)
}

pub fn sys_prlimit64(pid: u64, resource: u64, new_ptr: u64, old_ptr: u64) -> SyscallResult {
    use super::errno::{EFAULT, EINVAL, EPERM, ESRCH};
    use crate::process::limits::{Rlimit, COUNT, NOFILE};
    // A pid_t and an int.
    let pid = u64::from(pid as u32);
    let resource = u64::from(resource as u32);
    if resource >= COUNT as u64 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let new = if new_ptr == 0 {
        None
    } else {
        match super::userptr::copy_from_user(new_ptr as *const Rlimit) {
            Ok(value) => Some(value),
            Err(_) => return SyscallResult::Err(EFAULT as u64),
        }
    };
    if new.is_some_and(|v| v.soft > v.hard) {
        return SyscallResult::Err(EINVAL as u64);
    }
    if new.is_some_and(|v| resource as usize == NOFILE && v.hard > crate::ipc::MAX_FDS as u64) {
        return SyscallResult::Err(EPERM as u64);
    }
    let Some(thread) = super::memory_common::get_current_thread_id() else {
        return SyscallResult::Err(ESRCH as u64);
    };
    // User copies may fault and acquire PM; never copy while holding it.
    let old = {
        let mut guard = crate::process::manager();
        let Some(manager) = guard.as_mut() else {
            return SyscallResult::Err(ESRCH as u64);
        };
        let Some((caller_pid, caller)) = manager.find_process_by_thread(thread) else {
            return SyscallResult::Err(ESRCH as u64);
        };
        let (uid, gid) = (caller.cred.uid, caller.cred.gid);
        let raise = crate::process::privilege::Operation::RaiseHardLimit;
        let cred = caller.cred.clone();
        let privileged = cred.has(raise.capability(), Over::First);
        let target = if pid == 0 { caller_pid } else { caller.pid_ns.process(pid) };
        let Some(process) = manager.get_process_mut(target) else {
            return SyscallResult::Err(ESRCH as u64);
        };
        // prlimit(2): the capability counts over the namespace of the process whose limits
        // change, and a limit above the hard one is the first namespace's to give.
        if target != caller_pid
            && !cred.has(raise.capability(), Over::Owner(&process.cred.user_ns))
            && (uid != process.cred.uid
                || uid != process.cred.euid
                || uid != process.cred.suid
                || gid != process.cred.gid
                || gid != process.cred.egid
                || gid != process.cred.sgid)
        {
            return SyscallResult::Err(EPERM as u64);
        }
        let old = process.limits.get(resource as usize);
        if let Some(new) = new {
            if new.hard > old.hard && !privileged {
                return SyscallResult::Err(raise.errno());
            }
            process.limits.set(resource as usize, new);
            if resource as usize == NOFILE {
                let limits = process.limits.clone();
                manager.set_group_fd_limit(&limits, new.soft);
            }
        }
        old
    };
    if old_ptr != 0 && super::userptr::copy_to_user(old_ptr as *mut Rlimit, &old).is_err() {
        return SyscallResult::Err(EFAULT as u64);
    }
    SyscallResult::Ok(0)
}

// =============================================================================
// Identity syscalls (getuid, geteuid, getgid, getegid, setuid, setgid)
// =============================================================================

/// One of the caller's IDs: kernel credentials (0) for a kernel thread, and
/// ESRCH for a user thread without a process, which has no identity to
/// report and must not read as root to a check built on these calls.
fn current_id(pick: impl FnOnce(&UserNs, &ProcessCredentials) -> u32) -> SyscallResult {
    match crate::process::privilege::current_identity() {
        Ok(cred) => SyscallResult::Ok(pick(&cred.user_ns, &cred).into()),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// getuid - Get real user ID
pub fn sys_getuid() -> SyscallResult {
    current_id(|own, cred| own.uid(cred.uid))
}

/// geteuid - Get effective user ID
pub fn sys_geteuid() -> SyscallResult {
    current_id(|own, cred| own.uid(cred.euid))
}

/// getgid - Get real group ID
pub fn sys_getgid() -> SyscallResult {
    current_id(|own, cred| own.gid(cred.gid))
}

/// getegid - Get effective group ID
pub fn sys_getegid() -> SyscallResult {
    current_id(|own, cred| own.gid(cred.egid))
}

/// Apply `change` to the calling process's credentials under the process
/// manager lock; ESRCH when the caller has no process.
fn change_credentials(
    change: impl FnOnce(&mut crate::process::credentials::ProcessCredentials) -> Result<(), u64>,
) -> SyscallResult {
    crate::arch_without_interrupts(|| {
        let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
            return SyscallResult::Err(super::errno::ESRCH as u64);
        };
        let mut manager_guard = crate::process::manager();
        let Some(manager) = manager_guard.as_mut() else {
            return SyscallResult::Err(super::errno::ESRCH as u64);
        };
        let Some((pid, caller)) = manager.find_process_by_thread(thread_id) else {
            return SyscallResult::Err(super::errno::ESRCH as u64);
        };
        // A thread an exec or a group exit has ended does not change the
        // process's identity: an exec past its kill commits the identity it
        // checked then (`ProcessManager::recheck_exec_room`). The pending
        // SIGKILL ends the thread at its return.
        if caller.group_end_status.is_some() {
            return SyscallResult::Err(super::errno::EINTR as u64);
        }
        let mut credentials = caller.cred.clone();
        if let Err(errno) = change(&mut credentials) {
            return SyscallResult::Err(errno);
        }
        // Commit one process-wide identity under the same PM acquisition.
        // A clone cannot slip between the caller and sibling updates.
        let group = caller.thread_group_id.unwrap_or(pid.as_u64());
        // PR_SET_PDEATHSIG(2const): another effective ID clears the setting.
        if (caller.cred.euid, caller.cred.egid) != (credentials.euid, credentials.egid) {
            caller.reaper.set_death_signal(0);
        }
        for (peer, row) in manager.iter_processes_mut() {
            if peer == pid
                || (!row.is_terminated() && row.thread_group_id.unwrap_or(peer.as_u64()) == group)
            {
                if peer == pid {
                    row.cred = credentials.clone();
                } else {
                    row.cred.adopt(&credentials);
                }
                row.publish_identity();
            }
        }
        SyscallResult::Ok(0)
    })
}

/// setfsuid and setfsgid - set the calling thread's file-system user or group ID
/// and answer the one it had (`ProcessCredentials::setfsuid`). Neither call has an
/// error.
pub fn sys_setfsid(id: u32, group: bool) -> SyscallResult {
    crate::arch_without_interrupts(|| {
        let tid = crate::task::scheduler::current_thread_id();
        let mut guard = crate::process::manager();
        let row = tid.and_then(|tid| guard.as_mut()?.find_process_by_thread_mut(tid));
        let Some((_, row)) = row else {
            return SyscallResult::Err(super::errno::ESRCH as u64);
        };
        let before = row.cred.capabilities.effective();
        let own = row.cred.user_ns.clone();
        let old = if group {
            own.gid(row.cred.setfsgid(own.group(id)))
        } else {
            own.uid(row.cred.setfsuid(own.user(id)))
        };
        if row.cred.capabilities.effective() != before {
            row.publish_identity();
        }
        SyscallResult::Ok(u64::from(old))
    })
}

/// The users that the caller means by `ids`, none being -1; EINVAL for an ID that its
/// user namespace has no user for.
fn users<const N: usize>(cred: &ProcessCredentials, ids: [u32; N]) -> Result<[Option<Kuid>; N], u64> {
    let mut users = [None; N];
    for (user, id) in users.iter_mut().zip(ids) {
        *user = cred.user_ns.change_user(id).map_err(|errno| errno as u64)?;
    }
    Ok(users)
}

/// The groups, by the same rule.
fn groups<const N: usize>(cred: &ProcessCredentials, ids: [u32; N]) -> Result<[Option<Kgid>; N], u64> {
    let mut groups = [None; N];
    for (group, id) in groups.iter_mut().zip(ids) {
        *group = cred.user_ns.change_group(id).map_err(|errno| errno as u64)?;
    }
    Ok(groups)
}

/// setuid - set the user IDs (`ProcessCredentials::setuid`)
pub fn sys_setuid(uid: u32) -> SyscallResult {
    change_credentials(|cred| cred.setuid(cred.user_ns.user(uid).ok_or(super::errno::EINVAL as u64)?))
}

/// setgid - set the group IDs (`ProcessCredentials::setgid`)
pub fn sys_setgid(gid: u32) -> SyscallResult {
    change_credentials(|cred| cred.setgid(cred.user_ns.group(gid).ok_or(super::errno::EINVAL as u64)?))
}

/// setreuid - set the real and effective user IDs; -1 keeps one
pub fn sys_setreuid(real: u32, effective: u32) -> SyscallResult {
    change_credentials(|cred| {
        let [real, effective] = users(cred, [real, effective])?;
        cred.setreuid(real, effective)
    })
}

/// setregid - set the real and effective group IDs; -1 keeps one
pub fn sys_setregid(real: u32, effective: u32) -> SyscallResult {
    change_credentials(|cred| {
        let [real, effective] = groups(cred, [real, effective])?;
        cred.setregid(real, effective)
    })
}

/// setresuid - set the real, effective and saved user IDs; -1 keeps one
pub fn sys_setresuid(real: u32, effective: u32, saved: u32) -> SyscallResult {
    change_credentials(|cred| cred.setresuid(users(cred, [real, effective, saved])?))
}

/// setresgid - set the real, effective and saved group IDs; -1 keeps one
pub fn sys_setresgid(real: u32, effective: u32, saved: u32) -> SyscallResult {
    change_credentials(|cred| cred.setresgid(groups(cred, [real, effective, saved])?))
}

/// getresuid - report the real, effective and saved user IDs
pub fn sys_getresuid(real: u64, effective: u64, saved: u64) -> SyscallResult {
    report_ids(|own, cred| [cred.uid, cred.euid, cred.suid].map(|id| own.uid(id)), [real, effective, saved])
}

/// getresgid - report the real, effective and saved group IDs
pub fn sys_getresgid(real: u64, effective: u64, saved: u64) -> SyscallResult {
    report_ids(|own, cred| [cred.gid, cred.egid, cred.sgid].map(|id| own.gid(id)), [real, effective, saved])
}

/// Read three IDs under the process manager, then copy each to its user
/// pointer once the manager is released.
fn report_ids(
    pick: impl FnOnce(&UserNs, &ProcessCredentials) -> [u32; 3],
    pointers: [u64; 3],
) -> SyscallResult {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    let ids = {
        let guard = crate::process::manager();
        match guard.as_ref().and_then(|m| m.find_process_by_thread(tid)) {
            Some((_, process)) => pick(&process.cred.user_ns, &process.cred),
            None => return SyscallResult::Err(super::errno::ESRCH as u64),
        }
    };
    for (id, pointer) in ids.into_iter().zip(pointers) {
        if let Err(errno) = super::userptr::copy_to_user(pointer as *mut u32, &id) {
            return SyscallResult::Err(errno);
        }
    }
    SyscallResult::Ok(0)
}

/// Report supplementary groups without holding PM across a faultable user copy.
pub fn sys_getgroups(size: i32, list: u64) -> SyscallResult {
    use super::errno::{EINVAL, ESRCH};
    if size < 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(ESRCH as u64);
    };
    let (own, groups) = {
        let guard = crate::process::manager();
        match guard.as_ref().and_then(|m| m.find_process_by_thread(tid)) {
            Some((_, process)) => (process.cred.user_ns.clone(), process.cred.groups.clone()),
            None => return SyscallResult::Err(ESRCH as u64),
        }
    };
    if size == 0 {
        return SyscallResult::Ok(groups.len() as u64);
    }
    if (size as usize) < groups.len() {
        return SyscallResult::Err(EINVAL as u64);
    }
    let mut shown = Vec::<u32>::new();
    if shown.try_reserve_exact(groups.len()).is_err() {
        return SyscallResult::Err(super::errno::ENOMEM as u64);
    }
    for &group in groups.iter() {
        crate::task::fallible::push_reserved(&mut shown, own.gid(group));
    }
    match super::userptr::write_user_bytes(
        list,
        shown.as_ptr() as *const u8,
        groups.len() * core::mem::size_of::<u32>(),
    ) {
        Ok(()) => SyscallResult::Ok(groups.len() as u64),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// Replace supplementary groups after copying the complete user list. Only
/// root may change the list, including clearing it with setgroups(0, NULL),
/// and the new list is committed to the process's threads at once, as
/// the set-ID calls commit theirs.
pub fn sys_setgroups(count: u64, list: u64) -> SyscallResult {
    use super::errno::{EINVAL, ENOMEM};
    if count > crate::process::credentials::NGROUPS_MAX as u64 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let count = count as usize;
    let mut groups = Vec::<u32>::new();
    if groups.try_reserve_exact(count).is_err() {
        return SyscallResult::Err(ENOMEM as u64);
    }
    if let Err(errno) = super::userptr::read_user_bytes(
        groups.as_mut_ptr() as *mut u8,
        list,
        count * core::mem::size_of::<u32>(),
    ) {
        return SyscallResult::Err(errno);
    }
    // SAFETY: the successful copy initialized every group ID.
    unsafe { groups.set_len(count) };
    let own = crate::process::namespaces::user_ns();
    let mut kernel = Vec::<Kgid>::new();
    if kernel.try_reserve_exact(count).is_err() {
        return SyscallResult::Err(ENOMEM as u64);
    }
    for group in groups.iter().map_while(|&group| own.group(group)) {
        crate::task::fallible::push_reserved(&mut kernel, group);
    }
    let mapped = kernel.len() == count;
    let Ok(kernel) = alloc::sync::Arc::try_new(kernel) else {
        return SyscallResult::Err(ENOMEM as u64);
    };
    change_credentials(|cred| {
        let mut changed = cred.clone();
        changed.setgroups(kernel)?;
        // "One of the groups has no mapping": after the privilege.
        if !mapped {
            return Err(EINVAL as u64);
        }
        *cred = changed;
        Ok(())
    })
}

// =============================================================================
// umask syscall
// =============================================================================

/// umask - Set file creation mask
///
/// Sets the file creation mask to `mask & 0o777` and returns the old mask. The
/// mask lives with the working directory, so the threads that share it
/// (`CLONE_FS`, which includes the threads of one process) see the change.
pub fn sys_umask(mask: u32) -> SyscallResult {
    crate::arch_without_interrupts(|| {
        if let Some(thread_id) = crate::task::scheduler::current_thread_id() {
            let manager_guard = crate::process::manager();
            if let Some(ref manager) = *manager_guard {
                if let Some((_pid, process)) = manager.find_process_by_thread(thread_id) {
                    return SyscallResult::Ok(process.cwd.set_umask(mask & 0o777) as u64);
                }
            }
        }
        SyscallResult::Err(super::errno::ESRCH as u64)
    })
}

// =============================================================================
// pread64 / pwrite64 syscalls
// =============================================================================

/// pread64 - Read from file at given offset without changing file position
pub fn sys_pread64(fd: i32, buf_ptr: u64, count: u64, offset: i64) -> SyscallResult {
    let entry = super::metadata::io_entry(fd);
    let result = match &entry {
        Ok(entry) => do_pread64(entry, buf_ptr, count, offset),
        Err(error) => SyscallResult::Err(*error),
    };
    if let Some(s) = crate::task::thread::current_thread_signals() {
        use core::sync::atomic::Ordering::Relaxed;
        s.usage.io[2].fetch_add(1, Relaxed);
        if let SyscallResult::Ok(n) = &result {
            s.usage.io[0].fetch_add(*n, Relaxed);
        }
    }
    match entry {
        Ok(entry) => transferred(&entry, result, IN_ACCESS),
        Err(_) => result,
    }
}

/// pread(2) and preadv(2) of a file of /proc or /sys, whose bytes go to `copy`.
pub(super) fn pread_generated<E>(
    file: &crate::ipc::fd::ProcfsFile, from: usize, count: usize, mut copy: impl FnMut(usize, &[u8]) -> Result<(), E>,
) -> Result<u64, u64> {
    let cred = crate::fs::permissions::Credentials::current(false)?;
    let end = file.source.readable_end(cred.has(crate::process::capability::SYS_ADMIN, Over::First));
    crate::memory::oom::with_memory(|| file.read_at(from, end, count, &mut copy).map(|copied| copied as u64))
}

/// pread(2) of the open file `entry`.
fn do_pread64(entry: &crate::ipc::fd::FileDescriptor, buf_ptr: u64, count: u64, offset: i64) -> SyscallResult {
    use crate::ipc::FdKind;
    if let FdKind::Ipc(object) = &entry.kind {
        if let Some(file) = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
            if !entry.readable() { return SyscallResult::Err(super::errno::EBADF as u64); }
            if offset < 0 { return SyscallResult::Err(super::errno::EINVAL as u64); }
            return match file.pread(buf_ptr, count as usize, offset as u64) { Ok(n) => SyscallResult::Ok(n), Err(e) => SyscallResult::Err(e) };
        }
    }
    if let Some(device) = super::device_io::Target::of(entry) {
        return super::iovec::transfer_result(device.pread(entry, offset, buf_ptr, count));
    }
    if let FdKind::ProcfsFile(file) = &entry.kind {
        if !entry.readable() { return SyscallResult::Err(super::errno::EBADF as u64); }
        let Ok(from) = usize::try_from(offset) else { return SyscallResult::Err(super::errno::EINVAL as u64) };
        return super::iovec::transfer_result(pread_generated(file, from, count as usize, |at, chunk| {
            copy_to_user(buf_ptr + at as u64, chunk.as_ptr() as u64, chunk.len())
        }));
    }

    if buf_ptr == 0 || count == 0 {
        // Linux checks the descriptor before honouring a degenerate transfer
        // (#670): a zero-length operation on a bad descriptor is EBADF, not 0.
        if let Err(e) = allows_empty_transfer(entry, false) {
            return SyscallResult::Err(e);
        }
        return SyscallResult::Ok(0);
    }
    if offset < 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }

    // The read runs on `entry`'s open description, held until it returns.
    let FdKind::RegularFile(file) = &entry.kind else { return SyscallResult::Err(super::errno::ESPIPE as u64) };
    if !entry.readable() {
        return SyscallResult::Err(super::errno::EBADF as u64);
    }
    let (fs, node) = (file.open.fs.as_ref(), &file.open.node);
    let count = match super::direct_io::begin_read(entry.status_flags(), fs, node, offset as u64, count) {
        Ok(count) => count,
        Err(error) => return SyscallResult::Err(error),
    };
    super::iovec::transfer_result(read_file_at(fs, node, offset as u64, buf_ptr, count, entry.updates_atime(), true))
}

/// Copy up to `len` bytes of a file at `offset` straight into the caller's
/// pages at `user`, or decline a range or a file that cannot be read that way.
fn direct_read(
    fs: &dyn crate::fs::vfs::FileSystem,
    node: &crate::fs::vfs::VNode,
    space: Option<&crate::memory::address_space::AddressSpace>,
    offset: u64,
    user: u64,
    len: usize,
    atime: bool,
) -> Option<Result<crate::fs::vfs::DirectRead, crate::fs::errno::Errno>> {
    if !atime || len == 0 || !crate::memory::layout::is_valid_user_range(user, len) {
        return None;
    }
    let mut target = crate::memory::user_target::UserPages::new(space?, user, len);
    fs.read_direct(node, offset, &mut target)
}

/// Read up to `count` bytes of a file at `position` into the caller's buffer:
/// straight into the caller's pages where the filesystem and the pages allow it
/// (docs/plans/seq-read-zero-copy-20261207.md), and otherwise through a bounded
/// buffer in a loop, not one of the request's size (#3040, #3044). A `whole`
/// read is one read of the file, in which another opener's write shows whole or
/// not at all; read(2) takes a longer one in pieces.
///
/// It waits for memory while nothing was read: the caller moves the position later.
fn read_file_at(
    fs: &dyn crate::fs::vfs::FileSystem,
    node: &crate::fs::vfs::VNode,
    position: u64,
    buf_ptr: u64,
    count: u64,
    atime: bool,
    whole: bool,
) -> Result<u64, u64> {
    crate::memory::oom::with_memory(|| read_file_once(fs, node, position, buf_ptr, count, atime, whole))
}

/// `read_file_at`, which says ENOMEM only when it has read nothing.
fn read_file_once(
    fs: &dyn crate::fs::vfs::FileSystem,
    node: &crate::fs::vfs::VNode,
    position: u64,
    buf_ptr: u64,
    count: u64,
    atime: bool,
    whole: bool,
) -> Result<u64, u64> {
    let deliver = |at: usize, bytes: &[u8]| match buf_ptr.checked_add(at as u64) {
        Some(user) => super::userptr::write_user_prefix(user, bytes.as_ptr(), bytes.len()),
        None => 0,
    };
    // For a few bytes, a second copy costs less than the caller's mapping lock
    // and page tables.
    if atime && count as usize <= regular_read::SMALL
        && crate::memory::layout::is_valid_user_range(buf_ptr, count as usize)
    {
        let mut small = [0u8; regular_read::SMALL];
        if let Some(read) = fs.read_direct(node, position, &mut &mut small[..count as usize]) {
            let bytes = read.map_err(u64::from)?.bytes;
            return match deliver(0, &small[..bytes]) {
                0 if bytes != 0 => Err(super::errno::EFAULT as u64),
                copied => Ok(copied as u64),
            };
        }
    }
    let space = crate::memory::address_space::current();
    // A copy into the caller's pages knows the end of the file by itself, so
    // the size is asked for only when that copy is not all of the read.
    let mut first = crate::memory::layout::is_valid_user_range(buf_ptr, count as usize)
        .then(|| direct_read(fs, node, space.as_deref(), position, buf_ptr, count as usize, atime));
    let copied = match &first {
        Some(Some(Ok(read))) if !read.blocked => return Ok(read.bytes as u64),
        Some(Some(Ok(read))) => read.bytes,
        _ => 0,
    };
    let size = match fs.getattr(node.ino) {
        Ok(attrs) => attrs.size,
        // The caller has these bytes, so the call reports them, and the next
        // one the error.
        Err(_) if copied != 0 => return Ok(copied as u64),
        Err(error) => return Err(error.into()),
    };
    let to_read = (count.min(size.saturating_sub(position)) as usize).max(copied);
    let direct = |offset, at: usize, len| {
        let user = buf_ptr.checked_add(at as u64)?;
        let read = match first.take() {
            Some(read) => read,
            None => direct_read(fs, node, space.as_deref(), offset, user, len, atime),
        };
        Some(read?.map(|read| match read.blocked {
            true => regular_read::Direct::Blocked(read.bytes),
            false => regular_read::Direct::Done(read.bytes),
        }))
    };
    let read = if whole {
        regular_read::read_whole(
            position,
            to_read,
            crate::memory::user_source::most_held(),
            direct,
            |offset, pieces| fs.read_pieces(node, offset, pieces, atime),
            deliver,
        )
    } else {
        regular_read::read(
            position,
            to_read,
            regular_read::CHUNK,
            direct,
            |offset, piece| fs.read_atime(node, offset, piece, atime),
            deliver,
        )
    };
    read.map(|bytes| bytes as u64).map_err(regular_read::Failure::errno)
}

/// pwrite64 - Write to file at given offset without changing file position
pub fn sys_pwrite64(fd: i32, buf_ptr: u64, count: u64, offset: i64) -> SyscallResult {
    let entry = super::metadata::io_entry(fd);
    let result = match &entry {
        Ok(entry) => do_pwrite64(entry, buf_ptr, count, offset),
        Err(error) => SyscallResult::Err(*error),
    };
    if let Some(s) = crate::task::thread::current_thread_signals() {
        use core::sync::atomic::Ordering::Relaxed;
        s.usage.io[3].fetch_add(1, Relaxed);
        if let SyscallResult::Ok(n) = &result {
            s.usage.io[1].fetch_add(*n, Relaxed);
        }
    }
    match entry {
        Ok(entry) => transferred(&entry, result, IN_MODIFY),
        Err(_) => result,
    }
}

/// pwrite(2) to the open file `entry`.
fn do_pwrite64(entry: &crate::ipc::fd::FileDescriptor, buf_ptr: u64, count: u64, offset: i64) -> SyscallResult {
    use crate::ipc::FdKind;
    if let FdKind::Ipc(object) = &entry.kind {
        if let Some(file) = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
            if !entry.writable() { return SyscallResult::Err(super::errno::EBADF as u64); }
            if offset < 0 { return SyscallResult::Err(super::errno::EINVAL as u64); }
            let status = entry.status_flags();
            let written = file.pwrite(buf_ptr, count as usize, offset as u64, status & crate::ipc::fd::status_flags::O_APPEND != 0);
            return super::iovec::transfer_result(
                written.and_then(|bytes| super::synced::flushed(status, bytes, |_| file.sync_written())),
            );
        }
    }

    if let Some(device) = super::device_io::Target::of(entry) {
        return super::iovec::transfer_result(device.pwrite(entry, offset, buf_ptr, count));
    }

    if buf_ptr == 0 || count == 0 {
        // Linux checks the descriptor before honouring a degenerate transfer
        // (#670): a zero-length operation on a bad descriptor is EBADF, not 0.
        if let Err(e) = allows_empty_transfer(entry, true) {
            return SyscallResult::Err(e);
        }
        return SyscallResult::Ok(0);
    }
    if offset < 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }

    // The write runs on `entry`'s open description, held until it returns: a
    // close of the descriptor meanwhile cannot end its write access, which
    // counts in the file's writers (ETXTBSY, docs/plans/e3-page-cache.md
    // 10.3), as the implicit-offset write keeps it.
    let file = match &entry.kind {
        FdKind::RegularFile(_) if !entry.writable() => {
            return SyscallResult::Err(super::errno::EBADF as u64);
        }
        FdKind::RegularFile(file) => file,
        _ => return SyscallResult::Err(super::errno::ESPIPE as u64),
    };
    let unprivileged = match crate::fs::permissions::Credentials::current(false) {
        Ok(cred) => cred.clears_set_id(),
        Err(errno) => return SyscallResult::Err(errno),
    };

    let status = entry.status_flags();
    if let Err(errno) = super::direct_io::asked(status, offset as u64, count) {
        return SyscallResult::Err(errno);
    }
    match write_positional_file(
        file.open.fs.as_ref(), &file.open.node, offset as u64, count as usize,
        super::resource::current_fsize(), unprivileged,
        |length| {
            // One buffer needs no zeroed memory to gather into.
            if length <= super::user_bytes::COPIED {
                return copy_from_user(buf_ptr, length).map(super::user_bytes::UserBytes::Copied);
            }
            let vector = [super::iovec_range::IoVec { iov_base: buf_ptr, iov_len: count }];
            super::user_bytes::take(&file.open.node, &vector, length, false)
        },
    ).and_then(|bytes| {
        super::synced::file(status, file.open.fs.as_ref(), &file.open.node, offset as u64, bytes)
    }) {
        Ok(bytes) => SyscallResult::Ok(bytes),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// EPERM for a write to the contents of an immutable file, or of an
/// append-only one by a description that does not append (`appending`,
/// O_APPEND), whenever the description was opened (ioctl_iflags(2)).
pub(crate) fn may_write_contents(fs: &dyn crate::fs::vfs::FileSystem, ino: u64, appending: bool) -> Result<(), u64> {
    use crate::fs::attrs::inode_flags;
    if fs.inode_flags() & inode_flags::FIXED == 0 || fs.write_checks_flags() {
        return Ok(());
    }
    let flags = fs.getattr(ino).map_err(u64::from)?.flags;
    inode_flags::may_write(flags, appending).map_err(|errno| errno as u64)
}

/// Write one range without using O_APPEND or changing the description's cursor.
/// A positional write lands at its offset rather than at the end, so an
/// append-only file refuses it through an O_APPEND description too
/// (ioctl_iflags(2) FS_APPEND_FL): it would rewrite stored bytes. The caller
/// ends the call with `synced::file`.
pub(super) fn write_positional_file(
    fs: &dyn crate::fs::vfs::FileSystem,
    node: &crate::fs::vfs::VNode,
    offset: u64,
    count: usize,
    size_limit: u64,
    unprivileged: bool,
    take: impl FnOnce(usize) -> Result<super::user_bytes::UserBytes, u64>,
) -> Result<u64, u64> {
    may_write_contents(fs, node.ino, false)?;
    let length = match super::resource::write_length(offset, count, size_limit) {
        Ok(length) => length,
        Err(error) => {
            super::resource::signal_fsize();
            return Err(error);
        }
    };
    let taken = take(length)?;
    let req = crate::fs::vfs::WriteReq {
        at: crate::fs::vfs::WriteAt::Offset(offset),
        limit: size_limit,
        clear_setid: unprivileged,
    };
    if length != 0 {
        crate::fs::vfs::capability::end(node)?;
    }
    match write_with_memory(fs, node, req, taken.bytes()) {
        Ok(written) => {
            crate::memory::oom::note_changed();
            Ok(written.bytes as u64)
        }
        Err(error) => {
            if matches!(error, crate::fs::vfs::WriteError::FileSizeLimit) {
                super::resource::signal_fsize();
            }
            Err(error.errno().into())
        }
    }
}

crate::syscall::plain_data::plain_data! {
    Flock { l_type, l_whence, l_start, l_len, l_pid }
    crate::process::limits::Rlimit { soft, hard }
}
