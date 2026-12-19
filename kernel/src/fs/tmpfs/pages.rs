//! A regular file's bytes: page frames by file page, in runs of `RUN` pages
//! sorted by position. A page without a frame is a hole. The bytes of a frame
//! past the end of the file are kept clear.
use crate::fs::errno::Errno;
use crate::memory::file_map::GenFrame;
use crate::syscall::errno::ENOMEM;
use alloc::vec::Vec;

pub(super) const PAGE: u64 = 4096;
const RUN: u64 = 32;

struct Run {
    at: u64,
    pages: Vec<Option<GenFrame>>,
}

#[derive(Default)]
pub(super) struct Pages {
    runs: Vec<Run>,
    count: u64,
}

impl Pages {
    /// Frames the file holds.
    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn get(&self, page: u64) -> Option<&GenFrame> {
        let at = self.runs.binary_search_by_key(&(page / RUN), |run| run.at).ok()?;
        self.runs[at].pages[(page % RUN) as usize].as_ref()
    }

    pub fn get_mut(&mut self, page: u64) -> Option<&mut GenFrame> {
        let at = self.runs.binary_search_by_key(&(page / RUN), |run| run.at).ok()?;
        self.runs[at].pages[(page % RUN) as usize].as_mut()
    }

    /// Give `page` a zeroed frame unless it has one.
    pub fn allocate(&mut self, page: u64) -> Result<(), Errno> {
        let no_memory = |_| Errno(ENOMEM);
        let at = match self.runs.binary_search_by_key(&(page / RUN), |run| run.at) {
            Ok(at) => at,
            Err(at) => {
                let mut pages = Vec::new();
                pages.try_reserve_exact(RUN as usize).map_err(no_memory)?;
                pages.resize_with(RUN as usize, || None);
                self.runs.try_reserve(1).map_err(no_memory)?;
                self.runs.insert(at, Run { at: page / RUN, pages });
                at
            }
        };
        let slot = &mut self.runs[at].pages[(page % RUN) as usize];
        if slot.is_none() {
            *slot = Some(GenFrame::zeroed()?);
            self.count += 1;
        }
        Ok(())
    }

    /// Make pages `[first, last)` holes.
    pub fn free(&mut self, first: u64, last: u64) {
        let from = self.runs.partition_point(|run| (run.at + 1) * RUN <= first);
        for run in &mut self.runs[from..] {
            let base = run.at * RUN;
            if base >= last {
                break;
            }
            let low = first.saturating_sub(base) as usize;
            let high = (last - base).min(RUN) as usize;
            for slot in &mut run.pages[low..high] {
                self.count -= u64::from(slot.take().is_some());
            }
        }
        self.runs.retain(|run| run.pages.iter().any(Option::is_some));
    }

    /// Cut the file to `size` bytes, zeroing what is left of its last page.
    pub fn truncate(&mut self, size: u64) {
        self.free(size.div_ceil(PAGE), u64::MAX);
        if size % PAGE != 0 {
            if let Some(frame) = self.get_mut(size / PAGE) {
                frame.bytes_mut()[(size % PAGE) as usize..].fill(0);
            }
        }
    }

    /// Copy the bytes at `offset`, a range within the file, to `out`.
    pub fn read(&self, offset: u64, out: &mut [u8]) {
        for (page, within, part) in parts(offset, out.len()) {
            let target = &mut out[part];
            match self.get(page) {
                Some(frame) => target.copy_from_slice(&frame.bytes()[within..within + target.len()]),
                None => target.fill(0),
            }
        }
    }

    /// Copy `bytes` to `offset`, after `allocate` for the pages there.
    pub fn write(&mut self, offset: u64, bytes: &[u8]) {
        for (page, within, part) in parts(offset, bytes.len()) {
            let source = &bytes[part];
            if let Some(frame) = self.get_mut(page) {
                frame.bytes_mut()[within..within + source.len()].copy_from_slice(source);
            }
        }
    }

    /// Clear `length` bytes at `offset`. Holes there stay holes.
    pub fn zero(&mut self, offset: u64, length: u64) {
        let end = offset + length;
        for page in offset / PAGE..end.div_ceil(PAGE) {
            if let Some(frame) = self.get_mut(page) {
                let low = offset.max(page * PAGE) - page * PAGE;
                let high = end.min((page + 1) * PAGE) - page * PAGE;
                frame.bytes_mut()[low as usize..high as usize].fill(0);
            }
        }
    }

    /// The first page at or after `page` that has a frame, or that is a hole.
    pub fn next(&self, mut page: u64, data: bool) -> Option<u64> {
        if !data {
            while self.get(page).is_some() {
                page += 1;
            }
            return Some(page);
        }
        let from = self.runs.partition_point(|run| (run.at + 1) * RUN <= page);
        self.runs[from..].iter().find_map(|run| {
            let skip = page.saturating_sub(run.at * RUN) as usize;
            let at = run.pages.iter().skip(skip).position(Option::is_some)?;
            Some(run.at * RUN + (skip + at) as u64)
        })
    }
}

/// `length` bytes at `offset` as (page, offset within it, range of the bytes).
fn parts(offset: u64, length: usize) -> impl Iterator<Item = (u64, usize, core::ops::Range<usize>)> {
    let mut done = 0;
    core::iter::from_fn(move || {
        if done == length {
            return None;
        }
        let at = offset + done as u64;
        let within = (at % PAGE) as usize;
        let part = (PAGE as usize - within).min(length - done);
        let range = done..done + part;
        done += part;
        Some((at / PAGE, within, range))
    })
}
