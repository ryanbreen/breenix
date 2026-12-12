//! An orphan's cache retirement, moved from file_map.rs; breenfs-host-tests'
//! build.rs reads it with file_map.rs.
use super::*;

impl MapState {
    pub(super) fn refresh(&self, inner: &MapInner) {
        self.state.resident.store(
            !inner.pages.is_empty() || !inner.poisoned.is_empty(),
            Ordering::Release,
        );
        self.state.dirty.store(inner.pages.any_dirty(), Ordering::Release);
    }

    /// An unlinked inode with no external handle has no reader or writer left.
    /// Retire its cache independently of disk detachment, including dirty pages
    /// whose contents no observer can recover. The caller holds the mount write
    /// guard and has established that the orphan has no external handles.
    pub(crate) fn discard_unobserved(&self, budget: &mut usize) -> bool {
        let mut inner = self.state.inner.lock();
        if !inner.bindings.is_empty() { return true; }
        let mut count = inner.pages.len().min(*budget);
        *budget -= count;
        inner.pages.retain(|_, _| {
            let keep = count == 0;
            count = count.saturating_sub(1);
            keep
        });
        if inner.pages.is_empty() {
            inner.poisoned = PageVec::new();
            inner.holes = PageVec::new();
        }
        self.refresh(&inner);
        !inner.pages.is_empty()
    }
}
