//! Host execution of the shared block cache, with a recording synchronous device.
#![feature(allocator_api)]
extern crate alloc;

// Host fixture for the BlockDevice surface used by cache.rs, following ext2-host-tests.
pub mod block {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BlockError {
        IoError,
        OutOfMemory,
        OutOfBounds,
    }

    pub trait BlockDevice: Send + Sync {
        fn identity(&self) -> usize {
            self as *const Self as *const () as usize
        }
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError>;
        /// Mirrors kernel/src/block/mod.rs: one read_block per block by default.
        fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
            let size = self.block_size();
            if buf.len() < count.saturating_mul(size) {
                return Err(BlockError::IoError);
            }
            for i in 0..count {
                self.read_block(start + i as u64, &mut buf[i * size..(i + 1) * size])?;
            }
            Ok(())
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError>;
        /// Mirrors kernel/src/block/mod.rs: one write_block per block by default.
        fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
            let size = self.block_size();
            if buf.len() < count.checked_mul(size).ok_or(BlockError::IoError)? {
                return Err(BlockError::IoError);
            }
            for i in 0..count {
                self.write_block(start + i as u64, &buf[i * size..(i + 1) * size])?;
            }
            Ok(())
        }
        fn block_size(&self) -> usize;
        fn num_blocks(&self) -> u64;
        fn flush(&self) -> Result<(), BlockError>;
    }
}

pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

#[path = "../../../kernel/src/block/cache.rs"]
pub mod buffer_cache;
pub use buffer_cache as cache;

#[cfg(test)]
#[path = "cache.rs"]
mod cache_tests;
#[cfg(test)]
mod recording;

#[path = "../../../kernel/src/block/cache_report.rs"]
pub mod cache_report;
#[cfg(test)]
mod report;

#[cfg(test)]
#[path = "../../../userspace/programs/src/cache_reread.rs"]
mod cache_reread;

#[cfg(test)]
#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;

#[cfg(test)]
#[path = "../../../kernel/src/block/memory_device.rs"]
mod memory_device;

#[cfg(test)]
use block::{BlockDevice, BlockError};

// Review C1 on #3362 (DEV-93(3)): a block driver must not allocate to admit
// a write after setup. A publication's write to a never-written page of the
// volatile /tmp and /run device must complete with the heap refusing.
#[test]
fn ram_disk_first_write_to_a_page_makes_no_allocation() {
    use memory_device::MemoryDevice;

    const SECTOR: usize = 512;
    let disk = MemoryDevice::new().unwrap();
    // Three pages, none written before.
    let bytes = [0x6b; 24 * SECTOR];
    let (written, refused) = fail_alloc::fail_nth(0, || disk.write_blocks(4, 24, &bytes));
    assert_eq!((written, refused), (Ok(()), false), "the write asked the heap for memory");
    let mut read = [0; 24 * SECTOR];
    disk.read_blocks(4, 24, &mut read).unwrap();
    assert_eq!(read, bytes);
}

#[test]
fn ram_disk_reserves_all_pages_before_changing_any_sector() {
    use memory_device::MemoryDevice;

    const SECTOR: usize = 512;
    // Cross two page boundaries, starting on a page that already has data.
    let replacement = [0x5a; 10 * SECTOR];
    let mut refusals = 0;
    for nth in 0.. {
        let disk = MemoryDevice::new().unwrap();
        disk.write_block(7, &[0x31; SECTOR]).unwrap();
        let (written, failed) =
            fail_alloc::fail_nth(nth, || disk.write_blocks(7, 10, &replacement));
        let mut bytes = [0; 10 * SECTOR];
        disk.read_blocks(7, 10, &mut bytes).unwrap();
        if !failed {
            assert_eq!(written, Ok(()));
            assert_eq!(bytes, replacement);
            break;
        }
        assert_eq!(bytes[..SECTOR], [0x31; SECTOR]);
        assert_eq!(bytes[SECTOR..], [0; 9 * SECTOR]);
        assert_eq!(written, Err(BlockError::IoError));
        disk.write_blocks(7, 10, &replacement).unwrap();
        disk.read_blocks(7, 10, &mut bytes).unwrap();
        assert_eq!(bytes, replacement);
        refusals += 1;
    }
    assert!(refusals >= 2);
}
