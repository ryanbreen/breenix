//! Page table entries that change their address within one address space, for
//! mremap(2). A moved entry keeps its frame, its frame's reference, its flags
//! (copy-on-write among them), and its custody. The caller holds the mapping
//! lock exclusive and the page-table lock throughout.

use super::*;

/// Pages invalidated one by one after a move. For more, one invalidation of
/// the whole address space costs less.
const FLUSHED_SINGLY: usize = 64;

const PAGE: u64 = 4096;
/// The addresses one last-level table maps.
const WINDOW: u64 = LEAF_CHUNK_PAGES * PAGE;

/// The rest of `address`'s last-level table.
fn left_in_window(address: u64) -> u64 {
    WINDOW - address % WINDOW
}

impl ProcessPageTable {
    /// The last-level table that maps `address`, if there is one.
    fn leaf_table(&self, address: u64) -> Option<PhysAddr> {
        let mut table = self.level_4_frame.start_address();
        for shift in [39, 30, 21] {
            // SAFETY: the walk starts at this address space's root and goes
            // through its present table descriptors, which the lock holds.
            let raw = (unsafe { descriptors(table) })[(address >> shift) as usize % 512].load(Ordering::Relaxed);
            let entry = descriptor_entry(raw);
            let flags = entry.flags();
            if raw == 0 || !flags.contains(PageTableFlags::PRESENT) || flags.contains(PageTableFlags::HUGE_PAGE) {
                return None;
            }
            table = entry.addr();
        }
        Some(table)
    }

    /// Make the tables and custody chunks that the pages present in `from` need
    /// at `to`, so that `move_leaves` and `copy_leaves` cannot fail. The cost
    /// and the tables follow the present pages, not the length: most of a large
    /// reservation may never have been touched.
    pub(crate) fn prepare_move(&mut self, from: core::ops::Range<u64>, to: u64) -> Result<(), &'static str> {
        let mut at = from.start;
        while let Some(page) = self.next_mapped_page_under_mapping_lock(at, from.end) {
            let page = page.start_address().as_u64();
            let new = page - from.start + to;
            self.prepare_user_range(new, new + PAGE)?;
            at = page.saturating_add(left_in_window(new));
        }
        Ok(())
    }

    /// Move the page table entries of `from` to `to`, where no page is present
    /// and `prepare_move` made the tables. The ranges do not overlap. No
    /// translation of the old addresses is left when this returns.
    pub(crate) fn move_leaves(&mut self, from: core::ops::Range<u64>, to: u64) {
        self.assert_not_copying();
        let mut flushed = [0u64; FLUSHED_SINGLY];
        let mut moved = 0;
        let mut at = from.start;
        while at < from.end {
            let new = at - from.start + to;
            let bytes = left_in_window(at).min(left_in_window(new)).min(from.end - at);
            if let Some(old_table) = self.leaf_table(at) {
                let new_table = self.leaf_table(new);
                for offset in (0..bytes).step_by(PAGE as usize) {
                    let (old_page, new_page) = (at + offset, new + offset);
                    let slot = |page: u64| (page / PAGE) as usize % 512;
                    // SAFETY: a last-level table of this address space.
                    let old = &(unsafe { descriptors(old_table) })[slot(old_page)];
                    let raw = old.load(Ordering::Relaxed);
                    if raw == 0 {
                        continue;
                    }
                    let new_table = new_table.expect("prepare_move made this table");
                    let record = self.leaves.remove(old_page).expect("a present page has its custody record");
                    let recorded = self.leaves.insert(LeafRecord { page: new_page, ..record });
                    debug_assert!(recorded, "prepare_move made this chunk");
                    old.store(0, Ordering::Relaxed);
                    // SAFETY: as above.
                    (unsafe { descriptors(new_table) })[slot(new_page)].store(raw, Ordering::Release);
                    if let Some(place) = flushed.get_mut(moved) {
                        *place = old_page;
                    }
                    moved += 1;
                }
            }
            at += bytes;
        }
        // The barrier before the invalidation publishes the new entries too.
        let root = self.level_4_frame.start_address().as_u64();
        match flushed.get(..moved) {
            Some(pages) => crate::memory::tlb::flush_user_pages(root, pages),
            None => crate::memory::tlb::flush_user_all(root),
        }
    }

    /// Map the pages present in `from` at `to` as well, each frame with a
    /// reference more. The tables are there (`prepare_move`).
    pub(crate) fn copy_leaves(&mut self, from: core::ops::Range<u64>, to: u64) {
        let mut at = from.start;
        while let Some(page) = self.next_mapped_page_under_mapping_lock(at, from.end) {
            at = page.start_address().as_u64() + PAGE;
            let Some((frame, flags)) = self.leaf_under_mapping_lock(page) else { continue };
            let new = Page::containing_address(VirtAddr::new(at - PAGE - from.start + to));
            // A frame with as many mappings as its count holds is the one
            // refusal left. The new mapping has no page there then (SIGBUS).
            if self.map_page_as(new, frame, flags, true).is_ok() {
                crate::syscall::memory_common::flush_new_mapping(new.start_address());
            }
        }
    }

    /// Unmap the pages of `range`, whose custody records the caller has checked
    /// (`can_unmap_range`), and give up their frames.
    pub(crate) fn drop_leaves(&mut self, range: core::ops::Range<u64>) {
        let mut leaves = LeafBatch::new();
        let mut at = range.start;
        while let Some(page) = self.next_mapped_page_under_mapping_lock(at, range.end) {
            at = page.start_address().as_u64() + PAGE;
            if let Ok(leaf) = self.unmap_page_deferred(page) {
                leaves.push(leaf);
            }
        }
    }
}
