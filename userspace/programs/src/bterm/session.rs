//! Terminal-owned process-group cleanup through the POSIX C interfaces.
use std::{
    io,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn close(fd: i32) -> i32;
}

pub(crate) trait SessionOps {
    fn signal(&mut self, target: i32, signal: i32) -> io::Result<()>;
    fn close_master(&mut self, fd: i32) -> io::Result<()>;
    fn reap(&mut self, child: i32) -> io::Result<Option<i32>>;
    fn now(&self) -> Instant;
}

pub struct Posix;
impl SessionOps for Posix {
    fn signal(&mut self, target: i32, signal: i32) -> io::Result<()> {
        if unsafe { kill(target, signal) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn close_master(&mut self, fd: i32) -> io::Result<()> {
        if unsafe { close(fd) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn reap(&mut self, child: i32) -> io::Result<Option<i32>> {
        let mut status = 0;
        let result = unsafe { waitpid(child, &mut status, 1) };
        if result == child {
            Ok(Some(status))
        } else if result == 0 {
            Ok(None)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// How long a program may take to end after SIGHUP, and then after SIGKILL.
const GRACE: Duration = Duration::from_secs(10);

/// The end of a tab's session, which can take a while and is waited for while the window goes on.
pub struct Closing {
    group: i32,
    child: Option<i32>,
    deadline: Instant,
    forced: bool,
    /// How the hangup and the close went.
    begun: io::Result<()>,
}

impl Closing {
    /// Hang up the setsid group and close its PTY. `child` is the direct child if it is unreaped.
    pub(crate) fn start(ops: &mut impl SessionOps, group: i32, child: Option<i32>, master: i32) -> Self {
        let begun = if group <= 1 || child.is_some_and(|pid| pid <= 1) {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid terminal session"))
        } else {
            let hup = match (ops.signal(-group, 1), child) {
                // Close can race the fork child's setsid. The child is still ours.
                (Err(error), Some(pid)) if error.raw_os_error() == Some(3) => ops.signal(pid, 1),
                (Err(error), None) if error.raw_os_error() == Some(3) => Ok(()),
                (result, _) => result,
            };
            hup.and(ops.close_master(master))
        };
        Self { group, child, deadline: ops.now() + GRACE, forced: false, begun }
    }

    /// The child it waits for.
    pub fn child(&self) -> Option<i32> {
        self.child
    }

    /// Collect the child if it has ended, and force it if it had its time. `None` while there is
    /// something to wait for.
    ///
    /// The session is over with its child. A program that the child left behind, and that ignores
    /// SIGHUP, goes on: `nohup` is for that.
    pub(crate) fn step(&mut self, ops: &mut impl SessionOps) -> Option<io::Result<()>> {
        let pid = match self.child {
            Some(pid) if pid > 1 && self.group > 1 => pid,
            _ => return Some(std::mem::replace(&mut self.begun, Ok(()))),
        };
        match ops.reap(pid) {
            Ok(Some(_)) => return Some(std::mem::replace(&mut self.begun, Ok(()))),
            Err(error) if error.kind() != io::ErrorKind::Interrupted => return Some(Err(error)),
            _ => {}
        }
        if ops.now() < self.deadline {
            return None;
        }
        if self.forced {
            return Some(Err(io::Error::new(io::ErrorKind::TimedOut, "terminal child did not exit after SIGKILL")));
        }
        // Keep the cleanup limited to this tab, including the pre-setsid race.
        let _ = ops.signal(-self.group, 9);
        let _ = ops.signal(pid, 9);
        self.forced = true;
        self.deadline = ops.now() + GRACE;
        None
    }
}

/// `step` each session, and forget those that are over.
pub fn step_all(closing: &mut Vec<Closing>) {
    closing.retain_mut(|session| match session.step(&mut Posix) {
        None => true,
        Some(result) => {
            if let Err(error) = result {
                eprintln!("[bterm] close tab: {error}");
            }
            false
        }
    });
}
