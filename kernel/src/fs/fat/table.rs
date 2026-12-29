//! The file allocation table (Microsoft FAT Specification, section 4), and the
//! clusters of a file or directory that it names.
//!
//! A table is a stranger's, and may lead anywhere: a link is followed only to a
//! cluster that is there, and a chain only as far as its file reaches.

use super::disk::{buffer, no_memory, Disk, Pages};
use super::shape::{long, Shape, Width};
use crate::fs::errno::Errno;
use alloc::vec::Vec;

/// What a table says of a cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Free,
    Next(u32),
    End,
    /// A bad cluster, or a number that no cluster has.
    Broken,
}

const END: u32 = 0x0fff_ffff;

/// A filesystem's device with its tables.
pub struct Volume {
    pub disk: Disk,
    pub shape: Shape,
    pub pages: Pages,
    /// The free clusters, once they were counted.
    free: Option<u32>,
    /// Where the next search for a free cluster starts.
    next: u32,
}

/// Clusters that lie one behind the other.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    /// How many clusters of the file come before.
    index: u32,
    cluster: u32,
    count: u32,
}

/// The clusters of a file or a directory, as far as they were followed.
#[derive(Default)]
pub struct Chain {
    runs: Vec<Run>,
    count: u32,
    /// The first cluster behind those that the file needs.
    rest: Option<u32>,
    /// It ends before the file does.
    pub broken: bool,
}

impl Chain {
    pub fn count(&self) -> u32 {
        self.count
    }

    pub fn first(&self) -> u32 {
        self.runs.first().map_or(self.rest.unwrap_or(0), |run| run.cluster)
    }

    fn last(&self) -> Option<u32> {
        self.runs.last().map(|run| run.cluster + (run.count - 1))
    }

    fn has(&self, cluster: u32) -> bool {
        self.runs.iter().any(|run| (run.cluster..run.cluster + run.count).contains(&cluster))
    }

    fn push(&mut self, cluster: u32, count: u32) -> Result<(), Errno> {
        match self.runs.last_mut() {
            Some(run) if run.cluster + run.count == cluster => run.count += count,
            _ => {
                self.runs.try_reserve(1).map_err(no_memory)?;
                self.runs.push(Run { index: self.count, cluster, count });
            }
        }
        self.count += count;
        Ok(())
    }

    /// Where byte `at` of the file is, and how many bytes from it on lie
    /// together.
    pub fn place(&self, shape: &Shape, at: u64) -> Option<(u64, u64)> {
        let size = shape.cluster as u64;
        let index = u32::try_from(at / size).ok().filter(|index| *index < self.count)?;
        let run = self.runs[self.runs.partition_point(|run| run.index <= index) - 1];
        let within = (index - run.index) as u64 * size + at % size;
        Some((shape.place(run.cluster) + within, run.count as u64 * size - within))
    }
}

impl Volume {
    pub fn new(disk: Disk) -> Result<Self, Errno> {
        let shape = Shape::read(&disk)?;
        let mut volume = Self { disk, shape, pages: Pages::new(), free: None, next: 2 };
        if let Some(info) = volume.info()? {
            // Advice, which is taken where it cannot do harm.
            volume.next = Some(long(&info, 492)).filter(|next| shape.is_cluster(*next)).unwrap_or(2);
        }
        Ok(volume)
    }

    /// The FSInfo sector, if there is one.
    fn info(&mut self) -> Result<Option<[u8; 512]>, Errno> {
        let Some(at) = self.shape.info else { return Ok(None) };
        let info = self.pages.get::<512>(&self.disk, &self.shape, at)?;
        let signed = long(&info, 0) == 0x4161_5252 && long(&info, 484) == 0x6141_7272 && long(&info, 508) == 0xaa55_0000;
        Ok(signed.then_some(info))
    }

    /// Put every change on the disk, but not yet through its own cache.
    pub fn write_back(&mut self) -> Result<(), Errno> {
        if let (Some(at), Some(_)) = (self.shape.info, self.info()?) {
            if let Some(free) = self.free {
                self.pages.put(&self.disk, &self.shape, at + 488, &free.to_le_bytes())?;
                self.pages.put(&self.disk, &self.shape, at + 492, &self.next.to_le_bytes())?;
            }
        }
        self.pages.flush(&self.disk, &self.shape)
    }

    /// The value of entry `number`, and the bytes around it that are not its.
    fn raw(&mut self, number: u32) -> Result<u32, Errno> {
        let at = self.shape.entry(number);
        let (disk, shape) = (&self.disk, &self.shape);
        Ok(match shape.width {
            Width::Fat12 => {
                // An entry can lie in two sectors.
                let [low] = self.pages.get::<1>(disk, shape, at)?;
                let [high] = self.pages.get::<1>(disk, shape, at + 1)?;
                u16::from_le_bytes([low, high]).into()
            }
            Width::Fat16 => u16::from_le_bytes(self.pages.get::<2>(disk, shape, at)?).into(),
            Width::Fat32 => u32::from_le_bytes(self.pages.get::<4>(disk, shape, at)?),
        })
    }

    pub fn link(&mut self, number: u32) -> Result<Link, Errno> {
        if !self.shape.is_cluster(number) {
            return Ok(Link::Broken);
        }
        let raw = self.raw(number)?;
        let (value, end) = match self.shape.width {
            Width::Fat12 => (if number & 1 != 0 { raw >> 4 } else { raw & 0xfff }, 0xff8),
            Width::Fat16 => (raw, 0xfff8),
            Width::Fat32 => (raw & END, 0x0fff_fff8),
        };
        Ok(match value {
            0 => Link::Free,
            next if self.shape.is_cluster(next) => Link::Next(next),
            value if value >= end => Link::End,
            _ => Link::Broken,
        })
    }

    /// `value` is a cluster, 0, or `END`.
    fn set(&mut self, number: u32, value: u32) -> Result<(), Errno> {
        let at = self.shape.entry(number);
        let raw = self.raw(number)?;
        let (disk, shape) = (&self.disk, &self.shape);
        match shape.width {
            Width::Fat12 => {
                let value = if number & 1 != 0 { raw & 0xf | value << 4 } else { raw & 0xf000 | value & 0xfff };
                let [low, high, ..] = value.to_le_bytes();
                self.pages.put(disk, shape, at, &[low])?;
                self.pages.put(disk, shape, at + 1, &[high])
            }
            Width::Fat16 => self.pages.put(disk, shape, at, &(value as u16).to_le_bytes()),
            // The high four bits are not ours.
            Width::Fat32 => self.pages.put(disk, shape, at, &(raw & !END | value & END).to_le_bytes()),
        }
    }

    /// How many clusters are free. The count that FAT32 keeps is not believed
    /// (section 5: "advisory only"), and the others have none.
    pub fn free(&mut self) -> Result<u32, Errno> {
        if let Some(free) = self.free {
            return Ok(free);
        }
        self.pages.flush(&self.disk, &self.shape)?;
        let mut free = 0;
        if self.shape.width == Width::Fat12 {
            for number in 2..self.shape.clusters + 2 {
                free += (self.link(number)? == Link::Free) as u32;
            }
        } else {
            // Past the pages, which these would only push out.
            let size = if self.shape.width == Width::Fat16 { 2 } else { 4 };
            let mut bytes = buffer(super::disk::PIECE)?;
            let mut number = 2;
            while number < self.shape.clusters + 2 {
                let count = (self.shape.clusters + 2 - number).min((bytes.len() / size) as u32);
                let bytes = &mut bytes[..count as usize * size];
                self.disk.read(self.shape.entry(number), bytes)?;
                free += match size {
                    2 => bytes.chunks_exact(2).filter(|entry| **entry == [0, 0]).count(),
                    _ => bytes.chunks_exact(4).filter(|entry| long(entry, 0) & END == 0).count(),
                } as u32;
                number += count;
            }
        }
        self.free = Some(free);
        Ok(free)
    }

    /// The clusters from `first` on, which `need` bytes take.
    pub fn chain(&mut self, first: u32, need: u64) -> Result<Chain, Errno> {
        let need = need.div_ceil(self.shape.cluster as u64);
        let mut chain = Chain::default();
        let mut next = if first == 0 { Link::End } else { Link::Next(first) };
        while let Link::Next(cluster) = next {
            if !self.shape.is_cluster(cluster) {
                next = Link::Broken;
                break;
            }
            if chain.count as u64 == need {
                chain.rest = Some(cluster);
                return Ok(chain);
            }
            next = self.link(cluster)?;
            if next == Link::Free || chain.count == self.shape.clusters {
                next = Link::Broken;
                break;
            }
            chain.push(cluster, 1)?;
        }
        chain.broken = (chain.count as u64) < need || next != Link::End;
        Ok(chain)
    }

    /// The clusters of a directory, whose length nothing else says: at most as
    /// many as a directory can have (section 6.4).
    pub fn directory(&mut self, first: u32) -> Result<Chain, Errno> {
        let mut chain = self.chain(first, super::dir::LONGEST)?;
        chain.broken = chain.count == 0;
        Ok(chain)
    }

    /// Before a chain grows: give back what another system reserved behind the
    /// end of the file, so that the last cluster is the last.
    fn trim(&mut self, chain: &mut Chain) -> Result<(), Errno> {
        let Some(rest) = chain.rest else { return Ok(()) };
        if let Some(last) = chain.last() {
            self.set(last, END)?;
        }
        chain.rest = None;
        self.release(rest, chain)
    }

    /// Give back the clusters from `first` on, but none of `keep`'s.
    fn release(&mut self, first: u32, keep: &Chain) -> Result<(), Errno> {
        let mut next = Link::Next(first);
        // Every step takes one away, so a ring comes to an end too.
        while let Link::Next(cluster) = next {
            if keep.has(cluster) {
                break;
            }
            next = self.link(cluster)?;
            if next == Link::Free {
                break;
            }
            self.set(cluster, 0)?;
            self.pages.forget(self.shape.place(cluster), self.shape.cluster as u64);
            if let Some(free) = &mut self.free {
                *free += 1;
            }
        }
        Ok(())
    }

    /// Make a chain `count` clusters long, or as long as the free ones allow.
    pub fn grow(&mut self, chain: &mut Chain, count: u32) -> Result<(), Errno> {
        self.trim(chain)?;
        while chain.count < count {
            let last = chain.last();
            let Some((first, got)) = self.take(last, count - chain.count)? else { break };
            if let Err(error) = chain.push(first, got) {
                self.release(first, chain)?;
                return Err(error);
            }
            if let Some(last) = last {
                self.set(last, first)?;
            }
        }
        Ok(())
    }

    /// Take at most `want` free clusters that lie together, behind `last` if
    /// that is possible, and link them. None if none is free.
    fn take(&mut self, last: Option<u32>, want: u32) -> Result<Option<(u32, u32)>, Errno> {
        if self.free()? == 0 {
            return Ok(None);
        }
        let end = self.shape.clusters + 2;
        let start = match last.map(|last| last + 1) {
            Some(behind) if self.link(behind)? == Link::Free => behind,
            _ => self.next,
        };
        let mut first = start;
        while self.link(first)? != Link::Free {
            first = if first + 1 == end { 2 } else { first + 1 };
            if first == start {
                // The count was wrong: another program wrote to the disk.
                self.free = Some(0);
                return Ok(None);
            }
        }
        let mut count = 1;
        while count < want && first + count < end && self.link(first + count)? == Link::Free {
            count += 1;
        }
        for cluster in first..first + count {
            let next = if cluster + 1 == first + count { END } else { cluster + 1 };
            self.set(cluster, next)?;
        }
        self.free = self.free.map(|free| free.saturating_sub(count));
        self.next = if first + count == end { 2 } else { first + count };
        Ok(Some((first, count)))
    }

    /// Keep the first `count` clusters.
    pub fn cut(&mut self, chain: &mut Chain, count: u32) -> Result<(), Errno> {
        self.trim(chain)?;
        if count >= chain.count {
            return Ok(());
        }
        let run = chain.runs.partition_point(|run| run.index < count);
        let index = chain.runs.get(run).map_or(chain.count, |run| run.index);
        // The first cluster that goes is in the run before, or starts this one.
        let gone = if index == count {
            chain.runs[run].cluster
        } else {
            let run = &chain.runs[run - 1];
            run.cluster + (count - run.index)
        };
        chain.runs.truncate(run);
        if let Some(run) = chain.runs.last_mut() {
            run.count = run.count.min(count - run.index);
        }
        chain.count = count;
        if let Some(last) = chain.last() {
            self.set(last, END)?;
        }
        self.release(gone, chain)
    }

    /// Whether the filesystem was unmounted when this was written, by the bit
    /// in its first sector that other systems keep, and by Windows' own
    /// (section 4.2).
    pub fn is_clean(&mut self) -> Result<bool, Errno> {
        let [state] = self.pages.get::<1>(&self.disk, &self.shape, self.shape.state)?;
        let shut = match self.shape.width {
            Width::Fat12 => true,
            Width::Fat16 => self.raw(1)? & 0x8000 != 0,
            Width::Fat32 => self.raw(1)? & 0x0800_0000 != 0,
        };
        Ok(state & 1 == 0 && shut)
    }

    /// Say on the disk that the filesystem is in use, or no longer.
    pub fn set_clean(&mut self, clean: bool) -> Result<(), Errno> {
        let at = self.shape.state;
        let [state] = self.pages.get::<1>(&self.disk, &self.shape, at)?;
        self.pages.put(&self.disk, &self.shape, at, &[state & !1 | !clean as u8])?;
        let raw = self.raw(1)?;
        let place = self.shape.entry(1);
        match self.shape.width {
            Width::Fat12 => Ok(()),
            Width::Fat16 => {
                let raw = (raw & !0x8000 | (clean as u32) << 15) as u16;
                self.pages.put(&self.disk, &self.shape, place, &raw.to_le_bytes())
            }
            Width::Fat32 => {
                let raw = raw & !0x0800_0000 | (clean as u32) << 27;
                self.pages.put(&self.disk, &self.shape, place, &raw.to_le_bytes())
            }
        }
    }
}
