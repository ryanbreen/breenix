//! Terminal-owned process-group cleanup through the POSIX C interfaces.
use std::{
    io, thread,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn close(fd: i32) -> i32;
}

/// Hang up the setsid group, close its PTY, and collect the unreaped direct child.
/// A child that ignores HUP gets a bounded grace period before forced cleanup.
pub fn hangup_and_reap(group: i32, child: Option<i32>, master: i32) -> io::Result<Option<i32>> {
    hangup_and_reap_with(&mut Posix, group, child, master)
}

pub(crate) trait SessionOps {
    fn signal(&mut self, target: i32, signal: i32) -> io::Result<()>;
    fn close_master(&mut self, fd: i32) -> io::Result<()>;
    fn reap(&mut self, child: i32) -> io::Result<Option<i32>>;
    fn now(&self) -> Instant;
    fn pause(&mut self);
}

struct Posix;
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
    fn pause(&mut self) {
        thread::sleep(Duration::from_millis(1));
    }
}

pub(crate) fn hangup_and_reap_with(
    ops: &mut impl SessionOps,
    group: i32,
    child: Option<i32>,
    master: i32,
) -> io::Result<Option<i32>> {
    if group <= 1 || child.is_some_and(|pid| pid <= 1) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid terminal session",
        ));
    }
    let hup = match ops.signal(-group, 1) {
        Err(error) if error.raw_os_error() == Some(3) => {
            // Close can race the fork child's setsid. The child is still ours.
            child.map_or(Ok(()), |pid| ops.signal(pid, 1))
        }
        result => result,
    };
    let closed = ops.close_master(master);
    let Some(pid) = child else {
        hup?;
        closed?;
        return Ok(None);
    };
    let mut deadline = ops.now() + Duration::from_secs(10);
    let mut forced = false;
    let status = loop {
        match ops.reap(pid) {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
        if ops.now() >= deadline {
            if forced {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "terminal child did not exit after SIGKILL",
                ));
            }
            // Keep the cleanup limited to this tab, including the pre-setsid race.
            let _ = ops.signal(-group, 9);
            let _ = ops.signal(pid, 9);
            forced = true;
            deadline = ops.now() + Duration::from_secs(10);
        }
        ops.pause();
    };
    hup?;
    closed?;
    Ok(Some(status))
}
