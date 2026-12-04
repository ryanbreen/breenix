//! `sys_open_from`'s bound on its own retries, so the syscall returns to
//! signal delivery under namespace contention.

/// The retries an open makes, in two budgets that do not spend each other.
/// A lost create race (`EEXIST` without `O_EXCL`) retries as main did: 16
/// attempts, then EAGAIN. A topology change between the walk and `flags_at`
/// retries up to `TOPOLOGY` times; after those the attempt acts on its walk
/// without the check, as main's did, so mount churn alone never ends an open
/// in EAGAIN and never takes an attempt from a create race (DEV-234(2)).
pub struct OpenRetries {
    races: u32,
    topology: u32,
}

impl OpenRetries {
    /// Attempts per open against create races, main's bound.
    pub const ATTEMPTS: u32 = 16;
    /// Resolutions again after a topology change, across the whole open.
    pub const TOPOLOGY: u32 = 15;

    pub const fn new() -> Self {
        OpenRetries { races: 1, topology: 0 }
    }

    /// The topology moved during this attempt: whether to resolve again
    /// (true, and one topology retry is spent) or act on this walk.
    pub fn retry_topology(&mut self, moved: bool) -> bool {
        if !moved || self.topology >= Self::TOPOLOGY {
            return false;
        }
        self.topology += 1;
        true
    }

    /// This attempt lost a create race: whether to try again (true, and one
    /// race attempt is spent) or fail with EAGAIN.
    pub fn retry_race(&mut self) -> bool {
        if self.races >= Self::ATTEMPTS {
            return false;
        }
        self.races += 1;
        true
    }
}
