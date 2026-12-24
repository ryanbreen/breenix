//! Job control on a terminal: its foreground process group, and what a process
//! in a background group meets when it uses its controlling terminal
//! (POSIX.1-2024 11.1.4, "Terminal Access Control"; tcgetpgrp, tcsetpgrp).

use crate::syscall::errno::ENOTTY;
use super::ctty::TtyRef;
use super::ioctl::{Side, TIOCGPGRP, TIOCSPGRP};
use super::pty::PtyPair;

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

pub fn check(t: &TtyRef, op: JobOp) -> Result<(), i32> {
    todo!()
}

/// TIOCGPGRP and TIOCSPGRP on terminal `t`, reached through `side`.
pub fn ioctl(t: &TtyRef, side: Side, request: u64, arg: u64) -> Result<i32, i32> {
    match (t, request) {
        // Each virtual terminal keeps the console's foreground handling in
        // this effort: any caller may read it or set it to any non-negative group.
        (TtyRef::Vt(tty), TIOCGPGRP) => super::ioctl::handle_tiocgpgrp(tty, arg).map(|()| 0),
        (TtyRef::Vt(tty), TIOCSPGRP) => super::ioctl::handle_tiocspgrp(tty, arg).map(|()| 0),
        (TtyRef::Pty(_), TIOCGPGRP) => get_pgrp(t, side, arg),
        (TtyRef::Pty(pair), TIOCSPGRP) => set_pgrp(t, pair, arg),
        _ => Err(ENOTTY),
    }
}

fn get_pgrp(t: &TtyRef, side: Side, arg: u64) -> Result<i32, i32> {
    todo!()
}

fn set_pgrp(t: &TtyRef, pair: &PtyPair, arg: u64) -> Result<i32, i32> {
    todo!()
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
