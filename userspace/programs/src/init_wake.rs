//! What wakes the service supervisor: the end of a child, a request on its socket, output of a service,
//! or the time of the next thing it has to do.

use std::sync::atomic::{AtomicI32, Ordering};

use libbreenix::io::{self, poll_events::POLLIN, status_flags::{O_CLOEXEC, O_NONBLOCK}, PollFd};
use libbreenix::signal::{self, Sigaction, SA_RESTART, SIGCHLD};
use libbreenix::types::{Fd, OwnedFd};

/// The writing end of the pipe that tells of children.
static CHILD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn child_changed(_: i32) {
    // The pipe never blocks, and a full one says it already.
    let _ = io::write(Fd::from_raw(CHILD.load(Ordering::Relaxed) as u64), &[0]);
}

/// None of these is lost between a pass and the sleep after it: a signal leaves a byte in a pipe, and the
/// rest stays readable until a pass has read it.
pub struct Wake {
    children: OwnedFd,
    fds: Vec<PollFd>,
}

impl Wake {
    pub fn new() -> Result<Self, libbreenix::error::Error> {
        let (read, write) = io::pipe2(O_CLOEXEC | O_NONBLOCK)?;
        CHILD.store(write.raw() as i32, Ordering::Relaxed);
        let mut action = Sigaction::new(child_changed);
        action.flags |= SA_RESTART;
        signal::sigaction(SIGCHLD, Some(&action), None)?;
        Ok(Self { children: OwnedFd::new(read), fds: Vec::new() })
    }

    /// Before a pass: a child that ends from here on ends the next sleep.
    pub fn lower(&mut self) {
        let mut bytes = [0u8; 64];
        while matches!(io::read(self.children.fd(), &mut bytes), Ok(n) if n == bytes.len()) {}
    }

    /// Sleep until a child ends, one of `readable` has something to read, or `at_most_ms` are over.
    /// Whether it ended before that.
    pub fn sleep(&mut self, readable: impl Iterator<Item = i32>, at_most_ms: Option<u64>) -> bool {
        self.fds.clear();
        self.fds.push(PollFd::new(self.children.fd(), POLLIN));
        self.fds.extend(readable.map(|fd| PollFd { fd, events: POLLIN, revents: 0 }));
        let timeout = at_most_ms.map_or(-1, |ms| ms.min(i32::MAX as u64) as i32);
        // A signal ends it early, and what it found is found again by the pass.
        !matches!(io::poll(&mut self.fds, timeout), Ok(0))
    }
}
