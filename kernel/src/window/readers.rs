//! One reader per MAP_TREE, shared by its VMA pieces until the last disappears.
//!
//! A reader admitted to another account's window only by the compositor claim it holds
//! records that claim's grant (#4279). The grant ends with the claim (`end_claim`): from then on a
//! fault on the mapping is refused (`ipc::shmem::resolve_page`), and `mem::revoke_claim`
//! removes the pages it had already faulted in, so the old compositor cannot read the trees
//! the owner writes afterwards.
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use super::mem::Mem;

/// The next claim's grant. The counter only counts up, so a grant is not reused even when a
/// claim is given up because its epoch could not be copied out and that epoch is handed out
/// again.
static NEXT_GRANT: AtomicU64 = AtomicU64::new(1);
/// The live claim's grant, 0 while no claim lives. Changed under the registry lock.
static LIVE_GRANT: AtomicU64 = AtomicU64::new(0);
/// The newest grant a mapping was made through (`grant_use`), so a claim with no mapping made
/// through it or a later claim ends without a walk of the address spaces.
static USED_GRANT: AtomicU64 = AtomicU64::new(0);

/// A new claim begins: its grant, now live. Registry lock held.
pub fn grant_began() -> u64 {
    let grant = NEXT_GRANT.fetch_add(1, Ordering::Relaxed);
    LIVE_GRANT.store(grant, Ordering::SeqCst);
    grant
}

/// The claim ended: its grant is no longer live. Registry lock held.
pub fn grant_ended() {
    LIVE_GRANT.store(0, Ordering::SeqCst);
}

/// A mapping is about to be made through `grant`. Called before the mapping exists and before
/// its maker checks `grant_live` again, so either `mem::revoke_claim` sees the use or the maker
/// sees the claim ended. Grants only grow, and the newest use is kept: a maker that read an
/// older grant and stores it late does not hide a later claim's use.
pub fn grant_use(grant: u64) {
    USED_GRANT.fetch_max(grant, Ordering::SeqCst);
}

/// Whether a mapping may have been made through `grant`: it, or a later grant, was used.
pub fn grant_used(grant: u64) -> bool {
    grant != 0 && USED_GRANT.load(Ordering::SeqCst) >= grant
}

/// Whether `grant` belongs to the live claim.
pub fn grant_live(grant: u64) -> bool {
    grant != 0 && LIVE_GRANT.load(Ordering::SeqCst) == grant
}

#[derive(Debug)]
pub struct Reader {
    status: Arc<Mem>,
    /// The claim grant this mapping depends on, or 0 when the mapper's own authority (its
    /// window, or root) admitted it.
    grant: u64,
}
impl Reader {
    pub fn attach(status: Arc<Mem>, grant: u64) -> Self {
        status.reader_state().readers.fetch_add(1, Ordering::AcqRel);
        Self { status, grant }
    }

    /// The claim grant this mapping depends on, 0 when it depends on no claim.
    pub fn grant(&self) -> u64 {
        self.grant
    }

    /// Whether the claim this mapping was made through has ended.
    pub fn ended(&self) -> bool {
        self.grant != 0 && !grant_live(self.grant)
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.status.reader_state().readers.fetch_sub(1, Ordering::AcqRel);
    }
}
