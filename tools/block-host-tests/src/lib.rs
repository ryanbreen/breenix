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

    /// Mirrors kernel/src/block/mod.rs `WriteTicket`.
    #[must_use]
    #[derive(Debug)]
    pub struct WriteTicket {
        pub slot: usize,
        pub token: u64,
        pub record: usize,
        pub bytes: usize,
    }
    pub trait BlockDevice: Send + Sync {
        fn cache_units(&self) -> usize { 1 }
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
        /// Mirrors kernel/src/block/mod.rs: the default writes synchronously.
        fn start_write(&self, start_block: u64, buf: &[u8]) -> Result<Option<WriteTicket>, BlockError> {
            let size = self.block_size();
            if size == 0 || buf.len() % size != 0 { return Err(BlockError::IoError); }
            self.write_blocks(start_block, buf.len() / size, buf).map(|()| None)
        }
        fn finish_write(&self, ticket: WriteTicket) -> Result<(), BlockError> {
            let _ = ticket;
            Err(BlockError::IoError)
        }

        /// Largest write `start_write` leaves on the device after it returns; 0
        /// when it writes synchronously (the default), so a caller keeps its own
        /// windowed writes instead of splitting them into started chains.
        fn max_started_write_bytes(&self) -> usize { 0 }
    }
}

std::thread_local! {
    static MASKED: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}
/// The sections that this thread ran with interrupts masked, in the kernel.
#[cfg(test)]
fn masked_sections() -> usize { MASKED.with(core::cell::Cell::get) }
pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    MASKED.with(|masked| masked.set(masked.get() + 1));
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
    // Sectors 4 to 27 span pages 0 to 3, which this device has not written.
    let bytes = [0x6b; 24 * SECTOR];
    let (written, refused) = fail_alloc::fail_nth(0, || disk.write_blocks(4, 24, &bytes));
    assert_eq!((written, refused), (Ok(()), false), "the write asked the heap for memory");
    let mut read = [0; 24 * SECTOR];
    disk.read_blocks(4, 24, &mut read).unwrap();
    assert_eq!(read, bytes);
}

// The device takes its pages at setup: a refusal there, of the page vector
// or of a page, is OutOfMemory.
#[test]
fn ram_disk_setup_refusal_is_out_of_memory() {
    use memory_device::MemoryDevice;

    for nth in [0, 1, 4096] {
        let (made, refused) = fail_alloc::fail_nth(nth, MemoryDevice::new);
        assert!(refused, "setup made no allocation {nth}");
        assert!(matches!(made, Err(BlockError::OutOfMemory)), "refusal {nth} was not OutOfMemory");
    }
}
