//! The file allocation table (Microsoft FAT Specification, section 4), the
//! clusters of a file or directory that it names, and the order in which
//! changes reach the disk (`Volume::commit`).
//!
//! A table is a stranger's, and may lead anywhere. A link is followed only to a
//! cluster that is there, and a chain is followed to its end when it is first
//! used, so that one that comes back to itself is known as damaged. A cluster
//! that is in the chains of two files cannot be known without reading every
//! chain: that is fsck.fat's work.

use super::disk::{buffer, no_memory, Disk, Gone, Pages};
use super::shape::{long, Shape, Width};
use crate::fs::errno::Errno;
use crate::syscall::errno::EIO;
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
/// What of a commit may wait in memory before one is made, in list entries.
const WAITING: usize = 2048;
/// The runs that are kept of one chain. Of a longer list every second one goes,
/// and the table is read again between those that stay.
const RUNS: usize = 1 << 14;

/// A filesystem's device with its tables.
///
/// The pages of the tables hold only what may reach the disk at any time: new
/// chains that nothing on the disk leads to yet. Everything else that changes
/// a table waits in a list for its place in `commit`.
pub struct Volume {
    pub disk: Disk,
    pub shape: Shape,
    pub pages: Pages,
    /// The free clusters, once they were counted.
    free: Option<u32>,
    /// Where the next search for a free cluster starts.
    next: u32,
    /// Entries of the table that wait, by cluster: a link behind what was the
    /// end of a chain on the disk, or the new end of a chain that was cut.
    later: Vec<(u32, u32)>,
    /// The first clusters of the chains that are free once no entry on the disk
    /// names them, and how many clusters those are.
    freed: Vec<u32>,
    owed: u32,
    /// The first bytes of the entries that go last, by their places.
    gone: Vec<Gone>,
    /// The places of the `..` entries that wait, and where they will lead.
    above: Vec<(u64, u32)>,
}

/// Clusters that lie one behind the other.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    /// How many clusters of the file come before.
    index: u32,
    cluster: u32,
    count: u32,
}

impl Run {
    fn has(&self, index: u32) -> bool {
        index >= self.index && index - self.index < self.count
    }
}

/// The clusters of a file or a directory.
#[derive(Default)]
pub struct Chain {
    /// Those that the file needs. A chain of very many runs has gaps here.
    runs: Vec<Run>,
    gaps: bool,
    /// What was last looked up in a gap.
    near: Option<Run>,
    first: u32,
    last: u32,
    count: u32,
    /// How many clusters follow those that the file needs.
    rest: u32,
    /// It ends before the file does, or never.
    pub broken: bool,
}

impl Chain {
    pub fn count(&self) -> u32 {
        self.count
    }

    /// The first cluster, or 0.
    pub fn first(&self) -> u32 {
        self.first
    }

    /// How much memory it takes, in runs.
    pub fn runs(&self) -> usize {
        self.runs.len()
    }

    /// Whether `place` may not know a place that is there.
    pub fn has_gaps(&self) -> bool {
        self.gaps
    }

    /// Only the first `count` clusters, of which `last` is the last one, are
    /// needed, and `rest` follow them.
    fn keep(&mut self, count: u32, last: u32, rest: u32) {
        self.runs.truncate(self.runs.partition_point(|run| run.index < count));
        if let Some(run) = self.runs.last_mut() {
            run.count = run.count.min(count - run.index);
        }
        (self.near, self.last, self.count, self.rest) = (None, last, count, rest);
    }

    fn push(&mut self, cluster: u32, count: u32) -> Result<(), Errno> {
        match self.runs.last_mut() {
            Some(run) if run.index + run.count == self.count && run.cluster + run.count == cluster => run.count += count,
            _ => {
                if self.runs.len() >= RUNS {
                    self.gaps = true;
                    let mut at = 0;
                    self.runs.retain(|_| {
                        at += 1;
                        at % 2 == 1
                    });
                }
                self.runs.try_reserve(1).map_err(no_memory)?;
                self.runs.push(Run { index: self.count, cluster, count });
            }
        }
        if self.count == 0 {
            self.first = cluster;
        }
        self.last = cluster + (count - 1);
        self.count += count;
        Ok(())
    }

    fn find(&self, index: u32) -> Option<Run> {
        let run = *self.runs.get(self.runs.partition_point(|run| run.index <= index).checked_sub(1)?)?;
        if run.has(index) { Some(run) } else { self.near.filter(|run| run.has(index)) }
    }

    /// Where byte `at` of the file is, and how many bytes from it on lie
    /// together. In a chain with gaps, `Volume::locate` finds the others.
    pub fn place(&self, shape: &Shape, at: u64) -> Option<(u64, u64)> {
        let index = u32::try_from(at / shape.cluster as u64).ok().filter(|index| *index < self.count)?;
        self.find(index).map(|run| within(shape, &run, at))
    }
}

/// Where byte `at` of a file is, which lies in `run` of it.
fn within(shape: &Shape, run: &Run, at: u64) -> (u64, u64) {
    let size = shape.cluster as u64;
    let from = at - run.index as u64 * size;
    (shape.place(run.cluster) + from, run.count as u64 * size - from)
}

impl Volume {
    pub fn new(disk: Disk) -> Result<Self, Errno> {
        let shape = Shape::read(&disk)?;
        let mut volume = Self {
            disk,
            shape,
            pages: Pages::new(),
            free: None,
            next: 2,
            later: Vec::new(),
            freed: Vec::new(),
            owed: 0,
            gone: Vec::new(),
            above: Vec::new(),
        };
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

    /// Nothing more is written: what is in memory alone stays there.
    pub fn stop(&mut self) {
        self.pages.stopped = true;
    }

    pub fn is_stopped(&self) -> bool {
        self.pages.stopped
    }

    /// Whether the disk lacks a change that was made.
    pub fn owes(&self) -> bool {
        self.pages.is_dirty()
            || !self.later.is_empty()
            || !self.freed.is_empty()
            || !self.gone.is_empty()
            || !self.above.is_empty()
            || self.disk.is_unsettled()
    }

    /// Before a change: make room for what will wait, and let nothing wait that
    /// is too much.
    pub fn ready(&mut self) -> Result<(), Errno> {
        let waiting = self.later.len().max(self.freed.len()).max(self.gone.len()).max(self.above.len());
        if waiting > WAITING || self.pages.is_full(&self.shape) {
            self.commit()?;
        }
        self.later.try_reserve(8).map_err(no_memory)?;
        self.freed.try_reserve(8).map_err(no_memory)?;
        self.above.try_reserve(2).map_err(no_memory)?;
        // The entries of two of the longest names.
        self.gone.try_reserve(2 * 21).map_err(no_memory)
    }

    /// Put every change on the disk, so that a power cut at any place leaves at
    /// worst clusters that no file has:
    ///
    /// 1. new chains (what is in them was written before), and then the links
    ///    from an old end to them;
    /// 2. new and changed entries, and then the `..` of directories that have a
    ///    name in another one now;
    /// 3. the entries that go because another one took their place;
    /// 4. the ends of chains that were cut, and then the clusters that are free.
    ///
    /// The disk's own cache is flushed between any two. Every step can be done
    /// again, so after ENOMEM a later commit goes on. EIO ends all writing.
    ///
    /// A table entry of FAT12 can lie in two sectors, of which the power cut can
    /// leave one. No chain that something leads to gets a value there that is
    /// wrong by half: see `Shape::between`.
    pub fn commit(&mut self) -> Result<(), Errno> {
        if self.pages.stopped {
            return Err(Errno(EIO));
        }
        let done = self.write_groups();
        if matches!(done, Err(Errno(EIO))) {
            self.pages.stopped = true;
        }
        done
    }

    fn write_groups(&mut self) -> Result<(), Errno> {
        self.write_tables()?;
        if self.later.iter().any(|(_, value)| *value != END) {
            self.disk.settle()?;
            for at in 0..self.later.len() {
                let (cluster, value) = self.later[at];
                if value != END {
                    self.set(cluster, value)?;
                }
            }
            self.later.retain(|(_, value)| *value == END);
            self.write_tables()?;
        }
        if self.pages.owes_entries(&self.shape) {
            self.disk.settle()?;
            self.pages.flush(&self.disk, &self.shape, false, &self.gone)?;
        }
        if !self.above.is_empty() {
            self.disk.settle()?;
            for at in 0..self.above.len() {
                let (at, cluster) = self.above[at];
                let mut entry = self.entry(at)?;
                entry.set_cluster(cluster);
                self.set_entry(at, &entry)?;
            }
            self.above.clear();
            self.pages.flush(&self.disk, &self.shape, false, &self.gone)?;
        }
        if !self.gone.is_empty() {
            self.disk.settle()?;
            self.gone.clear();
            self.pages.flush(&self.disk, &self.shape, false, &[])?;
        }
        if !self.later.is_empty() {
            self.disk.settle()?;
            for at in 0..self.later.len() {
                let cluster = self.later[at].0;
                let end = match self.stored(cluster)? {
                    // What nothing leads to any more can have any value.
                    Link::Next(next) if self.shape.joins(cluster, next) => self.shape.between(cluster, next),
                    _ => None,
                };
                self.set(cluster, end.unwrap_or(END))?;
            }
            self.later.clear();
            self.write_tables()?;
        }
        if !self.freed.is_empty() {
            self.disk.settle()?;
            // The count that is written has to be right from here on.
            self.free()?;
            while let Some(first) = self.freed.last().copied() {
                self.release(first)?;
                self.freed.pop();
            }
            self.owed = 0;
        }
        if let (Some(at), Some(free), Some(_)) = (self.shape.info, self.free, self.info()?) {
            self.pages.put(&self.disk, &self.shape, at + 488, &free.to_le_bytes())?;
            self.pages.put(&self.disk, &self.shape, at + 492, &self.next.to_le_bytes())?;
        }
        self.write_tables()?;
        // The sector with the count, which is in no order with the others.
        self.pages.flush(&self.disk, &self.shape, false, &[])
    }

    fn write_tables(&mut self) -> Result<(), Errno> {
        self.pages.flush(&self.disk, &self.shape, true, &[])
    }

    /// Free the chain from `first` on. Each step takes one cluster away, so a
    /// ring comes to an end too, and a pass that broke off goes on where the
    /// list then starts.
    fn release(&mut self, mut first: u32) -> Result<(), Errno> {
        while self.shape.is_cluster(first) {
            let next = self.link(first)?;
            if next == Link::Free {
                break;
            }
            self.set(first, 0)?;
            self.pages.forget(self.shape.place(first), self.shape.cluster as u64);
            self.free = self.free.map(|free| free + 1);
            self.owed = self.owed.saturating_sub(1);
            first = if let Link::Next(next) = next { next } else { 0 };
            if let Some(last) = self.freed.last_mut() {
                *last = first;
            }
        }
        Ok(())
    }

    /// The first byte of the entry at `at`, which now is 0xe5, stays what it was
    /// on the disk until every other entry is there. `ready` made room.
    pub fn goes_last(&mut self, at: u64, before: u8) -> Result<(), Errno> {
        if let Err(place) = self.gone.binary_search_by_key(&at, |gone| gone.at) {
            self.gone.try_reserve(1).map_err(no_memory)?;
            self.gone.insert(place, Gone { at, before });
        }
        Ok(())
    }

    /// The `..` at `at` leads to `cluster` once the directory's new name is on
    /// the disk, and before its old one goes.
    pub fn leads_up(&mut self, at: u64, cluster: u32) -> Result<(), Errno> {
        match self.above.iter_mut().find(|(place, _)| *place == at) {
            Some((_, above)) => *above = cluster,
            None => {
                self.above.try_reserve(1).map_err(no_memory)?;
                self.above.push((at, cluster));
            }
        }
        Ok(())
    }

    /// Whether the entry at `at` cannot be used again yet.
    pub fn is_going(&self, at: u64) -> bool {
        self.gone.binary_search_by_key(&at, |gone| gone.at).is_ok()
    }

    pub fn has_going(&self) -> bool {
        !self.gone.is_empty()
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

    /// What the table says of a cluster, with the entries that wait.
    pub fn link(&mut self, number: u32) -> Result<Link, Errno> {
        if let Ok(at) = self.later.binary_search_by_key(&number, |(cluster, _)| *cluster) {
            let value = self.later[at].1;
            return Ok(if value == END { Link::End } else { Link::Next(value) });
        }
        self.stored(number)
    }

    fn stored(&mut self, number: u32) -> Result<Link, Errno> {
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

    /// Let the entry of a cluster that the disk knows as used wait for `commit`.
    fn defer(&mut self, number: u32, value: u32) -> Result<(), Errno> {
        match self.later.binary_search_by_key(&number, |(cluster, _)| *cluster) {
            Ok(at) => self.later[at].1 = value,
            Err(at) => {
                self.later.try_reserve(1).map_err(no_memory)?;
                self.later.insert(at, (number, value));
            }
        }
        Ok(())
    }

    /// How many clusters are free, with those that will be. The count that FAT32
    /// keeps is not believed (section 5: "advisory only"), and the others have
    /// none.
    pub fn count_free(&mut self) -> Result<u32, Errno> {
        Ok(self.free()?.saturating_add(self.owed).min(self.shape.clusters))
    }

    fn free(&mut self) -> Result<u32, Errno> {
        if let Some(free) = self.free {
            return Ok(free);
        }
        let mut free = 0;
        if self.shape.width == Width::Fat12 {
            for number in 2..self.shape.clusters + 2 {
                free += (self.stored(number)? == Link::Free) as u32;
            }
        } else {
            // Past the pages, which these would only push out.
            if !self.pages.stopped {
                self.write_tables()?;
            }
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

    /// The chain from `first` on, of which `need` bytes are the file's. It is
    /// followed to its end. One that comes back to itself (Brent's search: a
    /// mark that moves on after 1, 2, 4... steps is met again) is broken, and no
    /// cluster of it is used.
    pub fn chain(&mut self, first: u32, need: u64) -> Result<Chain, Errno> {
        let need = need.div_ceil(self.shape.cluster as u64);
        let mut chain = Chain { first, ..Chain::default() };
        let mut next = if first == 0 { Link::End } else { Link::Next(first) };
        let (mut mark, mut steps, mut most) = (0, 0, 1);
        while let Link::Next(cluster) = next {
            if cluster == mark || chain.count + chain.rest == self.shape.clusters {
                return Ok(Chain { first, broken: true, ..Chain::default() });
            }
            steps += 1;
            if steps == most {
                (mark, steps, most) = (cluster, 0, most * 2);
            }
            next = self.link(cluster)?;
            if matches!(next, Link::Free) || !self.shape.is_cluster(cluster) {
                next = Link::Broken;
                break;
            }
            if (chain.count as u64) < need {
                chain.push(cluster, 1)?;
            } else {
                chain.rest += 1;
            }
        }
        chain.first = first;
        chain.broken = (chain.count as u64) < need || chain.count + chain.rest == 0 && next == Link::Broken;
        Ok(chain)
    }

    /// The clusters of a directory, whose length nothing else says: at most as
    /// many as a directory can have (section 6.4).
    pub fn directory(&mut self, first: u32) -> Result<Chain, Errno> {
        let mut chain = self.chain(first, super::dir::LONGEST)?;
        chain.broken = chain.count == 0;
        Ok(chain)
    }

    /// The run of the file that has cluster `index` of it.
    fn seek(&mut self, chain: &mut Chain, index: u32) -> Result<Run, Errno> {
        if index >= chain.count {
            return Err(Errno(EIO));
        }
        if let Some(run) = chain.find(index) {
            return Ok(run);
        }
        /// So many clusters behind the one that is wanted are looked at too.
        const AHEAD: u32 = 256;
        let at = chain.runs.partition_point(|run| run.index <= index).checked_sub(1).ok_or(Errno(EIO))?;
        let near = chain.near.filter(|run| run.index <= index && run.index > chain.runs[at].index);
        let run = near.unwrap_or(chain.runs[at]);
        let mut here = Run { index: run.index + (run.count - 1), cluster: run.cluster + (run.count - 1), count: 1 };
        while here.index + here.count < chain.count && here.index + here.count <= index.saturating_add(AHEAD) {
            match self.link(here.cluster + (here.count - 1))? {
                Link::Next(next) if next == here.cluster + here.count => here.count += 1,
                Link::Next(next) if !here.has(index) => here = Run { index: here.index + here.count, cluster: next, count: 1 },
                _ => break,
            }
        }
        if !here.has(index) {
            return Err(Errno(EIO));
        }
        chain.near = Some(here);
        Ok(here)
    }

    /// `Chain::place`, also in a gap.
    pub fn locate(&mut self, chain: &mut Chain, at: u64) -> Result<(u64, u64), Errno> {
        let index = u32::try_from(at / self.shape.cluster as u64).map_err(|_| Errno(EIO))?;
        let run = self.seek(chain, index)?;
        Ok(within(&self.shape, &run, at))
    }

    /// Use clusters that already follow those that the file needs.
    fn use_rest(&mut self, chain: &mut Chain, count: u32) -> Result<(), Errno> {
        while chain.count < count && chain.rest != 0 {
            let next = if chain.count == 0 { Link::Next(chain.first) } else { self.link(chain.last)? };
            let Link::Next(next) = next else { return Err(Errno(EIO)) };
            chain.push(next, 1)?;
            chain.rest -= 1;
        }
        Ok(())
    }

    /// Make a chain `count` clusters long, or as long as the free ones allow.
    /// `any` takes one whose entry lies in two sectors as the last, if there is
    /// no other: a file can exchange it later (`replace`), and a folder cannot.
    pub fn grow(&mut self, chain: &mut Chain, count: u32, any: bool) -> Result<(), Errno> {
        // Another system reserved these for the file.
        self.use_rest(chain, count)?;
        while chain.count < count {
            let last = (chain.count != 0).then_some(chain.last);
            if let Some(last) = last {
                // On the disk this may still lead to what was cut off, for an
                // entry that is there: that goes first.
                if self.link(last)? == Link::End && self.stored(last)? != Link::End {
                    self.commit()?;
                }
                self.later.try_reserve(1).map_err(no_memory)?;
            }
            self.freed.try_reserve(1).map_err(no_memory)?;
            let Some((first, got)) = self.take(last, count - chain.count, any)? else { break };
            if let Err(error) = chain.push(first, got) {
                self.freed.push(first);
                self.owed += got;
                return Err(error);
            }
            if let Some(last) = last {
                if let Some(end) = self.shape.between(last, first) {
                    self.set(last, end)?;
                }
                self.defer(last, first)?;
            }
        }
        Ok(())
    }

    /// Whether cluster `cluster` cannot become the end of its chain, because
    /// half of that change would lead elsewhere.
    fn is_stuck(&mut self, cluster: u32) -> Result<bool, Errno> {
        Ok(match self.stored(cluster)? {
            Link::End => false,
            Link::Next(next) => !self.shape.joins(cluster, next),
            _ => self.shape.spans(cluster),
        })
    }

    /// Whether cluster `index` of a file has clusters behind it that `cut` would
    /// have to leave.
    pub fn keeps_rest(&mut self, chain: &mut Chain, index: u32) -> Result<bool, Errno> {
        let cluster = self.cluster(chain, index)?;
        Ok(matches!(self.link(cluster)?, Link::Next(_)) && self.is_stuck(cluster)?)
    }

    /// The first of the clusters up to `index` of a file whose entries all lie in
    /// two sectors, or `index + 1` if that one's does not.
    pub fn first_spanning(&mut self, chain: &mut Chain, index: u32) -> Result<u32, Errno> {
        let mut from = index + 1;
        while from != 0 {
            let before = self.cluster(chain, from - 1)?;
            if !self.shape.spans(before) {
                break;
            }
            from -= 1;
        }
        Ok(from)
    }

    /// Copy cluster `index` of a file to one whose entry lies in one sector, and
    /// let what is before it, whose entry does so too, lead to the copy. The
    /// caller stores the file's entry before anything else, since its first
    /// cluster can be another now. False if no cluster is free.
    pub fn replace(&mut self, chain: &mut Chain, index: u32) -> Result<bool, Errno> {
        let count = chain.count;
        let size = self.shape.cluster as usize;
        let mut bytes = buffer(size)?;
        self.later.try_reserve(2).map_err(no_memory)?;
        self.freed.try_reserve(1).map_err(no_memory)?;
        chain.runs.try_reserve(count.saturating_sub(index).min(8) as usize).map_err(no_memory)?;
        let Some((copy, _)) = self.take(None, 1, false)? else { return Ok(false) };
        let old = self.cluster(chain, index)?;
        let place = |volume: &Self, cluster| volume.shape.place(cluster);
        let copied = self.disk.read(place(self, old), &mut bytes).and_then(|()| self.disk.write(place(self, copy), &bytes));
        if let Err(error) = copied {
            self.freed.push(copy);
            self.owed += 1;
            return Err(error);
        }
        if let Link::Next(next) = self.link(old)? {
            self.set(copy, next)?;
        }
        if let Some(before) = index.checked_sub(1) {
            let before = self.cluster(chain, before)?;
            self.defer(before, copy)?;
            chain.keep(index, before, chain.rest + (count - index - 1));
        } else {
            chain.keep(0, 0, chain.rest + (count - 1));
        }
        // What follows stays the file's.
        self.defer(old, END)?;
        self.freed.push(old);
        self.owed += 1;
        chain.push(copy, 1)?;
        self.use_rest(chain, count)?;
        Ok(true)
    }

    fn cluster(&mut self, chain: &mut Chain, index: u32) -> Result<u32, Errno> {
        let run = self.seek(chain, index)?;
        Ok(run.cluster + (index - run.index))
    }

    /// Take at most `want` free clusters that lie together, behind `last` if
    /// that is possible, and link them. None if none is free that can follow
    /// `last`. Nothing refers to them yet, so half of an end does no harm.
    fn take(&mut self, last: Option<u32>, want: u32, any: bool) -> Result<Option<(u32, u32)>, Errno> {
        let mut found = self.find_free(last, want, false)?;
        if found.is_none() && !self.freed.is_empty() {
            // Those that wait for their entries to go.
            self.commit()?;
            found = self.find_free(last, want, false)?;
        }
        if found.is_none() && any {
            found = self.find_free(last, 1, true)?;
        }
        let Some((first, count)) = found else { return Ok(None) };
        for cluster in first..first + count {
            let next = if cluster + 1 == first + count { END } else { cluster + 1 };
            self.set(cluster, next)?;
        }
        self.free = self.free.map(|free| free.saturating_sub(count));
        self.next = if first + count == self.shape.clusters + 2 { 2 } else { first + count };
        Ok(Some((first, count)))
    }

    /// What `take` takes. The last cluster is none whose entry lies in two
    /// sectors, unless `any` can be, so that what is behind it can change later.
    fn find_free(&mut self, last: Option<u32>, want: u32, any: bool) -> Result<Option<(u32, u32)>, Errno> {
        if self.free()? == 0 {
            return Ok(None);
        }
        let end = self.shape.clusters + 2;
        let start = match last.map(|last| last + 1) {
            Some(behind) if self.link(behind)? == Link::Free => behind,
            _ => self.next,
        };
        let (mut first, mut none) = (start, true);
        loop {
            if self.link(first)? == Link::Free {
                none = false;
                if last.is_none_or(|last| self.shape.joins(last, first)) {
                    let mut count = 1;
                    while count < want && first + count < end && self.link(first + count)? == Link::Free {
                        count += 1;
                    }
                    count -= (!any && self.shape.spans(first + (count - 1))) as u32;
                    if count != 0 {
                        return Ok(Some((first, count)));
                    }
                }
            }
            first = if first + 1 == end { 2 } else { first + 1 };
            if first == start {
                if none {
                    // The count was wrong: another program wrote to the disk.
                    self.free = Some(0);
                }
                return Ok(None);
            }
        }
    }

    /// Keep the first `count` clusters. The others are free after a commit, but
    /// for those before the first one whose chain can be cut (`is_stuck`).
    pub fn cut(&mut self, chain: &mut Chain, count: u32) -> Result<(), Errno> {
        if chain.broken && count > chain.count || !chain.broken && count >= chain.count && chain.rest == 0 {
            return Ok(());
        }
        let count = count.min(chain.count);
        let (mut last, mut gone, mut rest) = (0, chain.first, 0);
        self.freed.try_reserve(1).map_err(no_memory)?;
        if let Some(index) = count.checked_sub(1) {
            last = self.cluster(chain, index)?;
            let mut end = last;
            gone = loop {
                match self.link(end)? {
                    Link::Next(next) if self.is_stuck(end)? => (end, rest) = (next, rest + 1),
                    Link::Next(next) => break next,
                    _ => break 0,
                }
            };
            if gone != 0 || !self.shape.spans(end) {
                self.defer(end, END)?;
            }
        }
        if gone != 0 {
            self.freed.push(gone);
            self.owed += (chain.count - count + chain.rest).saturating_sub(rest);
        }
        if count == 0 {
            chain.first = 0;
        }
        chain.keep(count, last, rest);
        chain.broken = false;
        Ok(())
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
