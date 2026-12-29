//! Job control on a terminal: its foreground process group, and what a process
//! in a background group meets when it uses its controlling terminal
//! (POSIX.1-2024 11.1.4, "Terminal Access Control"; tcgetpgrp, tcsetpgrp).

use crate::process::ProcessId;
use crate::signal::constants::{SIGTTIN, SIGTTOU};
use crate::syscall::errno::{EFAULT, EINVAL, EIO, ENOTTY, EPERM, ESRCH, RESTART_CALL};
use crate::syscall::userptr::{copy_from_user, copy_to_user};
use crate::task::thread::current_pid_ns;
use super::ctty::{Caller, TtyRef};
use super::ioctl::{Side, TIOCGPGRP, TIOCSPGRP};
use super::pty::PtyPair;
use super::termios::TOSTOP;

/// What a process does with a terminal, for `check`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobOp {
    /// Read input.
    Read,
    /// Write output.
    Write,
    /// Change the terminal's state: its attributes, its queues, its flow, a
    /// break, or its foreground group.
    Change,
}

/// POSIX.1-2024 11.1.4: may the caller do `op` on terminal `t` now? A process in
/// a background group of the session that `t` controls sends its group SIGTTIN
/// for a read and SIGTTOU for the rest, and the error is the one an interrupted
/// wait returns, so the call runs again once the group is continued. A process
/// that blocks or ignores the signal reads EIO and may do the rest. An orphaned
/// group, which nothing would continue, gets EIO. Called with no locks held.
///
/// The answer is the foreground group that it was given for. A reader takes
/// input under the lock of the input, and only while `t.fg_pgrp()` is that group
/// still: another CPU can put a shell in front, and its input in the queue, right
/// after the answer. If it is not, the reader asks again.
pub fn check(t: &TtyRef, op: JobOp) -> Result<Option<ProcessId>, i32> {
    // Output needs no permission without TOSTOP, and then no process lookup.
    if op == JobOp::Write && t.termios().c_lflag & TOSTOP == 0 {
        return Ok(None);
    }
    let sig = if op == JobOp::Read { SIGTTIN } else { SIGTTOU };
    let pgid = {
        let guard = crate::process::manager();
        let tid = crate::task::scheduler::current_thread_id();
        let front = t.fg_pgrp();
        let Some((pm, (_, row))) = guard.as_ref().and_then(|pm| Some((pm, pm.find_process_by_thread(tid?)?))) else {
            return Ok(front);
        };
        if row.ctty != Some(t.id()) || front.is_none_or(|front| front == row.pgid) {
            return Ok(front);
        }
        if row.signals.is_blocked(sig) || row.signals.get_handler(sig).is_ignore() {
            return if op == JobOp::Read { Err(EIO) } else { Ok(front) };
        }
        if pm.process_group_is_orphaned(row.pgid) {
            return Err(EIO);
        }
        row.pgid
    };
    crate::syscall::signal::signal_pgrp_from_kernel(pgid, sig);
    // Without a signal here (another thread took it), the call asks again.
    Err(crate::syscall::check_signals_for_restartable_wait().unwrap_or(RESTART_CALL))
}

/// TIOCGPGRP and TIOCSPGRP on terminal `t`, reached through `side`.
pub fn ioctl(t: &TtyRef, side: Side, request: u64, arg: u64) -> Result<i32, i32> {
    match (t, request) {
        (_, TIOCGPGRP) => get_pgrp(t, side, arg),
        (TtyRef::Vt(tty), TIOCSPGRP) => super::ioctl::handle_tiocspgrp(tty, arg).map(|()| 0),
        (TtyRef::Pty(pair), TIOCSPGRP) => set_pgrp(t, pair, arg),
        _ => Err(ENOTTY),
    }
}

/// tcgetpgrp: the foreground group, 0 without one. ENOTTY unless `t` is the
/// caller's controlling terminal; a master answers whoever asks.
fn get_pgrp(t: &TtyRef, side: Side, arg: u64) -> Result<i32, i32> {
    let foreground = {
        let guard = crate::process::manager();
        let pm = guard.as_ref().ok_or(ESRCH)?;
        if side != Side::Master && Caller::find(pm)?.ctty != Some(t.id()) {
            return Err(ENOTTY);
        }
        t.fg_pgrp().map_or(0, |pgid| current_pid_ns().number(pgid) as i32)
    };
    copy_to_user(arg as *mut i32, &foreground).map_err(|_| EFAULT)?;
    Ok(0)
}

/// tcsetpgrp: put a group of the caller's session in the foreground. ENOTTY
/// unless `t` controls that session, EINVAL for a number no group can have,
/// EPERM for one that is not a group of the session, and ESRCH, as on Linux, for one that
/// the caller's namespace has nothing by. `ioctl::dispatch` has made the check for a
/// background caller.
fn set_pgrp(t: &TtyRef, pair: &PtyPair, arg: u64) -> Result<i32, i32> {
    let wanted: i32 = copy_from_user(arg as *const i32).map_err(|_| EFAULT)?;
    // PM stays held to the store, so the group cannot leave the session, and
    // the session cannot lose the terminal, in between.
    let guard = crate::process::manager();
    let pm = guard.as_ref().ok_or(ESRCH)?;
    let caller = Caller::find(pm)?;
    if caller.ctty != Some(t.id()) || t.session() != Some(caller.sid) {
        return Err(ENOTTY);
    }
    let pgid = current_pid_ns().process(u64::try_from(wanted).map_err(|_| EINVAL)?);
    // An exited member belongs to its group until it is reaped.
    if !pm.iter_processes().any(|(_, row)| row.pgid == pgid && row.sid == caller.sid) {
        return Err(if pm.goes_by(pgid) { EPERM } else { ESRCH });
    }
    pair.ctl.lock().set_fg(pgid);
    Ok(0)
}

/// Send `sig` to the foreground process group of `t`, if it has one: the
/// signals the line discipline generates (VINTR, VQUIT, VSUSP) and SIGWINCH.
/// A stop signal is discarded for an orphaned group, as kill() takes it.
/// Called with no locks held.
pub fn signal_foreground(t: &TtyRef, sig: u32) {
    if let Some(pgid) = t.fg_pgrp() {
        crate::syscall::signal::signal_pgrp_from_kernel(pgid, sig);
    }
}
