//! Data for an offline, single-generation format. The importer writes
//! disjoint, block-aligned ranges in increasing order within each file.
use crate::block::BlockDevice;
use crate::commit::{self, Committer, DataRuns, DeviceStore};
use crate::format::{Superblock, Time};
use crate::ops::{self, Files};
use alloc::collections::BTreeMap;

pub struct ImageRuns<'a> {
    device: &'a dyn BlockDevice,
    lengths: BTreeMap<u64, usize>,
}

impl<'a> ImageRuns<'a> {
    pub fn new(device: &'a dyn BlockDevice) -> Self {
        Self {
            device,
            lengths: BTreeMap::new(),
        }
    }

    pub fn device(&self) -> &dyn BlockDevice {
        self.device
    }

    pub fn write(
        &mut self,
        files: &mut Files<'_, DeviceStore<'_>>,
        ino: u64,
        offset: u64,
        bytes: &[u8],
        now: Time,
    ) -> Result<usize, ops::Error> {
        let count = files.write(self.device, ino, offset, bytes, now)?;
        // A single input chunk may have been split across physical extents.
        // Keep the allocation and its CRCs in the transaction, but release
        // each buffer as soon as its synchronous write succeeds.
        let (_, staged, _) = files.commit_buffers();
        while let Some((start, run)) = staged.pop_first() {
            commit::write(self.device, start, &run)?;
            self.lengths.insert(start, run.len());
        }
        Ok(count)
    }

    pub fn commit(
        self,
        mut files: Files<'_, DeviceStore<'_>>,
        committer: &mut Committer,
    ) -> Result<Superblock, ops::Error> {
        // A fresh import only creates files and extends them. There are no
        // pending trims, orphan deletions or overwrites to retire.
        let txn = files.prepare_commit(u64::MAX)?;
        Ok(committer.commit(self.device, txn, &self)?)
    }
}

impl DataRuns for ImageRuns<'_> {
    fn run(&self, start: u64) -> Result<impl AsRef<[u8]>, commit::Error> {
        let len = *self.lengths.get(&start).ok_or(commit::Error::EIO)?;
        commit::read(self.device, start, len)
    }

    fn count(&self) -> usize {
        self.lengths.len()
    }

    fn runs(&self) -> impl Iterator<Item = (u64, usize)> + '_ {
        self.lengths.iter().map(|(&start, &len)| (start, len))
    }

    fn pending_writes(&self) -> impl Iterator<Item = (u64, &[u8])> + '_ {
        // The common commit still verifies every run and flushes the image
        // before publishing the superblocks.
        core::iter::empty()
    }
}
