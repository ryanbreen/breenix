//! One GPT partition of a hardware disk as a block device: LBA 0 is the partition's first sector, and a request
//! past its last sector is refused before it reaches the disk (docs/metal/README.md, "Boot intents and root
//! selection"). The write fence (`write_policy`) still checks each write the driver receives.

use alloc::boxed::Box;
use alloc::sync::Arc;

use super::{BlockDevice, BlockError, HardwareDisk};

#[derive(Clone)]
pub struct Partition {
    disk: Arc<dyn BlockDevice>,
    first: u64,
    sectors: u64,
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
        Ok(Self { disk: Arc::from(disk), first, sectors })
    }

    /// A partition-relative view sharing the same fenced backend.
    pub(super) fn slice(&self, first: u64, sectors: u64) -> Result<Self, &'static str> {
        if sectors == 0 || first.checked_add(sectors).is_none_or(|end| end > self.sectors) {
            return Err("the fixture slice does not fit its partition");
        }
        Ok(Self { disk: self.disk.clone(), first: self.first + first, sectors })
    }

    pub(super) fn limit_to(&mut self, sectors: u64) -> Result<(), &'static str> {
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

    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.disk.read_block(self.span(block, 1)?, buf)?;
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        crate::task::usage::io(false, self.disk.block_size());
        Ok(())
    }

    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        self.disk.read_blocks(self.span(start, count)?, count, buf)?;
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        crate::task::usage::io(false, count * self.disk.block_size());
        Ok(())
    }

    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.disk.write_block(self.span(block, 1)?, buf)?;
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        crate::task::usage::io(true, self.disk.block_size());
        Ok(())
    }

    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        self.disk.write_blocks(self.span(start, count)?, count, buf)?;
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        crate::task::usage::io(true, count * self.disk.block_size());
        Ok(())
    }

    fn max_single_write_bytes(&self) -> usize {
        self.disk.max_single_write_bytes()
    }

    fn max_write_window_bytes(&self) -> usize {
        self.disk.max_write_window_bytes()
    }

    fn start_write(&self, start: u64, buf: &[u8]) -> Result<Option<crate::block::WriteTicket>, BlockError> {
        let size = self.disk.block_size();
        if size == 0 || buf.len() % size != 0 {
            return Err(BlockError::IoError);
        }
        let ticket = self.disk.start_write(self.span(start, buf.len() / size)?, buf)?;
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        if ticket.is_some() {
            crate::task::usage::io(true, buf.len());
        }
        Ok(ticket)
    }

    fn finish_write(&self, ticket: crate::block::WriteTicket) -> Result<(), BlockError> {
        self.disk.finish_write(ticket)
    }

    fn max_started_write_bytes(&self) -> usize {
        self.disk.max_started_write_bytes()
    }

    fn block_size(&self) -> usize {
        self.disk.block_size()
    }

    fn num_blocks(&self) -> u64 {
        self.sectors
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.disk.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;
    use alloc::vec;
    use alloc::vec::Vec;
    use spin::Mutex;

    struct Disk(Arc<Mutex<Vec<u8>>>);

    impl BlockDevice for Disk {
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
    fn requests_are_relative_and_stay_inside() {
        let bytes = Arc::new(Mutex::new(vec![0u8; 100 * 512]));
        let part = Partition::new(Box::new(Disk(bytes.clone())), 10, 20).unwrap();
        part.write_blocks(0, 2, &[7u8; 1024]).unwrap();
        assert_eq!(bytes.lock()[10 * 512], 7);
        assert_eq!(bytes.lock()[12 * 512], 0);
        assert_eq!(part.write_blocks(19, 2, &[7u8; 1024]), Err(BlockError::OutOfBounds));
        assert_eq!(part.write_block(20, &[7u8; 512]), Err(BlockError::OutOfBounds));
        assert_eq!(part.read_blocks(u64::MAX, 1, &mut [0u8; 512]), Err(BlockError::OutOfBounds));
        assert_eq!(part.num_blocks(), 20);
        assert_eq!((part.first(), part.last()), (10, 29));
        assert!(Partition::new(Box::new(Disk(bytes)), 90, 20).is_err());
    }
}
