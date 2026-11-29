//! exec's point of no return (E1-13, #3371 review Major 8, DEV-98(2)).
//!
//! An exec by one thread of a multithreaded process ends the process's other
//! threads before it commits the new image (`exec::end_other_threads`).
//! Once that kill has started, the caller has no process to return an error
//! to: execve(2) ends a process whose exec fails after its point of no
//! return with SIGKILL. So exec prepares, before the kill, each step its
//! commit takes that can be refused, and a refusal there returns ENOMEM with
//! no thread ended. Past the kill no path returns ENOMEM; a refusal for
//! memory there ends the process instead. The steps run through `run`,
//! which keeps that order for each of exec's arms, and which the host
//! drives directly (tools/kmem-host-tests/tests/exec_point.rs).

use super::errno::{EINTR, ENOMEM};

/// Why the kill step returned without ending the other threads.
pub(crate) enum EndFailure {
    /// No thread was told to end: a refused peer list (ENOMEM), or a caller
    /// another exec or an exit of the process marked first (EINTR).
    NothingEnded(u64),
    /// The other threads were told to end, and the wait for them was
    /// refused (ENOMEM) or interrupted.
    AfterKill(u64),
}

/// What one commit attempt gave.
pub(crate) enum Attempt<R> {
    /// The new image is committed; the system call returns this.
    Committed(R),
    /// Another thread of the process still runs; end it and try again.
    GroupRunning,
    /// The commit was refused with the process unchanged.
    Refused(u64),
    /// The descriptor table grew after the room was prepared, and the extra
    /// room was refused.
    PastNoReturn,
}

/// Run an exec: `prepare` the room, `end_others` (the kill, which returns
/// the caller's PID after any rekey), then `commit` into the room until it
/// commits. A refused preparation, or a refusal before any thread is ended,
/// returns its errno. After the kill, an ENOMEM or `PastNoReturn` gives the
/// room back, ends the process (`end_process`, SIGKILL) and returns EINTR,
/// which the caller does not see: the pending SIGKILL ends it at the return
/// from the system call.
pub(crate) fn run<P: Copy, Room, R>(
    pid: P,
    prepare: impl FnOnce(P) -> Result<Room, u64>,
    mut end_others: impl FnMut(P) -> Result<P, EndFailure>,
    mut commit: impl FnMut(P, &mut Option<Room>) -> Attempt<R>,
    end_process: impl FnOnce(P),
) -> Result<R, u64> {
    const NO_MEMORY: u64 = ENOMEM as u64;
    let mut room = Some(prepare(pid)?);
    let mut pid = pid;
    let mut ended = false;
    loop {
        match end_others(pid) {
            Ok(now) => {
                pid = now;
                ended = true;
            }
            Err(EndFailure::NothingEnded(errno)) if !ended || errno != NO_MEMORY => return Err(errno),
            Err(EndFailure::AfterKill(errno)) if errno != NO_MEMORY => return Err(errno),
            Err(_) => break,
        }
        match commit(pid, &mut room) {
            Attempt::Committed(result) => return Ok(result),
            Attempt::GroupRunning => {}
            Attempt::Refused(errno) if errno != NO_MEMORY => return Err(errno),
            Attempt::Refused(_) | Attempt::PastNoReturn => break,
        }
    }
    drop(room);
    end_process(pid);
    Err(EINTR as u64)
}
