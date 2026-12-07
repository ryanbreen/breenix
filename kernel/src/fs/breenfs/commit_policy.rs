//! Pure transaction-close policy from breenfs design section 2.5.
//!
//! The dirty data a generation may gather is no longer a fixed budget: it is
//! relative to RAM (docs/plans/e3-page-cache.md 11.4), and the mount's
//! admission decides when it has passed its share of `background`.
pub const COMMIT_INTERVAL_NS: u64 = 5_000_000_000;

pub struct CommitPolicy {
    opened_ns: u64,
}
impl CommitPolicy {
    pub fn new(opened_ns: u64) -> Self {
        Self { opened_ns }
    }
    pub fn deadline(&self) -> u64 {
        self.opened_ns.saturating_add(COMMIT_INTERVAL_NS)
    }
    /// Whether the open generation freezes now: its interval passed, its
    /// dirty pages passed the mount's share of `background`, an fsync asked,
    /// reservation or dirty pressure asked, or the orphans only a checkpoint
    /// reclaims reached their backlog.
    pub fn due(&self, now_ns: u64, background: bool, fsync: bool, pressure: bool, orphans: bool) -> bool {
        now_ns >= self.deadline() || background || fsync || pressure || orphans
    }
}
