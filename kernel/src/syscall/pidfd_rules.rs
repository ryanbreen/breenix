//! The argument rules of pidfd_open(2), pidfd_send_signal(2), and waitid(2)'s
//! P_PIDFD, apart from kernel state so host tests can check them. Constants
//! are the rust-lang libc crate's.
use crate::syscall::errno::{EAGAIN, EINVAL, ENOENT, EPERM, ESRCH};

/// waitid(2) idtype P_PIDFD.
pub const P_PIDFD: u32 = 3;
/// pidfd_open(2) PIDFD_NONBLOCK, which is O_NONBLOCK.
pub const PIDFD_NONBLOCK: u32 = 0o4000;
/// waitid(2) WNOHANG.
const WNOHANG: u32 = 1;
/// siginfo si_code SI_TKILL.
const SI_TKILL: i32 = -6;
/// poll(2) POLLIN and POLLHUP.
const POLLIN: i16 = 0x1;
const POLLHUP: i16 = 0x10;

/// pidfd_open(2): EINVAL for a PID that is not positive or for a flag other
/// than PIDFD_NONBLOCK.
pub fn open_args(pid: i32, flags: u32) -> Result<(), i32> {
    if pid <= 0 || flags & !PIDFD_NONBLOCK != 0 {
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

/// pidfd_open(2): ESRCH for a PID with no process; ENOENT for a thread that
/// does not lead its thread group.
pub fn open_target(pid: u64, row: Row) -> Result<(), i32> {
    match row {
        Row::Gone => Err(ESRCH),
        Row::Present { group } if group != pid => Err(ENOENT),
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

/// pidfd_open(2): readable once the process has exited. A reaped process
/// is also hung up.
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

/// pidfd_send_signal(2) with a siginfo: EINVAL for flags or for a si_signo
/// other than `sig`; as rt_sigqueueinfo(2), EPERM for a si_code of SI_USER
/// or above, or SI_TKILL, unless the caller signals itself.
pub fn send_info(sig: u32, flags: u32, si_signo: i32, si_code: i32, to_self: bool) -> Result<(), i32> {
    if flags != 0 || si_signo != sig as i32 {
        return Err(EINVAL);
    }
    if (si_code >= 0 || si_code == SI_TKILL) && !to_self {
        return Err(EPERM);
    }
    Ok(())
}
