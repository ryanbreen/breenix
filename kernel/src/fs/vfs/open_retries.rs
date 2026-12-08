//! `sys_open_from`'s bound on its own retries, so the syscall returns to
//! signal delivery under namespace contention.

use crate::fs::errno::Errno;
use crate::syscall::errno::{EEXIST, EROFS};

/// The retries an open makes, in two budgets that do not spend each other.
/// A lost create race (`EEXIST` without `O_EXCL`) retries as main did: 16
/// attempts, then EAGAIN. A topology change between the walk and `flags_at`
/// retries up to `TOPOLOGY` times; after those the attempt acts on its walk
/// without the check, as main's did. So mount churn on its own does not end
/// an open in EAGAIN or take an attempt from a create race (DEV-234(2)).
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

    /// The create after an O_CREAT open's probe (`OpenCache::Probe`, which
    /// read the final name absent without asking the filesystem) failed with
    /// `error`: whether to resolve the name again with a full lookup. EEXIST
    /// says the name exists. EROFS can come from a mount that went read-only
    /// while the create waited, before it looked the name up; an existing
    /// file still opens. Once per open: a retry ends the probe.
    pub fn retry_probe(probe: &mut bool, error: Errno) -> bool {
        matches!(error, Errno(EEXIST | EROFS)) && core::mem::take(probe)
    }
}
