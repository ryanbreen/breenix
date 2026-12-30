//! One generation's dirty pages for one file: a map from page index to the
//! frame that holds the generation's bytes (docs/plans/e3-page-cache.md
//! 11.1, E3-8). A write through the page cache shares the cache's frame
//! (`insert_shared`); a mapped admission copies into frames of the map's own
//! (`write`). The mount serializes this per-VNode state.
use super::preempt::preemption_point;
use super::format::{RunFill, BLOCK_SIZE};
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

/// The pages of one run at most: the data REF limit (design section 2.4).
const RUN_PAGES: u64 = 256;

/// The stretches of consecutive pages in a dirty map, and the runs they
/// drain as, kept with each page so that a write into a file with many dirty
/// pages does not walk them to price its reservation.
#[derive(Default)]
struct Stretches {
    /// The stretch that changed last, as its first page and its length: a
    /// writer goes on from where it was, whatever else is dirty.
    current: Option<(u64, u64)>,
    /// The others: first page to length.
    others: OrderedMap<u64, u64>,
    runs: u64,
}
impl Stretches {
    /// Room for the pages of a range that starts at `first`, added in order:
    /// they put away the current stretch at most once.
    fn reserve(&mut self, first: u64) -> Result<(), Errno> {
        if self.current.is_some_and(|(start, length)| start + length != first) {
            self.others.reserve_inserts(1).map_err(|_| Errno(ENOMEM))?;
        }
        Ok(())
    }
    /// `page` is new in the map, in the room `reserve` made.
    fn add(&mut self, page: u64) {
        let (start, length) = match self.current {
            Some((start, length)) if start + length == page => (start, length),
            _ => {
                if let Some((start, length)) = self.current.take() {
                    self.others.insert_reserved(start, length);
                }
                let before = self.before(page);
                if let Some((start, _)) = before { self.others.remove(&start); }
                before.unwrap_or((page, 0))
            }
        };
        let after = self.others.remove(&(page + 1)).unwrap_or(0);
        let joined = length + 1 + after;
        self.runs = self.runs - length.div_ceil(RUN_PAGES) - after.div_ceil(RUN_PAGES) + joined.div_ceil(RUN_PAGES);
        self.current = Some((start, joined));
    }
    /// The stretch among `others` that ends right before `page`.
    fn before(&self, page: u64) -> Option<(u64, u64)> {
        self.others.range(..page).next_back().map(|(&start, &length)| (start, length))
            .filter(|(start, length)| start + length == page)
    }
    /// The pages of `[first, last)` that are dirty, and the runs once all are.
    fn with(&self, first: u64, last: u64) -> (u64, u64) {
        if first == last { return (0, self.runs); }
        let (mut dirty, mut runs, mut from, mut to) = (0, self.runs, first, last);
        let near = self.others.range(..first).next_back().into_iter().chain(self.others.range(first..=last));
        for (start, length) in near.map(|(&start, &length)| (start, length)).chain(self.current) {
            #[cfg(test)]
            measurement::visited();
            let end = start + length;
            if start > last || end < first { continue; }
            dirty += end.min(last).saturating_sub(start.max(first));
            runs -= length.div_ceil(RUN_PAGES);
            (from, to) = (from.min(start), to.max(end));
        }
        (dirty, runs + (to - from).div_ceil(RUN_PAGES))
    }
    /// The pages from `kept` on are gone.
    fn truncate(&mut self, kept: u64) {
        let cut = |(start, length): (u64, u64)| (start < kept).then(|| (start, length.min(kept - start)));
        self.current = self.current.and_then(cut);
        self.others.retain(|&start, _| start < kept);
        if let Some((start, length)) = self.others.last_key_value().and_then(|(&start, &length)| cut((start, length))) {
            if let Some(last) = self.others.get_mut(&start) { *last = length; }
        }
        self.runs = self.others.values().chain(self.current.iter().map(|(_, length)| length))
            .map(|length| length.div_ceil(RUN_PAGES)).sum();
    }
    fn clear(&mut self) {
        self.current = None;
        self.others.clear();
        self.runs = 0;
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
    stretches: Stretches,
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
    /// Room for the `count` pages from `first` on, inserted in order, so
    /// `insert_shared` cannot fail.
    pub fn reserve_shares(&mut self, first: u64, count: usize) -> Result<(), Errno> {
        self.stretches.reserve(first)?;
        self.pages.reserve_inserts(count).map_err(|_| Errno(ENOMEM))?;
        self.unlogged.reserve_inserts(count).map_err(|_| Errno(ENOMEM))
    }
    /// Record `frame` as page `index`'s, in room `reserve_shares` made.
    /// Returns whether the page is new to the map.
    pub fn insert_shared(&mut self, index: u64, frame: GenFrame) -> bool {
        self.unlogged.insert_reserved(index);
        let new = self.pages.insert_reserved(index, frame).is_none();
        if new { self.stretches.add(index); }
        new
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
        let (dirty, runs) = self.stretches.with(first, last);
        let new = last - first - dirty;
        (new, self.pages.len() as u64 + new, runs)
    }
    pub fn clear(&mut self) {
        self.pages.clear();
        self.unlogged.clear();
        self.stretches.clear();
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
        self.reserve_shares(first, prepared.len())?;
        for (index, page) in prepared {
            self.insert_shared(index, page);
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
        self.stretches.truncate(kept);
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
    // EOF or `RUN_PAGES`. Pages past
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
            super::format::filled_into(&mut run, length, fill).map_err(|_| Errno(ENOMEM))?;
            write(offset, &run)
        })
    }
    // `write_runs_shared`'s runs, each handed to `write` as its offset, its
    // length and a `fill` that copies the run's frames under their slot locks
    // into the `length` bytes of the `RunFill` it is given: the caller stages
    // the run where its device writes and CRCs read it, with no copy between
    // (rig check 8).
    pub fn stage_runs_shared(
        &self,
        size: u64,
        mut write: impl FnMut(u64, usize, &dyn Fn(&mut RunFill<'_>)) -> Result<(), Errno>,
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
            let limit = remaining.div_ceil(BLOCK_SIZE as u64).min(RUN_PAGES) as usize;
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
                // The run's pages are consecutive from `first`; `out` takes
                // a page from each, the last cut at EOF.
                for (_, page) in map.range(first..) {
                    if out.remaining() == 0 {
                        break;
                    }
                    out.put_with(BLOCK_SIZE, |chunk| page.copy_to_uninit(chunk));
                }
            })?;
        }
        Ok(())
    }
}
