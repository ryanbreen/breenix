//! A fault on an absent page of a file mapping whose page is resident in the
//! cache (docs/plans/phase3-gap-plan-20261201.md section 19). Core-only:
//! `file_map::resolve_file_page` runs `map_absent` over its page table and
//! the file's cache, and `tests/private_file_store.rs` drives the same
//! sequence through a page table and frame pool that count each step.
//!
//! The cache page itself is mapped read-only, with fault-around's read-only
//! neighbours. In a private writable mapping those entries are
//! copy-on-write, so a store through one faults again and breaks it: a
//! valid entry changes frame, which needs break-before-make.

/// What a fault on an absent, resident page of a file mapping maps.
pub(crate) trait AbsentTable {
    type Frame: Copy;
    /// Map the cache's frame at the faulting page with the mapping's
    /// read-only (for a private writable mapping, copy-on-write) or shared
    /// flags. False when the table refused.
    fn install_resident(&mut self) -> bool;
    /// Fault-around's read-only neighbours of the faulting page.
    fn around(&mut self);
    /// A private frame holding a copy of the cache page, synced for
    /// execution when the mapping is executable; empty when the allocator is out of frames.
    fn copy_resident(&mut self) -> Option<Self::Frame>;
    /// Map `copy` at the faulting page, writable and private. False when the
    /// table refused.
    fn install_copy(&mut self, copy: Self::Frame) -> bool;
    /// Return a copy no entry took.
    fn give_back(&mut self, copy: Self::Frame);
}

/// Whether a fault maps a private copy at once: a store to a page of a
/// private writable mapping.
pub(crate) fn copies_at_once(shared: bool, writable: bool, store: bool) -> bool {
    let _ = (shared, writable, store);
    false
}

/// Map the faulting page: true when the access may run again. With
/// `copy_now`, a private copy goes in writable, and no read-only entry for
/// the page or its neighbours; without a frame for the copy, the cache page
/// goes in read-only as for any other fault.
pub(crate) fn map_absent<T: AbsentTable>(table: &mut T, copy_now: bool) -> bool {
    if copy_now {
        if let Some(copy) = table.copy_resident() {
            if table.install_copy(copy) {
                return true;
            }
            table.give_back(copy);
            return false;
        }
    }
    if !table.install_resident() {
        return false;
    }
    table.around();
    true
}
