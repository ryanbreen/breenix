//! Interruptible prepared waits shared by blocking descriptor adapters.
//!
//! Publication happens under the caller's object lock. This module's sleep
//! lifecycle receives the queue and publication outcome rather than a guard.

use super::{errno, SyscallResult};
use crate::ipc::pipe::{PipeBuffer, WriteAttempt, PIPE_BUF};
use crate::process::ProcessId;
use crate::task::thread::ThreadState;
use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
use crate::tty::ctty::TtyRef;
use crate::tty::jobctl::{self, JobOp};
use alloc::sync::Arc;
use spin::Mutex;

/// Complete a checked publication after the caller has released object/PM locks.
/// Mismatch retries, publication failure is an internal thread error, and the
/// queued exit normalizes the scheduler's blocked-in-syscall flag. Without memory
/// for a place in the queue, this waits for some, and the caller looks again.
pub(crate) fn wait_prepared(queue: &WaitQueue, outcome: PrepareOutcome) -> Result<(), i32> {
    match outcome {
        PrepareOutcome::Mismatch => {
            queue.leave();
            return Ok(());
        }
        PrepareOutcome::PublishFailed => {
            queue.leave();
            return Err(errno::ESRCH);
        }
        PrepareOutcome::OutOfMemory => return crate::memory::oom::before_another_look(errno::ENOMEM),
        PrepareOutcome::Queued => {}
    }

    // Keep the queued thread's identity through the wait and cleanup.
    let tid =
        crate::task::scheduler::current_thread_id().expect("queued wait requires a current thread");
    // The wait returns with the preemption level its caller entered with
    // (E24 ledger 703; tests/canvas_wait_test.py). A syscall caller holds its
    // entry level through the signal check and releases it for the halt only.
    // A kernel thread can wait already preemptible, at level 0: releasing a
    // level it did not take would underflow, and restoring one afterwards would
    // leave it held, so `task::park::release_for_sleep` releases a level, and
    // `retake_after_sleep` restores it, only when the caller holds one.
    // A thread switched out in its published blocked state runs again only
    // when something wakes it, and a signal that was already pending wakes
    // nothing: its wake may have ended an earlier sleep of this wait. Preempted
    // before the check, the thread would sleep with the signal pending (#1230).
    // Once the check has run, a new signal finds the thread blocked and wakes
    // it. Every syscall wait loop that publishes a blocked state follows this
    // order. claim-lint:ok: #1230 records the lost-signal ordering.
    let interrupted = loop {
        if let Some(error) = crate::syscall::check_signals_for_restartable_wait() {
            break Some(error);
        }
        let waiting = crate::task::scheduler::with_current(|sched| {
            sched
                .current_thread_mut()
                .map(|thread| thread.state == ThreadState::BlockedOnIO)
                .unwrap_or(false)
        })
        .unwrap_or(false);
        if !waiting {
            break None;
        }
        let released = crate::task::park::release_for_sleep();
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
        crate::task::park::retake_after_sleep(released);
    };

    queue.take_waiter(tid);
    queue.leave_for(tid);
    match interrupted {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Wait until a pipe has bytes: how many, and none at its end.
pub(crate) fn wait_for_data(pipe_buffer: &Mutex<PipeBuffer>, is_nonblocking: bool) -> Result<usize, i32> {
    loop {
        let (queue, outcome) = {
            let mut pipe = pipe_buffer.lock();
            if pipe.has_data_or_eof() {
                return Ok(pipe.available());
            }
            if is_nonblocking {
                return Err(errno::EAGAIN);
            }
            match pipe.data_waiters() {
                Ok(queue) => {
                    let outcome = queue.begin_wait_if(ThreadState::BlockedOnIO, None, || !pipe.has_data_or_eof());
                    (queue, outcome)
                }
                Err(error) => {
                    drop(pipe);
                    crate::memory::oom::before_another_look(error)?;
                    continue;
                }
            }
        };
        wait_prepared(&queue, outcome)?;
    }
}

/// Wait until a pipe has room for a byte: how much it has. Without a reader, that
/// is SIGPIPE and EPIPE.
pub(crate) fn wait_for_room(pipe_buffer: &Mutex<PipeBuffer>, is_nonblocking: bool) -> Result<usize, i32> {
    loop {
        let (queue, outcome) = {
            let pipe = pipe_buffer.lock();
            if !pipe.has_readers() {
                drop(pipe);
                super::signal::raise_sigpipe();
                return Err(errno::EPIPE);
            }
            if pipe.has_write_space(1) {
                return Ok(pipe.space());
            }
            if is_nonblocking {
                return Err(errno::EAGAIN);
            }
            let queue = pipe.write_waiters.clone();
            let outcome = queue.begin_wait_if(ThreadState::BlockedOnIO, None, || {
                pipe.has_readers() && !pipe.has_write_space(1)
            });
            (queue, outcome)
        };
        wait_prepared(&queue, outcome)?;
    }
}

/// PM-free adapter for an owned pipe/FIFO snapshot and its snapshotted mode.
/// `data` is part or all of a request of `request` bytes. Small requests stay
/// atomic; large blocking writes retain their copied offset.
pub(crate) fn write_pipe(
    pipe_buffer: &Arc<Mutex<PipeBuffer>>,
    data: &[u8],
    request: usize,
    is_nonblocking: bool,
) -> SyscallResult {
    let atomic_request = request <= PIPE_BUF;
    let mut offset = 0;
    loop {
        let (queue, outcome) = {
            let mut pipe = pipe_buffer.lock();
            match pipe.try_write(&data[offset..], atomic_request) {
                Ok(written) => {
                    offset += written;
                    if is_nonblocking || offset == data.len() {
                        return SyscallResult::Ok(offset as u64);
                    }
                    continue;
                }
                Err(WriteAttempt::BrokenPipe) => {
                    // SIGPIPE accompanies EPIPE even after partial progress.
                    drop(pipe);
                    super::signal::raise_sigpipe();
                    return progress_or_error(offset, errno::EPIPE);
                }
                Err(WriteAttempt::WouldBlock) => {
                    if is_nonblocking {
                        return progress_or_error(offset, errno::EAGAIN);
                    }
                }
            }
            let required = if atomic_request { data.len() } else { 1 };
            let queue = pipe.write_waiters.clone();
            let outcome = queue.begin_wait_if(ThreadState::BlockedOnIO, None, || {
                pipe.has_readers() && !pipe.has_write_space(required)
            });
            (queue, outcome)
        };
        // The pipe guard is gone before preemption, signals, or sleeping.
        if let Err(error) = wait_prepared(&queue, outcome) {
            return progress_or_error(offset, error);
        }
    }
}

/// `write_pipe` for the `count` bytes at `address`, of which `buffer` holds the
/// first, all through that buffer: a write above PIPE_BUF is not atomic
/// (pipe(7)), so it needs no buffer of its size (#2400).
pub(crate) fn write_pipe_from(
    pipe_buffer: &Arc<Mutex<PipeBuffer>>,
    mut buffer: &mut [u8],
    address: u64,
    count: usize,
    is_nonblocking: bool,
) -> SyscallResult {
    let mut offset = 0;
    loop {
        match write_pipe(pipe_buffer, &buffer, count, is_nonblocking) {
            SyscallResult::Ok(written) => {
                offset += written as usize;
                // A short count is a pipe without room or readers, or a signal.
                if offset == count || (written as usize) < buffer.len() {
                    return SyscallResult::Ok(offset as u64);
                }
            }
            SyscallResult::Err(_) if offset > 0 => return SyscallResult::Ok(offset as u64),
            error => return error,
        }
        let left = buffer.len().min(count - offset);
        buffer = &mut buffer[..left];
        let next = super::userptr::read_user_bytes(buffer.as_mut_ptr(), address + offset as u64, buffer.len());
        if next.is_err() {
            return SyscallResult::Ok(offset as u64);
        }
    }
}

fn progress_or_error(offset: usize, error: i32) -> SyscallResult {
    if offset > 0 {
        SyscallResult::Ok(offset as u64)
    } else {
        SyscallResult::Err(error as u64)
    }
}

/// Generic Console/Tty reads use the live input ring and descriptor status flags.
/// Once `live` turns false (the terminal was revoked from the descriptor), the
/// read takes no more input and returns end of file.
pub(crate) fn read_console(buf: &mut [u8], is_nonblocking: bool, live: &dyn Fn() -> bool) -> Result<usize, i32> {
    let terminal = crate::tty::console().map(TtyRef::Vt);
    let mut state = None;
    loop {
        let asked = check_reader(terminal.as_ref(), buf, live)?;
        let front = || asked.is_none_or(|(terminal, group)| terminal.fg_pgrp() == group);
        let outcome = match crate::ipc::stdin::read_or_prepare(buf, is_nonblocking, live, &front, &mut state) {
            Ok(n) => return Ok(n),
            Err(outcome) => outcome,
        };
        if is_nonblocking && front() {
            return Err(errno::EAGAIN);
        }
        wait_prepared(&crate::ipc::stdin::INPUT_READERS, outcome)?;
    }
}

/// POSIX.1-2024 11.1.4, before each look at a terminal's input: a background
/// reader takes none of it (`jobctl::check`). The answer is for the group that
/// comes with it, which the look asks about again under the input's lock. An
/// empty read and one of a revoked terminal ask for nothing.
fn check_reader<'a>(
    terminal: Option<&'a TtyRef>,
    buf: &[u8],
    live: &dyn Fn() -> bool,
) -> Result<Option<(&'a TtyRef, Option<ProcessId>)>, i32> {
    match terminal {
        Some(terminal) if !buf.is_empty() && live() => {
            jobctl::check(terminal, JobOp::Read).map(|group| Some((terminal, group)))
        }
        _ => Ok(None),
    }
}

/// Reads of a virtual terminal (`/dev/ttyN`, `/dev/tty0` at the time of the
/// read): its own input queue, as `read_console`; tty1's is the console's.
pub(crate) fn read_terminal(
    device: crate::fs::devfs::DeviceType,
    buf: &mut [u8],
    is_nonblocking: bool,
    live: &dyn Fn() -> bool,
) -> Result<usize, i32> {
    let (terminal, input) = match device.terminal() {
        Some(1) => return read_console(buf, is_nonblocking, live),
        Some(number) => (
            crate::tty::driver::vt(number).map(TtyRef::Vt),
            crate::ipc::stdin::vt_input(number - 1).ok_or(errno::ENXIO)?,
        ),
        None => return Err(errno::ENXIO),
    };
    let mut state = None;
    loop {
        let asked = check_reader(terminal.as_ref(), buf, live)?;
        let front = || asked.is_none_or(|(terminal, group)| terminal.fg_pgrp() == group);
        let outcome = match input.read_or_prepare(buf, is_nonblocking, live, &front, &mut state) {
            Ok(n) => return Ok(n),
            Err(outcome) => outcome,
        };
        if is_nonblocking && front() {
            return Err(errno::EAGAIN);
        }
        wait_prepared(&input.readers, outcome)?;
    }
}

/// Complete a checked publication for a short exclusion wait that only a
/// fatal signal ends early: exec and mmap waiting for a file's binding gate
/// (`MapState::take_binding_gate`), which must not fail for a handled signal.
/// The sleep is the wait queue's own `schedule_current_wait`, which releases
/// and restores the system call's preemption level. A wake for a handled
/// signal returns `Ok`, and the caller retries before sleeping again. A
/// caller without a braked baseline (`task::park::sleepable_braked`) only
/// retries.
pub(crate) fn wait_prepared_killable(queue: &WaitQueue, outcome: PrepareOutcome) -> Result<(), i32> {
    match outcome {
        PrepareOutcome::Mismatch => {
            queue.leave();
            return Ok(());
        }
        PrepareOutcome::PublishFailed => {
            queue.leave();
            return Err(if crate::syscall::fatal_signal_pending() { errno::EINTR } else { errno::ESRCH });
        }
        PrepareOutcome::OutOfMemory => return Err(errno::ENOMEM),
        PrepareOutcome::Queued => {}
    }
    // The sleep releases the caller's braked baseline (`task::park`). A
    // caller without one to release only retries.
    if crate::task::park::sleepable_braked() && !crate::syscall::fatal_signal_pending() {
        crate::task::waitqueue::schedule_current_wait();
    }
    queue.leave();
    if crate::syscall::fatal_signal_pending() {
        return Err(errno::EINTR);
    }
    Ok(())
}
