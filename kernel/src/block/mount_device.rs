//! The block device a mounted ext2 or FAT filesystem writes through.
//!
//! When an operation leaves the tree inconsistent and cannot undo it, or the
//! disk refuses a block that a mount holds back, the mount stops (`Stopped`):
//! nothing more reaches the disk, so nothing builds on the damage, and reads
//! continue. This is ext2's errors=remount-ro behavior; the disk still says that
//! the filesystem is in use, so a checker examines it before its next use.
//!
//! This adapter joins the system cache as a WriteThrough group.
//!
//! A write or a flush runs in a kill-custody section, as a BreenFS mount's does
//! (`block::held`): a kill of the calling thread takes effect after the
//! request, and is not mistaken for a failure of the disk.

use crate::block::{
    cache::WriteGroup,
    cache_kernel::{self, SystemCache},
    claims::Claim,
    write_behind::{Place, Role, Stopped, WriteBehind},
    BlockDevice, BlockError,
};
use crate::task::thread::KillCustody;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

/// Blocks that are read from elsewhere, as those that a journal has a later
/// copy of are.
pub(crate) trait Overlay: Send + Sync {
    /// Read `count` device blocks from `start` on by `disk`, each from where
    /// its latest copy is.
    fn read(
        &self,
        start: u64,
        count: usize,
        bytes: &mut [u8],
        disk: &mut dyn FnMut(u64, usize, &mut [u8]) -> Result<(), BlockError>,
    ) -> Result<(), BlockError>;
}

pub struct MountDevice {
    inner: Box<dyn BlockDevice>,
    stopped: Arc<Stopped>,
    cache: Option<&'static SystemCache>,
    /// The writes that the disk does not have yet, on a mount that says of each
    /// what it is (`BlockDevice::write_as`).
    behind: Option<WriteBehind>,
    /// `keep_own`.
    own: Vec<(u64, u64)>,
    /// Whether nothing is ever to be written through this mount (`seal`).
    sealed: AtomicBool,
    /// Only on a sealed mount.
    pub(crate) overlay: Option<Box<dyn Overlay>>,
    /// Keeps device-node writers off the disk while the mount has it.
    _claim: Claim,
}

impl MountDevice {
    /// Fault-injection mounts pass cached=false so device faults remain visible.
    pub(crate) fn new(inner: Box<dyn BlockDevice>, claim: Claim, stopped: Arc<Stopped>, cached: bool) -> Self {
        let cache = cached.then(cache_kernel::system_cache);
        stopped.set_read_only(inner.is_read_only());
        Self {
            inner,
            stopped,
            cache,
            behind: None,
            own: Vec::new(),
            sealed: AtomicBool::new(false),
            overlay: None,
            _claim: claim,
        }
    }

    /// `own` is what the filesystem is made of, in order and with nothing twice: each
    /// first block of the device, and the one behind it.
    pub(crate) fn keep_own(&mut self, own: Vec<(u64, u64)>) { self.own = own; }

    /// Hold writes back, for a filesystem with blocks of `size` bytes, of which
    /// one step under its lock writes at most `step`. `wake` asks for a
    /// `write_back`: soon if it says true, and else in some seconds. Without a
    /// cache each write goes to the disk as it is made. False without memory.
    #[must_use]
    pub(crate) fn hold_back(&mut self, size: usize, step: usize, wake: fn(bool)) -> bool {
        /// The share of the cache's memory, and the most of it.
        const PART: usize = 4;
        const MOST: usize = 16 * 1024 * 1024;
        let Some(cache) = self.cache else { return true };
        self.hold_back_in((cache.bound() / PART).min(MOST), size, step, wake)
    }

    fn hold_back_in(&mut self, room: usize, size: usize, step: usize, wake: fn(bool)) -> bool {
        self.behind = WriteBehind::new(self.inner.as_ref(), size, room, step, self.stopped.clone(), wake);
        self.behind.is_some()
    }

    #[cfg(test)]
    pub(crate) fn host_hold_back(&mut self, room: usize, size: usize, step: usize) {
        assert!(self.hold_back_in(room, size, step, |_| {}));
    }

    fn behind(&self) -> Option<(&WriteBehind, &'static SystemCache)> {
        self.behind.as_ref().zip(self.cache)
    }


    /// Give the disk what was held back so far, without a flush.
    pub(crate) fn write_back(&self) -> Result<(), BlockError> {
        let _custody = KillCustody::try_enter().ok_or(BlockError::KillClaimed)?;
        cache_kernel::assert_io_context();
        self.behind().map_or(Ok(()), |(behind, cache)| behind.write_back(cache, self.inner.as_ref()))
    }

    /// `write_back` until most of the room is free again.
    pub(crate) fn write_most(&self) -> Result<(), BlockError> {
        self.with_disk(WriteBehind::write_most)
    }

    /// Whether a later `write_back` has something to do.
    pub(crate) fn is_behind(&self) -> bool {
        self.held() != 0 && !self.stopped.is_set()
    }

    /// The blocks that the disk does not have.
    pub(crate) fn held(&self) -> usize {
        self.behind.as_ref().map_or(0, WriteBehind::used)
    }

    /// Whether one more step of the mount waits for nothing. Without it, the
    /// step is to wait for `make_room` first, and without the mount's lock.
    pub(crate) fn has_room(&self) -> bool {
        self.behind.as_ref().is_none_or(WriteBehind::has_room)
    }

    /// Wait for the disk to take some of what is held back.
    pub(crate) fn make_room(&self) -> Result<(), BlockError> {
        self.make_room_beside(0)
    }

    /// The two for a step that writes `more` blocks besides.
    pub(crate) fn has_room_beside(&self, more: usize) -> bool {
        self.behind.as_ref().is_none_or(|behind| behind.has_room_beside(more))
    }

    pub(crate) fn make_room_beside(&self, more: usize) -> Result<(), BlockError> {
        self.with_disk(|behind, cache, disk| behind.make_room_beside(more, cache, disk))
    }

    fn with_disk(
        &self, act: impl FnOnce(&WriteBehind, &'static SystemCache, &dyn BlockDevice) -> Result<(), BlockError>,
    ) -> Result<(), BlockError> {
        let _custody = KillCustody::try_enter().ok_or(BlockError::KillClaimed)?;
        cache_kernel::assert_io_context();
        self.behind().map_or(Ok(()), |(behind, cache)| act(behind, cache, self.inner.as_ref()))
    }

    /// Write by the journal at `place` once `start_log` says so, or say why not.
    pub(crate) fn prepare_log(&mut self, place: Place) -> Result<(), &'static str> {
        let behind = self.behind.as_mut().ok_or("nothing is held back on this mount")?;
        behind.prepare_log(self.inner.as_ref(), place)
    }

    pub(crate) fn has_log(&self) -> bool { self.behind.as_ref().is_some_and(WriteBehind::has_log) }

    pub(crate) fn is_journaled(&self) -> bool { self.behind.as_ref().is_some_and(WriteBehind::is_journaled) }

    pub(crate) fn start_log(&self) -> Result<(), BlockError> { self.with_disk(|behind, _, disk| behind.start_log(disk)) }

    pub(crate) fn stop_log(&self) -> Result<(), BlockError> { self.with_disk(|behind, _, disk| behind.stop_log(disk)) }

    /// The filesystem is whole as it is now: what was written so far is one
    /// transaction of its journal. The caller has the mount's lock.
    pub(crate) fn close(&self) {
        if let Some(behind) = &self.behind { behind.close(); }
    }

    /// There is no room until what became free (`note_freed`) can be used again.
    pub(crate) fn want_commit(&self) {
        if let Some(behind) = self.behind.as_ref().filter(|behind| behind.is_journaled()) { behind.want_commit(); }
    }

    pub(crate) fn note_freed(&self, count: u32) {
        if let Some(behind) = &self.behind { behind.note_freed(count); }
    }

    pub(crate) fn freed(&self) -> u32 { self.behind.as_ref().map_or(0, WriteBehind::freed) }

    /// `write_as` for bytes of a file, from one who has no lock of the mount: it
    /// waits for the disk when there is no room.
    pub(crate) fn write_unlocked(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        self.hold(Role::Data, start, count, buf, true)
    }

    fn hold(&self, role: Role, start: u64, count: usize, buf: &[u8], waits: bool) -> Result<(), BlockError> {
        // Only a file's map leads to a place for these.
        if matches!(role, Role::Data | Role::Pointers) { self.check_place(start, count)?; }
        let Some((behind, cache)) = self.behind() else { return self.write_blocks(start, count, buf) };
        // A step that had begun when the mount stopped ends in memory, where the
        // tree stays whole. The next one finds that it has stopped.
        if self.is_read_only() {
            return Err(BlockError::IoError);
        }
        let _custody = KillCustody::try_enter().ok_or(BlockError::KillClaimed)?;
        cache_kernel::assert_io_context();
        let bytes = self.span(start, count, buf.len())?;
        behind.write(cache, self.inner.as_ref(), role, start, &buf[..bytes], waits)
    }

    /// The device itself, past the copy: for checks of what reached the disk.
    pub(crate) fn uncached(&self) -> &dyn BlockDevice {
        cache_kernel::assert_io_context();
        self.inner.as_ref()
    }

    /// Give back the system cache's clean copies of the device blocks from
    /// `start` to `end`, or say with None that this mount has no cache.
    /// Returns how many it gave back.
    pub(crate) fn release_clean(&self, mut start: u64, end: u64) -> Option<usize> {
        /// Device blocks released per hold of the cache's state lock.
        const RELEASE_RUN: u64 = 128;
        let cache = self.cache?;
        if let Some(behind) = &self.behind {
            return Some(behind.release_clean(cache, self.inner.as_ref(), start, end));
        }
        let mut released = 0;
        while start < end {
            let run = RELEASE_RUN.min(end - start);
            released += cache.release_clean_range(self.inner.as_ref(), start, run);
            start += run;
        }
        Some(released)
    }

    fn read_from(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        if let Some((behind, cache)) = self.behind() {
            return behind.read(cache, self.inner.as_ref(), start, count, buf);
        }
        match self.cache {
            Some(cache) if count > 1 => cache.read_blocks(self.inner.as_ref(), start, count, buf),
            Some(cache) if count == 1 => cache.read(self.inner.as_ref(), start, buf),
            Some(_) => Ok(()),
            None => self.inner.read_blocks(start, count, buf),
        }
    }

    /// Whether a read of `start` needs no disk, or nothing would keep it.
    pub(crate) fn has(&self, start: u64) -> bool {
        match (self.behind(), self.cache) {
            (Some((behind, cache)), _) => behind.has(cache, self.inner.as_ref(), start),
            (None, Some(cache)) => cache.status(self.inner.as_ref(), start).is_some(),
            (None, None) => true,
        }
    }

    pub(crate) fn set_read_only(&self, read_only: bool) {
        let is_sealed = self.sealed.load(Ordering::Acquire);
        self.stopped.set_read_only(read_only || is_sealed || self.inner.is_read_only());
    }

    /// Take no writes from now on, for as long as the disk is mounted: a remount
    /// changes nothing about it.
    pub(crate) fn seal(&self) {
        self.sealed.store(true, Ordering::Release);
        self.set_read_only(true);
    }

    fn writable(&self) -> Result<(), BlockError> {
        if self.is_read_only() || self.stopped.is_set() {
            return Err(BlockError::IoError);
        }
        Ok(())
    }

    fn span(&self, start: u64, count: usize, len: usize) -> Result<usize, BlockError> {
        let size = self.inner.block_size();
        let bytes = count.checked_mul(size).ok_or(BlockError::IoError)?;
        if size == 0 || len < bytes {
            return Err(BlockError::IoError);
        }
        if start
            .checked_add(count as u64)
            .ok_or(BlockError::OutOfBounds)?
            > self.inner.num_blocks()
        {
            return Err(BlockError::OutOfBounds);
        }
        Ok(bytes)
    }
}

impl Drop for MountDevice {
    fn drop(&mut self) {
        if let Some(cache) = self.cache {
            cache.discard_clean(self.inner.as_ref());
            if let Some(behind) = &self.behind {
                behind.forget(cache);
            }
        }
    }
}

impl BlockDevice for MountDevice {
    fn extent(&self) -> crate::block::claims::Extent {
        self.inner.extent()
    }
    fn is_read_only(&self) -> bool {
        self.stopped.is_read_only() || self.inner.is_read_only()
    }
    fn stacked(&self) -> bool {
        self.inner.stacked()
    }
    fn identity(&self) -> usize {
        self.inner.identity()
    }
    fn hardware_disk(&self) -> Option<crate::block::HardwareDisk> {
        self.inner.hardware_disk()
    }

    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        cache_kernel::assert_io_context();
        let bytes = self.span(block, 1, buf.len())?;
        if let Some(overlay) = &self.overlay {
            return overlay.read(block, 1, &mut buf[..bytes], &mut |start, count, buf| self.read_from(start, count, buf));
        }
        self.read_from(block, 1, buf)
    }

    fn read_block_for_update(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        cache_kernel::assert_io_context();
        self.span(block, 1, buf.len())?;
        match self.cache {
            Some(_) if self.behind.is_some() => self.read_from(block, 1, buf),
            Some(cache) => cache.read_for_update(self.inner.as_ref(), block, buf),
            None => self.inner.read_block_for_update(block, buf),
        }
    }

    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        cache_kernel::assert_io_context();
        let bytes = self.span(start, count, buf.len())?;
        if let Some(overlay) = &self.overlay {
            return overlay.read(start, count, &mut buf[..bytes], &mut |start, count, buf| self.read_from(start, count, buf));
        }
        self.read_from(start, count, buf)
    }

    fn write_as(&self, role: Role, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        self.hold(role, start, count, buf, false)
    }

    fn holds_back(&self) -> bool {
        self.behind.is_some()
    }

    fn keep_freed(&self, start: u64, map: &mut [u8]) {
        if let Some((behind, cache)) = self.behind() {
            behind.keep_freed(cache, self.inner.as_ref(), start, map);
        }
    }

    fn check_place(&self, start: u64, count: usize) -> Result<(), BlockError> {
        let before = self.own.partition_point(|(first, _)| *first < start.saturating_add(count as u64));
        if before == 0 || self.own[before - 1].1 <= start { return Ok(()); }
        self.stopped.enter("A map or a bitmap gives a file a block of the ext2 filesystem itself (check the disk with e2fsck)");
        Err(BlockError::IoError)
    }

    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        if self.behind.is_some() {
            return self.write_as(Role::Alone, block, 1, buf);
        }
        self.writable()?;
        let _custody = KillCustody::try_enter().ok_or(BlockError::KillClaimed)?;
        cache_kernel::assert_io_context();
        self.span(block, 1, buf.len())?;
        match self.cache {
            Some(cache) => cache.write(self.inner.as_ref(), WriteGroup::WriteThrough, block, buf),
            None => self.inner.write_block(block, buf),
        }
    }

    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        if self.behind.is_some() {
            return self.write_as(Role::Alone, start, count, buf);
        }
        self.writable()?;
        let _custody = KillCustody::try_enter().ok_or(BlockError::KillClaimed)?;
        cache_kernel::assert_io_context();
        let bytes = self.span(start, count, buf.len())?;
        match self.cache {
            Some(cache) if count > 1 => {
                cache.write_through_blocks(self.inner.as_ref(), start, &buf[..bytes])
            }
            Some(_) if count == 1 => self.write_block(start, buf),
            Some(_) => Ok(()),
            None => self.inner.write_blocks(start, count, buf),
        }
    }

    fn block_size(&self) -> usize {
        self.inner.block_size()
    }
    fn num_blocks(&self) -> u64 {
        self.inner.num_blocks()
    }

    fn flush(&self) -> Result<(), BlockError> {
        let _custody = KillCustody::try_enter().ok_or(BlockError::KillClaimed)?;
        cache_kernel::assert_io_context();
        if let Some((behind, cache)) = self.behind() {
            return behind.sync(cache, self.inner.as_ref());
        }
        match self.cache {
            Some(cache) => cache.flush(self.inner.as_ref()),
            None => self.inner.flush(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use spin::Mutex;

    fn mount(inner: Box<dyn BlockDevice>, cached: bool) -> MountDevice {
        let claim = Claim::mount(inner.extent()).unwrap();
        MountDevice::new(inner, claim, Arc::new(Stopped::new(|| {})), cached)
    }

    #[derive(Default)]
    struct ReadCalls {
        single: AtomicUsize,
        multiple: AtomicUsize,
    }

    struct CountingDisk(Arc<ReadCalls>);

    impl BlockDevice for CountingDisk {
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            self.0.single.fetch_add(1, Ordering::Relaxed);
            buf.fill(block as u8);
            Ok(())
        }

        fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
            self.0.multiple.fetch_add(1, Ordering::Relaxed);
            for (i, block) in buf.chunks_exact_mut(self.block_size()).take(count).enumerate() {
                block.fill((start + i as u64) as u8);
            }
            Ok(())
        }

        fn write_block(&self, _block: u64, _buf: &[u8]) -> Result<(), BlockError> {
            Err(BlockError::IoError)
        }

        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { 32 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    #[test]
    fn cached_mount_keeps_an_ext2_block_read_contiguous() {
        let calls = Arc::new(ReadCalls::default());
        let disk = mount(Box::new(CountingDisk(calls.clone())), true);
        let mut bytes = [0; 4096];
        super::super::file::read_ext2_block(&disk, 1, bytes.len(), &mut bytes).unwrap();
        for (i, sector) in bytes.chunks_exact(512).enumerate() {
            assert!(sector.iter().all(|&b| b == (i + 8) as u8));
        }
        assert_eq!(calls.single.load(Ordering::Relaxed), 0);
        assert_eq!(calls.multiple.load(Ordering::Relaxed), 1);
        let mut cached = [0; 4096];
        super::super::file::read_ext2_block(&disk, 1, cached.len(), &mut cached).unwrap();
        assert_eq!(cached, bytes);
        assert_eq!(calls.single.load(Ordering::Relaxed), 0);
        assert_eq!(calls.multiple.load(Ordering::Relaxed), 1);
    }

    #[derive(Default)]
    struct WriteProbe {
        media: Mutex<Vec<u8>>,
        requests: Mutex<Vec<(u64, usize)>>,
        reads: AtomicUsize,
        fail_at: AtomicUsize,
    }

    struct WriteDisk(Arc<WriteProbe>);

    impl BlockDevice for WriteDisk {
        fn read_block(&self, start: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            self.0.reads.fetch_add(1, Ordering::Relaxed);
            let offset = start as usize * self.block_size();
            buf.copy_from_slice(&self.0.media.lock()[offset..offset + buf.len()]);
            Ok(())
        }

        fn write_block(&self, start: u64, buf: &[u8]) -> Result<(), BlockError> {
            self.write_blocks(start, 1, buf)
        }

        fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
            self.0.requests.lock().push((start, count));
            let mut media = self.0.media.lock();
            let size = self.block_size();
            for (i, bytes) in buf.chunks_exact(size).take(count).enumerate() {
                let block = start as usize + i;
                media[block * size..][..size].copy_from_slice(bytes);
                if block == self.0.fail_at.load(Ordering::Relaxed) {
                    return Err(BlockError::IoError);
                }
            }
            Ok(())
        }

        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { 8 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    #[test]
    fn cached_ext2_write_reaches_media_in_one_request() {
        use super::super::file::{read_ext2_block, write_ext2_block};

        let probe = Arc::new(WriteProbe {
            media: Mutex::new(alloc::vec![0; 4096]),
            fail_at: AtomicUsize::new(2),
            ..WriteProbe::default()
        });
        let disk = mount(
            Box::new(WriteDisk(probe.clone())),
            true,
        );
        let mut bytes = [0; 4096];
        read_ext2_block(&disk, 0, bytes.len(), &mut bytes).unwrap();
        assert_eq!(write_ext2_block(&disk, 0, 4096, &[1; 4096]), Err(BlockError::IoError));
        read_ext2_block(&disk, 0, bytes.len(), &mut bytes).unwrap();
        assert_eq!(bytes[..1536], [1; 1536]);
        assert_eq!(bytes[1536..], [0; 2560]);

        probe.fail_at.store(usize::MAX, Ordering::Relaxed);
        probe.requests.lock().clear();
        let mut replacement = [0; 4096];
        for (i, sector) in replacement.chunks_exact_mut(512).enumerate() {
            sector.fill((i + 2) as u8);
        }
        write_ext2_block(&disk, 0, 4096, &replacement).unwrap();
        assert_eq!(&probe.media.lock()[..], &replacement);
        probe.reads.store(0, Ordering::Relaxed);
        read_ext2_block(&disk, 0, bytes.len(), &mut bytes).unwrap();
        assert_eq!(bytes, replacement);
        assert_eq!(probe.reads.load(Ordering::Relaxed), 0);
        assert_eq!(&*probe.requests.lock(), &[(0, 8)]);
    }

    struct ReadOnlyDisk(Arc<AtomicUsize>);
    impl BlockDevice for ReadOnlyDisk {
        fn is_read_only(&self) -> bool { true }
        fn read_block(&self, _block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            buf.fill(0x5a);
            Ok(())
        }
        fn write_block(&self, _block: u64, _buf: &[u8]) -> Result<(), BlockError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { 4 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    #[test]
    fn read_only_mount_refuses_writes_before_backend_or_cache_changes() {
        let writes = Arc::new(AtomicUsize::new(0));
        let disk = mount(Box::new(ReadOnlyDisk(writes.clone())), true);
        assert!(disk.is_read_only());
        let mut bytes = [0; 512];
        disk.read_block(0, &mut bytes).unwrap();
        assert_eq!(disk.write_block(0, &[1; 512]), Err(BlockError::IoError));
        assert_eq!(disk.write_blocks(0, 2, &[2; 1024]), Err(BlockError::IoError));
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        disk.uncached().read_block(0, &mut bytes).unwrap();
        assert_eq!(bytes, [0x5a; 512]);
        disk.read_block(0, &mut bytes).unwrap();
        assert_eq!(bytes, [0x5a; 512]);
    }
}
