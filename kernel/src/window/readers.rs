//! One reader per MAP_TREE, shared by its VMA pieces until the last disappears.
//!
//! A reader that maps another account's window only because it holds the compositor claim
//! records that claim's grant. The grant ends with the claim (`end_claim`): from then on a
//! fault on the mapping is refused (`ipc::shmem::resolve_page`), and `mem::revoke_claim`
//! removes the pages it had already faulted in, so the old compositor reads none of the trees
//! the owner writes afterwards (#4279).
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use super::mem::Mem;

/// The next claim's grant. Grants are never reused, even when a claim is given up because
/// its epoch could not be copied out and that epoch is handed out again.
static NEXT_GRANT: AtomicU64 = AtomicU64::new(1);
/// The live claim's grant, 0 while no claim lives. Changed under the registry lock.
static LIVE_GRANT: AtomicU64 = AtomicU64::new(0);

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

    /// The claim grant this mapping depends on (0: none).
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
