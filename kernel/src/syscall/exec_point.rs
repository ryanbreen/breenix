//! exec's point of no return (E1-13, #3371 review Major 8, DEV-98(2)).
//!
//! An exec by one thread of a multithreaded process ends the process's other
//! threads before it commits the new image. Once that kill has happened, the
//! caller has no process to return an error to: execve(2) ends a process
//! whose exec fails after its point of no return with SIGKILL. So exec
//! prepares, before the kill, each step its commit takes that can be
//! refused, and checks it again under the hold that marks the other threads
//! (`exec::kill_other_threads`); a refusal there returns its errno with no
//! thread ended. Past the kill, exec only waits for the ended threads
//! (`exec::wait_for_other_threads`, which no refusal and no caught signal
//! ends) and commits, and a refused commit ends the process instead. The
//! steps run through `run`, which keeps that order for each of exec's arms,
//! and which the host drives directly
//! (tools/kmem-host-tests/tests/exec_point.rs).

use super::errno::EINTR;

/// What one commit attempt gave.
pub(crate) enum Attempt<R> {
    /// The new image is committed; the system call returns this.
    Committed(R),
    /// Another thread of the process still runs; wait for it and try again.
    GroupRunning,
    /// The commit was refused with the process unchanged. Past the kill
    /// every refusal ends the process, whatever its error.
    Refused,
    /// The descriptor table grew after the room was checked at the kill,
    /// and the extra room was refused.
    PastNoReturn,
}

/// Run an exec: `prepare` the room, `kill` the other threads once (checking
/// the room again first), then `wait` for them and `commit` into the room
/// until it commits. A refused preparation or kill returns its errno, with
/// no thread ended. A wait that a fatal signal ends returns its errno; the
/// signal ends the process at the return from the system call. A refused
/// commit gives the room back, ends the process (`end_process`, SIGKILL)
/// and returns EINTR, which the caller does not see: the pending SIGKILL
/// ends it at the return from the system call.
pub(crate) fn run<P: Copy, Room, R>(
    pid: P,
    prepare: impl FnOnce(P) -> Result<Room, u64>,
    kill: impl FnOnce(P, &mut Room) -> Result<(), u64>,
    mut wait: impl FnMut(P) -> Result<P, u64>,
    mut commit: impl FnMut(P, &mut Room) -> Attempt<R>,
    end_process: impl FnOnce(P),
) -> Result<R, u64> {
    let mut room = prepare(pid)?;
    kill(pid, &mut room)?;
    let mut pid = pid;
    loop {
        pid = wait(pid)?;
        match commit(pid, &mut room) {
            Attempt::Committed(result) => return Ok(result),
            Attempt::GroupRunning => {}
            Attempt::Refused | Attempt::PastNoReturn => break,
        }
    }
    drop(room);
    end_process(pid);
    Err(EINTR as u64)
}
