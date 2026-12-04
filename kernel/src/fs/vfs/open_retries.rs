//! `sys_open_from`'s bound on its own retries, so the syscall returns to
//! signal delivery under namespace contention.

/// The attempts an open makes. A lost create race (`EEXIST` without
/// `O_EXCL`) and a topology change between the walk and `flags_at` both start
/// another attempt; the last attempt acts on its walk without the topology
/// check, and an open whose attempts are spent fails with EAGAIN.
pub struct OpenRetries {
    attempt: u32,
}

impl OpenRetries {
    /// Attempts per open, main's bound.
    pub const ATTEMPTS: u32 = 16;

    pub const fn new() -> Self {
        OpenRetries { attempt: 1 }
    }

    /// The topology moved during this attempt: whether to resolve again
    /// (true, and one attempt is spent) or act on this walk.
    pub fn retry_topology(&mut self, moved: bool) -> bool {
        moved && self.next()
    }

    /// This attempt lost a create race: whether to try again (true, and one
    /// attempt is spent) or fail with EAGAIN.
    pub fn retry_race(&mut self) -> bool {
        self.next()
    }

    fn next(&mut self) -> bool {
        if self.attempt >= Self::ATTEMPTS {
            return false;
        }
        self.attempt += 1;
        true
    }
}
