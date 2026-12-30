//! One GPT partition of a hardware disk as a block device: LBA 0 is the partition's first sector, and a request
//! past its last sector is refused before it reaches the disk (docs/metal/README.md, "Boot intents and root
//! selection"). The write fence (`write_policy`) still checks each write the driver receives.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::ops::Range;

use super::claims::Extent;
use super::stats::{self, Kind, Request, Stats};
use super::{BlockDevice, BlockError, HardwareDisk};

#[derive(Clone)]
pub struct Partition {
    disk: Arc<dyn BlockDevice>,
    first: u64,
    sectors: u64,
    stats: Option<&'static Stats>,
    /// One for all clones of this.
    hold: Arc<Hold>,
}

/// Blocks of a disk that are held, until this is dropped.
struct Hold {
    disk: Arc<dyn BlockDevice>,
    blocks: Range<u64>,
    /// What `BlockDevice::hold` gave.
    known_losses: u32,
}

impl Hold {
    fn new(disk: &Arc<dyn BlockDevice>, blocks: Range<u64>) -> Result<Arc<Self>, &'static str> {
        let known_losses = disk.hold(blocks.clone());
        Ok(Arc::try_new(Self { disk: disk.clone(), blocks, known_losses }).map_err(|_| "no memory for a partition")?)
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.disk.release(self.blocks.clone());
    }
}

impl Partition {
    pub fn new(disk: Box<dyn BlockDevice>, first: u64, sectors: u64) -> Result<Self, &'static str> {
        let size = disk.block_size();
        let capacity = disk.num_blocks();
        if !matches!(size, 512 | 4096) || capacity.checked_mul(size as u64).is_none() {
            return Err("the disk's logical geometry is not supported");
        }
        if sectors == 0 || first.checked_add(sectors).is_none_or(|end| end > capacity) {
            return Err("the partition does not fit its disk");
        }
        let disk: Arc<dyn BlockDevice> = Arc::from(disk);
        let stats = stats::of(disk.extent().disk, first);
        let hold = Hold::new(&disk, first..first + sectors)?;
        Ok(Self { disk, first, sectors, stats, hold })
    }

    /// A partition-relative view sharing the same fenced backend.
    #[cfg(any(target_arch = "x86_64", test))]
    pub(crate) fn slice(&self, first: u64, sectors: u64) -> Result<Self, &'static str> {
        if sectors == 0 || first.checked_add(sectors).is_none_or(|end| end > self.sectors) {
            return Err("the fixture slice does not fit its partition");
        }
        let first = self.first + first;
        let stats = stats::of(self.disk.extent().disk, first);
        let hold = Hold::new(&self.disk, first..first + sectors)?;
        Ok(Self { disk: self.disk.clone(), first, sectors, stats, hold })
    }

    #[cfg(any(target_arch = "x86_64", test))]
    pub(crate) fn limit_to(&mut self, sectors: u64) -> Result<(), &'static str> {
        if sectors == 0 || sectors > self.sectors {
            return Err("the root image does not fit its partition");
        }
        self.sectors = sectors;
        Ok(())
    }

    pub fn first(&self) -> u64 {
        self.first
    }

    pub fn last(&self) -> u64 {
        self.first + self.sectors - 1
    }

    fn span(&self, start: u64, count: usize) -> Result<u64, BlockError> {
        let count = u64::try_from(count).map_err(|_| BlockError::OutOfBounds)?;
        let end = start.checked_add(count).ok_or(BlockError::OutOfBounds)?;
        if end > self.sectors {
            return Err(BlockError::OutOfBounds);
        }
        Ok(self.first + start)
    }
}

impl BlockDevice for Partition {
    fn is_read_only(&self) -> bool {
        self.disk.is_read_only()
    }

    fn stacked(&self) -> bool {
        self.disk.stacked()
    }

    fn hardware_disk(&self) -> Option<HardwareDisk> {
        self.disk.hardware_disk()
    }

    /// Distinct from the whole disk's and from another partition's of the same disk.
    fn identity(&self) -> usize {
        self.disk.identity()
            ^ (self.first as usize).rotate_left(23)
            ^ (self.sectors as usize).rotate_left(41)
            ^ 0x5041_5254
    }

    fn extent(&self) -> Extent {
        Extent { disk: self.disk.extent().disk, first: self.first, sectors: self.sectors }
    }

    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let at = self.span(block, 1)?;
        let request = Request::begin(self.stats, Kind::Read);
        self.disk.read_block(at, buf)?;
        request.completed(self.block_size());
        Ok(())
    }

    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        let at = self.span(start, count)?;
        let request = Request::begin(self.stats, Kind::Read);
        self.disk.read_blocks(at, count, buf)?;
        request.completed(count * self.block_size());
        Ok(())
    }

    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        let at = self.span(block, 1)?;
        let request = Request::begin(self.stats, Kind::Write);
        self.disk.write_block(at, buf)?;
        request.completed(self.block_size());
        Ok(())
    }

    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let at = self.span(start, count)?;
        let request = Request::begin(self.stats, Kind::Write);
        self.disk.write_blocks(at, count, buf)?;
        request.completed(count * self.block_size());
        Ok(())
    }

    fn topology(&self) -> super::topology::Topology {
        self.disk.topology()
    }

    fn max_single_write_bytes(&self) -> usize {
        self.disk.max_single_write_bytes()
    }

    fn max_write_window_bytes(&self) -> usize {
        self.disk.max_write_window_bytes()
    }

    fn start_write(&self, start: u64, buf: &[u8]) -> Result<Option<crate::block::WriteTicket>, BlockError> {
        let size = self.disk.block_size();
        if size == 0 || buf.len() % size != 0 { return Err(BlockError::IoError); }
        let at = self.span(start, buf.len() / size)?;
        let request = Request::begin(self.stats, Kind::Write);
        let ticket = self.disk.start_write(at, buf)?;
        if ticket.is_some() { request.started() } else { request.completed(buf.len()) }
        Ok(ticket)
    }

    fn finish_write(&self, ticket: crate::block::WriteTicket) -> Result<(), BlockError> {
        let bytes = ticket.bytes;
        let result = self.disk.finish_write(ticket);
        stats::finish_started(self.stats, bytes, result.is_ok());
        result
    }

    fn max_started_write_bytes(&self) -> usize {
        self.disk.max_started_write_bytes()
    }

    fn discard(&self, start: u64, count: u64) -> Result<(), BlockError> {
        let count = usize::try_from(count).map_err(|_| BlockError::OutOfBounds)?;
        let at = self.span(start, count)?;
        self.disk.discard(at, count as u64)
    }

    fn block_size(&self) -> usize {
        self.disk.block_size()
    }

    fn num_blocks(&self) -> u64 {
        self.sectors
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.disk.flush_since(self.hold.known_losses, self.first..self.first + self.sectors)
    }

    fn flush_since(&self, known: u32, blocks: Range<u64>) -> Result<(), BlockError> {
        self.disk.flush_since(known, self.first + blocks.start..self.first + blocks.end)
    }

    fn hold(&self, blocks: Range<u64>) -> u32 {
        self.disk.hold(self.first + blocks.start..self.first + blocks.end)
    }

    fn release(&self, blocks: Range<u64>) {
        self.disk.release(self.first + blocks.start..self.first + blocks.end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;
    use alloc::vec;
    use alloc::vec::Vec;
    use spin::Mutex;

    /// `stats` keeps a disk's counters until shutdown, and a kernel disk
    /// lives that long. A fixture disk is freed when its case ends, so an identity
    /// taken from its address can return for a later case's disk, with the
    /// earlier case's counts. Each fixture disk is numbered instead, as
    /// `MemoryDevice` is.
    struct Disk(Arc<Mutex<Vec<u8>>>, usize);

    impl Disk {
        fn new(bytes: Arc<Mutex<Vec<u8>>>) -> Box<Self> {
            use core::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0x5054_0000_0000_0000);
            Box::new(Self(bytes, NEXT.fetch_add(1, Ordering::Relaxed)))
        }
    }

    impl BlockDevice for Disk {
        fn identity(&self) -> usize { self.1 }
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            self.read_blocks(block, 1, buf)
        }
        fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
            let at = start as usize * 512;
            buf[..count * 512].copy_from_slice(&self.0.lock()[at..at + count * 512]);
            Ok(())
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
            self.write_blocks(block, 1, buf)
        }
        fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
            let at = start as usize * 512;
            self.0.lock()[at..at + count * 512].copy_from_slice(&buf[..count * 512]);
            Ok(())
        }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { (self.0.lock().len() / 512) as u64 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    #[test]
    fn a_later_fixture_disk_starts_with_counters_of_its_own() {
        for _ in 0..2 {
            let disk = Disk::new(Arc::new(Mutex::new(vec![0u8; 100 * 512])));
            let part = Partition::new(disk, 10, 20).unwrap();
            part.write_blocks(0, 2, &[7u8; 1024]).unwrap();
            assert_eq!(stats::of(part.extent().disk, 10).unwrap().fields()[4], 1);
        }
    }

    /// A disk with this many losses, all of them of block 60, and told to some
    /// holder. It has the blocks that are held.
    #[derive(Clone, Default)]
    struct Forgetful(Arc<core::sync::atomic::AtomicU32>, Arc<Mutex<Vec<Range<u64>>>>);

    impl BlockDevice for Forgetful {
        fn read_block(&self, _: u64, _: &mut [u8]) -> Result<(), BlockError> { Ok(()) }
        fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> { Ok(()) }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { 100 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
        fn flush_since(&self, known: u32, blocks: Range<u64>) -> Result<(), BlockError> {
            let losses = self.0.load(core::sync::atomic::Ordering::Relaxed);
            if !blocks.contains(&60) || losses == known { Ok(()) } else { Err(BlockError::IoError) }
        }
        fn hold(&self, blocks: Range<u64>) -> u32 {
            self.1.lock().push(blocks);
            self.0.load(core::sync::atomic::Ordering::Relaxed)
        }
        fn release(&self, blocks: Range<u64>) {
            let mut held = self.1.lock();
            let at = held.iter().position(|held| *held == blocks).expect("these blocks are held");
            held.remove(at);
        }
    }

    #[test]
    fn a_partition_is_told_of_the_losses_in_its_own_blocks() {
        let disk = Forgetful::default();
        disk.0.store(3, core::sync::atomic::Ordering::Relaxed);
        let whole = Partition::new(Box::new(disk.clone()), 0, 100).unwrap();
        let (one, two) = (whole.slice(0, 50).unwrap(), whole.slice(50, 50).unwrap());
        assert_eq!((one.flush(), two.flush()), (Ok(()), Ok(())), "a loss from before they were opened");
        disk.0.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        for _ in 0..2 {
            assert_eq!((one.flush(), two.flush()), (Ok(()), Err(BlockError::IoError)));
        }
        let again = Partition::new(Box::new(disk), 50, 50).unwrap();
        assert_eq!(again.flush(), Ok(()));
    }

    #[test]
    fn a_partition_holds_its_blocks_until_the_last_clone_of_it_is_gone() {
        let disk = Forgetful::default();
        let held = || disk.1.lock().clone();
        let mut one = Partition::new(Box::new(disk.clone()), 10, 50).unwrap();
        // A partition of a partition, as a mounted image's is.
        let inner = Partition::new(Box::new(one.clone()), 5, 10).unwrap();
        one.limit_to(20).unwrap();
        assert_eq!(held(), [10..60, 15..25]);
        drop(one);
        assert_eq!(held(), [10..60, 15..25]);
        drop(inner);
        assert_eq!(held(), []);
    }

    #[test]
    fn requests_are_relative_and_stay_inside() {
        let bytes = Arc::new(Mutex::new(vec![0u8; 100 * 512]));
        let part = Partition::new(Disk::new(bytes.clone()), 10, 20).unwrap();
        part.write_blocks(0, 2, &[7u8; 1024]).unwrap();
        assert_eq!(bytes.lock()[10 * 512], 7);
        assert_eq!(bytes.lock()[12 * 512], 0);
        assert_eq!(part.write_blocks(19, 2, &[7u8; 1024]), Err(BlockError::OutOfBounds));
        assert_eq!(part.write_block(20, &[7u8; 512]), Err(BlockError::OutOfBounds));
        assert_eq!(part.read_blocks(u64::MAX, 1, &mut [0u8; 512]), Err(BlockError::OutOfBounds));
        assert_eq!(part.num_blocks(), 20);
        assert_eq!((part.first(), part.last()), (10, 29));
        assert!(Partition::new(Disk::new(bytes), 90, 20).is_err());
    }

    #[test]
    fn a_partition_reports_its_place_on_the_disk_and_its_own_transfers() {
        let disk = Disk::new(Arc::new(Mutex::new(vec![0u8; 100 * 512])));
        let part = Box::new(Partition::new(disk, 10, 20).unwrap());
        let extent = Extent { disk: part.disk.identity(), first: 10, sectors: 20 };
        assert_eq!(part.extent(), extent);
        let fields = || stats::of(extent.disk, 10).unwrap().fields();
        part.write_blocks(0, 2, &[7u8; 1024]).unwrap();
        part.read_block(1, &mut [0u8; 512]).unwrap();
        assert!(part.read_block(20, &mut [0u8; 512]).is_err());
        assert_eq!((fields()[0], fields()[2], fields()[4], fields()[6]), (1, 1, 1, 2));
        // A read-only view of it covers the same sectors.
        assert_eq!(super::super::read_only::device(part).extent(), extent);
    }
}
