//! Sectors of 512 bytes on a disk with larger blocks.
//!
//! The ext2 driver counts in sectors of 512 bytes. On a disk with blocks of
//! 4096 bytes it runs over this, which turns whole blocks into the disk's own
//! requests, and reads, changes, and writes back a block for a part of one:
//! the superblock is such a part. ext2(5) blocks are as large as the disk's
//! there, so nothing else is.

use crate::block::{BlockDevice, BlockError};
use crate::sync::SleepLock;
use alloc::boxed::Box;
use alloc::vec::Vec;

const SECTOR: usize = 512;

struct Sectors {
    disk: Box<dyn BlockDevice>,
    /// Sectors in a block of the disk.
    each: usize,
    /// Held by every write: one that changes a part of a block must not undo
    /// another's.
    writing: SleepLock<()>,
}

/// `disk` with sectors of 512 bytes.
pub fn of(disk: Box<dyn BlockDevice>) -> Result<Box<dyn BlockDevice>, &'static str> {
    let block = disk.block_size();
    if block == SECTOR {
        return Ok(disk);
    }
    if block == 0 || block % SECTOR != 0 {
        return Err("ext2 requires disk blocks of whole 512-byte sectors");
    }
    let sectors = Sectors { disk, each: block / SECTOR, writing: SleepLock::new(()) };
    Ok(Box::try_new(sectors).map_err(|_| "No memory for ext2 mount")?)
}

fn buffer(bytes: usize) -> Result<Vec<u8>, BlockError> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(bytes).map_err(|_| BlockError::OutOfMemory)?;
    buffer.resize(bytes, 0);
    Ok(buffer)
}

impl Sectors {
    /// `count` sectors from `start`: the first block that has some of them, how
    /// many do, and where in these the bytes begin.
    fn blocks(&self, start: u64, count: usize, len: usize) -> Result<(u64, usize, usize), BlockError> {
        if count.checked_mul(SECTOR).is_none_or(|bytes| len < bytes) {
            return Err(BlockError::IoError);
        }
        if start.checked_add(count as u64).is_none_or(|end| end > self.num_blocks()) {
            return Err(BlockError::OutOfBounds);
        }
        let skip = (start % self.each as u64) as usize;
        Ok((start / self.each as u64, (skip + count).div_ceil(self.each), skip * SECTOR))
    }

    fn whole(&self, count: usize, skip: usize) -> bool {
        skip == 0 && count % self.each == 0
    }
}

impl BlockDevice for Sectors {
    fn is_read_only(&self) -> bool { self.disk.is_read_only() }
    fn stacked(&self) -> bool { self.disk.stacked() }
    fn identity(&self) -> usize { self.disk.identity() }
    fn extent(&self) -> crate::block::claims::Extent { self.disk.extent() }
    fn hardware_disk(&self) -> Option<crate::block::HardwareDisk> { self.disk.hardware_disk() }
    fn max_single_write_bytes(&self) -> usize { self.disk.max_single_write_bytes() }
    fn max_write_window_bytes(&self) -> usize { self.disk.max_write_window_bytes() }
    fn block_size(&self) -> usize { SECTOR }
    fn num_blocks(&self) -> u64 { self.disk.num_blocks().saturating_mul(self.each as u64) }
    fn flush(&self) -> Result<(), BlockError> { self.disk.flush() }

    fn read_block(&self, sector: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(sector, 1, buf)
    }

    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        let (first, blocks, skip) = self.blocks(start, count, buf.len())?;
        if self.whole(count, skip) {
            return self.disk.read_blocks(first, blocks, &mut buf[..count * SECTOR]);
        }
        let mut bytes = buffer(blocks * self.each * SECTOR)?;
        self.disk.read_blocks(first, blocks, &mut bytes)?;
        buf[..count * SECTOR].copy_from_slice(&bytes[skip..][..count * SECTOR]);
        Ok(())
    }

    fn write_block(&self, sector: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(sector, 1, buf)
    }

    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let (first, blocks, skip) = self.blocks(start, count, buf.len())?;
        let whole = self.whole(count, skip);
        let mut bytes = if whole { Vec::new() } else { buffer(blocks * self.each * SECTOR)? };
        let _writing = self.writing.lock();
        if whole {
            return self.disk.write_blocks(first, blocks, &buf[..count * SECTOR]);
        }
        self.disk.read_blocks(first, blocks, &mut bytes)?;
        bytes[skip..][..count * SECTOR].copy_from_slice(&buf[..count * SECTOR]);
        self.disk.write_blocks(first, blocks, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;
    use alloc::vec;
    use crate::sync::SleepLock as Mutex;

    /// A disk that refuses a buffer that is not whole blocks.
    struct Disk(Arc<Mutex<Vec<u8>>>, usize);

    impl BlockDevice for Disk {
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            assert_eq!(buf.len(), self.1);
            buf.copy_from_slice(&self.0.lock()[block as usize * self.1..][..self.1]);
            Ok(())
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
            assert_eq!(buf.len(), self.1);
            self.0.lock()[block as usize * self.1..][..self.1].copy_from_slice(buf);
            Ok(())
        }
        fn block_size(&self) -> usize { self.1 }
        fn num_blocks(&self) -> u64 { (self.0.lock().len() / self.1) as u64 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    #[test]
    fn sectors_lie_where_they_do_on_a_disk_of_sectors() {
        let start: Vec<u8> = (0..4 * 4096).map(|at| (at / 7) as u8).collect();
        for (sector, count) in [(2, 2), (0, 8), (8, 16), (7, 10), (31, 1), (0, 32)] {
            let bytes = Arc::new(Mutex::new(start.clone()));
            let disk = of(Box::new(Disk(bytes.clone(), 4096))).unwrap();
            assert_eq!((disk.block_size(), disk.num_blocks()), (512, 32));
            let (at, len) = (sector as usize * 512, count * 512);
            let mut read = vec![0; len];
            disk.read_blocks(sector, count, &mut read).unwrap();
            assert_eq!(read, start[at..at + len]);
            disk.write_blocks(sector, count, &vec![0xee; len]).unwrap();
            let mut expected = start.clone();
            expected[at..at + len].fill(0xee);
            assert!(*bytes.lock() == expected, "{count} sectors at {sector}");
        }
        let disk = of(Box::new(Disk(Arc::new(Mutex::new(start)), 4096))).unwrap();
        assert_eq!(disk.write_blocks(31, 2, &[0; 1024]), Err(BlockError::OutOfBounds));
    }
}
