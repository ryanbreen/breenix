//! The order in which a fault on an absent entry of a file mapping looks at
//! the file's cache and takes the frames it needs (docs/plans/e3-page-cache.md
//! 9.2). Core-only: `file_map::resolve_file_page` runs `gather` over its page
//! table and the file's cache, and `tests/private_file_store.rs` runs it over
//! a memory of a few frames.
//!
//! - No frame is taken under the cache's lock. Reclaim only tries that lock,
//!   and the pages left to take can all be of the file that faults.
//! - The cache is looked at first, so an access that no frame can help (past
//!   EOF, or to a page that this fault may not read) takes none.
//! - A page that must be read is read once the fault has its page tables. The
//!   fill also reads pages around it when there are frames for them, and a
//!   mapping keeps those from reclaim: read first, they could take the frame
//!   that the tables need. Without them the fill takes one frame.
//! - The cache page the fault will map is held while the other frames are
//!   taken. Otherwise reclaim could take that page for one of them, the fault
//!   would read it again, and the next try would lose it again, without end.
//! - One fault at a time takes a frame for a Hole of a file. The others try
//!   again, as for a contended cache, so none is out of memory because
//!   another has the last frame on its way to the page both want.

/// What the cache has for the faulting page.
pub(crate) enum CachePageState<End> {
    /// The fault ends here, and needs no frame.
    End(End),
    /// Its bytes must be read, and the fault may do that once it has dropped
    /// its locks.
    Absent,
    /// Its bytes are in a frame.
    Resident,
    /// It reads as 00 and has no frame yet.
    Hole,
}

/// A fault's view of its page table, the file's cache, and the allocator.
pub(crate) trait FaultFrames {
    /// The cache's lock, held until this is dropped.
    type Cache;
    type End;
    /// Try the cache's lock.
    fn lock_cache(&mut self) -> Option<Self::Cache>;
    fn look(&mut self, cache: &mut Self::Cache) -> CachePageState<Self::End>;
    /// Whether an entry for the page can be written without an allocation.
    fn has_tables(&mut self) -> bool;
    /// Whether the fault has all that the Hole `look` found takes.
    fn has_blank(&self) -> bool;
    /// Leave the fill of the absent page `look` found, to run once the fault
    /// has ended this way. The access then runs again.
    fn leave_fill(&mut self, cache: &Self::Cache) -> Self::End;
    /// Keep the resident page `look` found from reclaim until the fault ends.
    fn hold(&mut self, cache: &Self::Cache);
    /// Become the one fault that takes a frame for a Hole of this file, until
    /// the fault ends. False when another is.
    fn claim_hole(&mut self, cache: &Self::Cache) -> bool;
    fn take_tables(&mut self) -> bool;
    fn take_blank(&mut self) -> bool;
    /// Take a frame for a private copy, if there is one: the fault can do
    /// without it (`private_store::map_absent`).
    fn take_copy(&mut self);
    /// The end of a fault whose access runs again.
    fn again(&self) -> Self::End;
    fn out_of_memory(&self) -> Self::End;
}

/// Take what the fault needs. Returns the cache's lock, held since `look`
/// found a page whose frames the fault now has, or the fault's end. `copy`
/// says whether the fault wants a frame for a private copy.
pub(crate) fn gather<F: FaultFrames>(fault: &mut F, copy: bool) -> Result<F::Cache, F::End> {
    let mut wants_copy = copy;
    let mut took_tables = false;
    let mut refused = false;
    loop {
        let Some(mut cache) = fault.lock_cache() else {
            return Err(fault.again());
        };
        let state = fault.look(&mut cache);
        let tables = took_tables || fault.has_tables();
        let hole = match state {
            CachePageState::End(end) => return Err(end),
            CachePageState::Absent if tables => return Err(fault.leave_fill(&cache)),
            CachePageState::Absent => {
                drop(cache);
                if !fault.take_tables() {
                    return Err(fault.out_of_memory());
                }
                took_tables = true;
                continue;
            }
            CachePageState::Resident => false,
            CachePageState::Hole => true,
        };
        let blank = !hole || fault.has_blank();
        if tables && blank && !wants_copy {
            return Ok(cache);
        }
        if !hole {
            fault.hold(&cache);
        } else if refused && !blank {
            // Still a Hole after the allocator refused what it takes.
            return Err(fault.out_of_memory());
        } else if !fault.claim_hole(&cache) {
            return Err(fault.again());
        }
        drop(cache);
        if !tables {
            if !fault.take_tables() {
                return Err(fault.out_of_memory());
            }
            took_tables = true;
        }
        // A refusal looks once more: a write can have filled the Hole with
        // the last frame.
        refused = !blank && !fault.take_blank();
        // Last, as the fault can do without it.
        if wants_copy && !refused {
            fault.take_copy();
            wants_copy = false;
        }
    }
}
