//! One generation's dirty pages for one file: a map from page index to the
//! frame that holds the generation's bytes (docs/plans/e3-page-cache.md
//! 11.1, E3-8). A write through the page cache shares the cache's frame
//! (`insert_shared`); a mapped admission copies into frames of the map's own
//! (`write`). The mount serializes this per-VNode state.
use super::preempt::preemption_point;
use super::format::BLOCK_SIZE;
use crate::{
    fs::errno::Errno,
    memory::file_map::GenFrame,
    syscall::errno::{EIO, ENOMEM},
};
use super::ordered::{OrderedMap, OrderedSet};
use alloc::vec::Vec;

#[cfg(test)]
pub mod measurement {
    extern crate std;
    std::thread_local! {
        static VISITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static INDEXES: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static DRAINED: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    }
    pub fn take_visits() -> u64 {
        VISITS.with(|count| count.replace(0))
    }
    pub(super) fn visited() {
        VISITS.with(|count| count.set(count.get() + 1));
    }
    pub(super) fn indexed() { INDEXES.with(|n| n.set(n.get() + 1)); }
    pub(super) fn drained() { DRAINED.with(|n| n.set(n.get() + 1)); }
    pub fn take_work() -> [u64; 3] {
        [take_visits(), INDEXES.with(|n| n.replace(0)), DRAINED.with(|n| n.replace(0))]
    }
}

// A frozen generation's frames do not change while its preparation drains
// them (E24 coordinator 597/601(2)): a write in a later generation gives the
// frozen one a copy before it changes a frame they share (11.2).
#[derive(Default)]
pub struct DirtyPages {
    pages: OrderedMap<u64, GenFrame>,
    // BreenFS v2 (design 3.2): pages changed since the last journal entry.
    unlogged: OrderedSet<u64>,
}
impl DirtyPages {
    /// The pages changed since the last journal entry, in page order.
    pub fn unlogged(&self) -> impl Iterator<Item = u64> + '_ {
        self.unlogged.iter().copied()
    }
    pub fn has_unlogged(&self) -> bool {
        !self.unlogged.is_empty()
    }
    /// A journal entry now holds the bytes of each of these pages.
    pub fn logged(&mut self) {
        self.unlogged.clear();
    }
    pub fn bytes(&self) -> u64 {
        self.pages.len() as u64 * BLOCK_SIZE as u64
    }
    pub fn get(&self, page: u64) -> Option<&[u8]> {
        self.pages.get(&page).map(GenFrame::bytes)
    }
    /// The generation's frame for `page`.
    pub fn frame(&self, page: u64) -> Option<&GenFrame> {
        self.pages.get(&page)
    }
    /// Each page and the frame that holds its bytes, in page order.
    pub fn frames(&self) -> impl Iterator<Item = (u64, &GenFrame)> + '_ {
        self.pages.iter().map(|(&index, frame)| (index, frame))
    }
    /// Room for `count` more pages, so `insert_shared` cannot fail.
    pub fn reserve_shares(&mut self, count: usize) -> Result<(), Errno> {
        self.pages.reserve_inserts(count).map_err(|_| Errno(ENOMEM))?;
        self.unlogged.reserve_inserts(count).map_err(|_| Errno(ENOMEM))
    }
    /// Record `frame` as page `index`'s, in room `reserve_shares` made.
    /// Returns whether the page is new to the map.
    pub fn insert_shared(&mut self, index: u64, frame: GenFrame) -> bool {
        self.unlogged.insert_reserved(index);
        self.pages.insert_reserved(index, frame).is_none()
    }
    pub fn indexes(&self) -> impl Iterator<Item = u64> + '_ {
        #[cfg(test)]
        { self.pages.keys().copied().inspect(|_| measurement::indexed()) }
        #[cfg(not(test))]
        self.pages.keys().copied()
    }
    /// Project write_runs after admission, without changing pages. Adjacent
    /// writes share the eventual run and its metadata reservation.
    pub fn reservation_runs(&self, offset: u64, length: usize) -> (u64, u64, u64) {
        let first = offset / BLOCK_SIZE as u64;
        let last = if length == 0 { first } else {
            (offset + length as u64).div_ceil(BLOCK_SIZE as u64)
        };
        let old_pages = self.pages.len() as u64;
        let incoming_pages = last - first;
        let Some((&old_first, _)) = self.pages.first_key_value() else {
            return (incoming_pages, incoming_pages, incoming_pages.div_ceil(256));
        };
        let old_end = self.pages.last_key_value().unwrap().0 + 1;
        // Equal span and entry count identify a contiguous dirty range.
        // Project this union from its endpoints, rather than walking the growing
        // map for each small sequential write (#3040).
        if old_end - old_first == old_pages {
            if incoming_pages == 0 {
                return (0, old_pages, old_pages.div_ceil(256));
            }
            let overlap = old_end.min(last).saturating_sub(old_first.max(first));
            let added = incoming_pages - overlap;
            let pages = old_pages + added;
            let runs = if last < old_first || first > old_end {
                old_pages.div_ceil(256) + incoming_pages.div_ceil(256)
            } else {
                pages.div_ceil(256)
            };
            return (added, pages, runs);
        }
        let mut old = self.indexes().peekable();
        let mut incoming = (first..last).peekable();
        let mut pages = 0;
        let mut runs = 0;
        let mut previous = None;
        let mut run_pages = 0;
        loop {
            let index = match (old.peek(), incoming.peek()) {
                (Some(&a), Some(&b)) => a.min(b),
                (Some(&a), None) | (None, Some(&a)) => a,
                (None, None) => break,
            };
            #[cfg(test)]
            measurement::visited();
            if old.peek() == Some(&index) { old.next(); }
            if incoming.peek() == Some(&index) { incoming.next(); }
            if previous != Some(index) || run_pages == 256 {
                runs += 1;
                run_pages = 0;
            }
            pages += 1;
            run_pages += 1;
            previous = Some(index + 1);
        }
        (pages - self.pages.len() as u64, pages, runs)
    }
    pub fn clear(&mut self) {
        self.pages.clear();
        self.unlogged.clear();
    }
    // Prepare the touched pages, and the map's room for them, before
    // publishing any of them. Read and allocation failures leave the previous
    // dirty bytes intact, including partial-page overwrites.
    pub fn write(
        &mut self,
        offset: u64,
        bytes: &[u8],
        mut read: impl FnMut(u64, &mut [u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let first = offset / BLOCK_SIZE as u64;
        let end = (offset + bytes.len() as u64).div_ceil(BLOCK_SIZE as u64);
        let mut prepared = Vec::new();
        prepared.try_reserve_exact(end.saturating_sub(first) as usize).map_err(|_| Errno(ENOMEM))?;
        let mut done = 0;
        while done < bytes.len() {
            let pos = offset + done as u64;
            let index = pos / BLOCK_SIZE as u64;
            let within = (pos % BLOCK_SIZE as u64) as usize;
            let take = (bytes.len() - done).min(BLOCK_SIZE - within);
            let mut frame = GenFrame::zeroed()?;
            let page = frame.bytes_mut();
            if within != 0 || take != BLOCK_SIZE {
                if let Some(old) = self.get(index) {
                    page.copy_from_slice(old);
                } else {
                    read(index * BLOCK_SIZE as u64, page)?;
                }
            }
            page[within..within + take].copy_from_slice(&bytes[done..done + take]);
            prepared.push((index, frame));
            done += take;
        }
        // Bulk append rebuilds the existing index even for a one-page write
        // (#3040). Insert the prepared pages into the retained index instead.
        self.pages.reserve_inserts(prepared.len()).map_err(|_| Errno(ENOMEM))?;
        self.unlogged.reserve_inserts(prepared.len()).map_err(|_| Errno(ENOMEM))?;
        for (index, page) in prepared {
            self.unlogged.insert_reserved(index);
            self.pages.insert_reserved(index, page);
        }
        Ok(())
    }
    /// Drop the pages at and past the page that holds byte `size`'s page
    /// end: a shrink to `size`. The new last page, when the shrink keeps part
    /// of it, is the caller's to record (through the page cache).
    pub fn truncate(&mut self, size: u64) {
        let kept = size.div_ceil(BLOCK_SIZE as u64);
        self.pages.retain(|&page, _| page < kept);
        self.unlogged.retain(|&page| page < kept);
    }
    // Move source pages into the transaction's private extents, then drop
    // them, so the dirty map and the transaction do not both hold the
    // generation's data (E24 ledger 309, C3).
    pub fn write_runs(
        &mut self,
        size: u64,
        write: impl FnMut(u64, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let result = self.write_runs_shared(size, write);
        self.clear();
        result
    }
    // Write the pages as runs, leaving them in place. Runs stop at a hole,
    // EOF or 256 blocks (the data REF limit in design section 2.4). Pages past
    // EOF are not written. A frozen generation's preparation drains its pages
    // this way: readers keep them until install, and a refused preparation
    // drains the same pages again (DEV-88(3)). Each run is copied out of its
    // frames under their slot locks first, so its device writes and CRCs come
    // from one copy of the generation's bytes (docs/plans/e3-page-cache.md
    // 6.3, 11.3).
    pub fn write_runs_shared(
        &self,
        size: u64,
        mut write: impl FnMut(u64, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let mut run: Vec<u8> = Vec::new();
        self.stage_runs_shared(size, |offset, length, fill| {
            if length > run.len() {
                run.try_reserve_exact(length - run.len()).map_err(|_| Errno(ENOMEM))?;
                run.resize(length, 0);
            }
            // SAFETY: `u8` and `MaybeUninit<u8>` share a layout, and `fill`
            // writes only initialized bytes.
            fill(unsafe { &mut *(&mut run[..length] as *mut [u8] as *mut [core::mem::MaybeUninit<u8>]) });
            write(offset, &run[..length])
        })
    }
    // `write_runs_shared`'s runs, each handed to `write` as its offset, its
    // length and a `fill` that copies the run's frames under their slot locks
    // into the `length` bytes it is given: the caller stages the run where
    // its device writes and CRCs read it, with no copy between (rig check 8).
    pub fn stage_runs_shared(
        &self,
        size: u64,
        mut write: impl FnMut(u64, usize, &dyn Fn(&mut [core::mem::MaybeUninit<u8>])) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let mut pages = self.pages.iter();
        while let Some((&first, _)) = pages.next() {
            preemption_point();
            #[cfg(test)]
            measurement::drained();
            let offset = first * BLOCK_SIZE as u64;
            if offset >= size {
                break;
            }
            let remaining = size - offset;
            let limit = remaining.div_ceil(BLOCK_SIZE as u64).min(256) as usize;
            let following = self.pages.range(first + 1..).map(|(&index, _)| index)
                .zip(first + 1..)
                .take(limit - 1)
                .take_while(|(index, next)| index == next)
                .count();
            for _ in 0..following {
                if pages.next().is_none() {
                    return Err(Errno(EIO));
                }
                #[cfg(test)]
                measurement::drained();
            }
            let bytes = (following + 1) * BLOCK_SIZE;
            let length = remaining.min(bytes as u64) as usize;
            let map = &self.pages;
            write(offset, length, &|out| {
                // The run's pages are consecutive from `first`; `out` has a
                // chunk for each, the last cut at EOF.
                for ((_, page), chunk) in map.range(first..).zip(out.chunks_mut(BLOCK_SIZE)) {
                    page.copy_to_uninit(chunk);
                }
            })?;
        }
        Ok(())
    }
}
