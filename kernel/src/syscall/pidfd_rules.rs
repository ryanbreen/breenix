//! The argument rules of pidfd_open(2), pidfd_send_signal(2), and waitid(2)'s
//! P_PIDFD, apart from kernel state so host tests can check them. Constants
//! are the rust-lang libc crate's.
use crate::syscall::errno::{EAGAIN, EINVAL, ENOENT, EPERM, ESRCH};

/// waitid(2) idtype P_PIDFD.
pub const P_PIDFD: u32 = 3;
/// pidfd_open(2) PIDFD_NONBLOCK, which is O_NONBLOCK.
pub const PIDFD_NONBLOCK: u32 = 0o4000;
/// pidfd_open(2) PIDFD_THREAD, which is O_EXCL: the descriptor names one
/// thread rather than a process.
pub const PIDFD_THREAD: u32 = 0o200;
/// pidfd_send_signal(2) flags: the signal goes to the thread, the thread
/// group, or the process group the descriptor's target leads.
pub const PIDFD_SIGNAL_THREAD: u32 = 1 << 0;
pub const PIDFD_SIGNAL_THREAD_GROUP: u32 = 1 << 1;
pub const PIDFD_SIGNAL_PROCESS_GROUP: u32 = 1 << 2;
/// waitid(2) WNOHANG.
const WNOHANG: u32 = 1;
/// siginfo si_code SI_TKILL.
const SI_TKILL: i32 = -6;
/// poll(2) POLLIN and POLLHUP.
const POLLIN: i16 = 0x1;
const POLLHUP: i16 = 0x10;

/// pidfd_open(2): EINVAL for a PID that is not positive or for a flag other
/// than PIDFD_NONBLOCK and PIDFD_THREAD.
pub fn open_args(pid: i32, flags: u32) -> Result<(), i32> {
    if pid <= 0 || flags & !(PIDFD_NONBLOCK | PIDFD_THREAD) != 0 {
        Err(EINVAL)
    } else {
        Ok(())
    }
}

/// What a PID's process row is, as pidfd_open(2) sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// No row, or one already reaped.
    Gone,
    /// A row, running or a zombie, of the thread group `group`.
    Present { group: u64 },
}

/// pidfd_open(2): ESRCH for a PID with no process. Without PIDFD_THREAD
/// (`thread`) the PID must name a process: ENOENT for a thread that does not
/// lead its thread group. With it, any thread.
pub fn open_target(pid: u64, row: Row, thread: bool) -> Result<(), i32> {
    match row {
        Row::Gone => Err(ESRCH),
        Row::Present { group } if group != pid && !thread => Err(ENOENT),
        Row::Present { .. } => Ok(()),
    }
}

/// Where a pidfd's process is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Life {
    Running,
    /// The group has no live thread; not yet waited for.
    Exited,
    Reaped,
}

/// The life a pidfd's target published as it went, read without
/// PROCESS_MANAGER: a thread pidfd's target has exited once its own row has
/// ended (`row_ended`), a process pidfd's once its whole thread group has
/// (`group_exited`); either is reaped once waited for (`reaped`).
pub fn published_life(thread: bool, group_exited: bool, row_ended: bool, reaped: bool) -> Life {
    let exited = if thread { row_ended } else { group_exited };
    if reaped {
        Life::Reaped
    } else if exited {
        Life::Exited
    } else {
        Life::Running
    }
}

/// A pidfd's poll(2) events: from the life read under PROCESS_MANAGER
/// (`exact`) when the lock was free, else from the published one, so an
/// exit stays visible with the lock busy, even to a poll that does not wait.
pub fn readiness(exact: Option<Life>, published: Life) -> i16 {
    poll_bits(exact.unwrap_or(published))
}

/// pidfd_open(2): readable once the process has exited, or with
/// PIDFD_THREAD once the thread has. A reaped one is also hung up.
pub fn poll_bits(life: Life) -> i16 {
    match life {
        Life::Running => 0,
        Life::Exited => POLLIN,
        Life::Reaped => POLLIN | POLLHUP,
    }
}

/// waitid(2) with P_PIDFD on a PIDFD_NONBLOCK descriptor waits as with
/// WNOHANG: the options to wait with, and whether an empty wait is EAGAIN
/// (the caller did not ask for WNOHANG) rather than 0.
pub fn waitid_options(options: u32, nonblocking: bool) -> (u32, bool) {
    if nonblocking {
        (options | WNOHANG, options & WNOHANG == 0)
    } else {
        (options, false)
    }
}

/// The result of a waitid(2) that found no state change.
pub fn waitid_nothing(eagain: bool) -> Result<(), i32> {
    if eagain {
        Err(EAGAIN)
    } else {
        Ok(())
    }
}

/// Where pidfd_send_signal(2) sends its signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The thread the descriptor names (a process pidfd: its leader).
    Thread,
    /// The thread group.
    Process,
    /// The process group the target leads.
    ProcessGroup,
}

/// pidfd_send_signal(2)'s `flags`: 0 infers the scope from the descriptor,
/// a thread pidfd (`thread`) signalling its thread and a process pidfd its
/// process; one of the three scope flags picks that scope. Anything else,
/// including two scope flags together, is EINVAL.
pub fn signal_scope(flags: u32, thread: bool) -> Result<Scope, i32> {
    match flags {
        0 if thread => Ok(Scope::Thread),
        0 => Ok(Scope::Process),
        PIDFD_SIGNAL_THREAD => Ok(Scope::Thread),
        PIDFD_SIGNAL_THREAD_GROUP => Ok(Scope::Process),
        PIDFD_SIGNAL_PROCESS_GROUP => Ok(Scope::ProcessGroup),
        _ => Err(EINVAL),
    }
}

/// pidfd_send_signal(2) with a siginfo: EINVAL for a si_signo other than
/// `sig`; as rt_sigqueueinfo(2), EPERM for a si_code of SI_USER or above,
/// or SI_TKILL, unless the caller signals itself.
pub fn send_info(sig: u32, si_signo: i32, si_code: i32, to_self: bool) -> Result<(), i32> {
    if si_signo != sig as i32 {
        return Err(EINVAL);
    }
    if (si_code >= 0 || si_code == SI_TKILL) && !to_self {
        return Err(EPERM);
    }
    Ok(())
}
