#![cfg_attr(not(test), no_std)]
#![feature(allocator_api)]

extern crate alloc;

#[path = "../../../libs/libbreenix/src/crypto/sha256.rs"]
pub mod sha256;

// Under cfg(test) these kernel sources compile hooks that the host-test crates
// call (tools/breenfs-host-tests, tools/vfs-host-tests); this crate's own tests do not.
#[cfg_attr(test, allow(dead_code))]
#[path = "../../../kernel/src/fs/breenfs/btree.rs"]
pub mod btree;

#[path = "../../../kernel/src/fs/breenfs/format.rs"]
pub mod format;

#[path = "../../../kernel/src/fs/breenfs/crc32c.rs"]
pub mod crc32c;
#[path = "../../../kernel/src/fs/breenfs/deferred.rs"]
pub mod deferred;
#[path = "../../../kernel/src/random/siphash.rs"]
pub mod siphash;

#[cfg_attr(test, allow(dead_code))]
#[path = "../../../kernel/src/fs/breenfs/commit.rs"]
pub mod commit;
pub mod populate;
#[cfg_attr(test, allow(dead_code))]
#[path = "../../../kernel/src/fs/breenfs/ops.rs"]
pub mod ops;
#[path = "../../../kernel/src/fs/breenfs/ordered.rs"]
pub mod ordered;
#[path = "../../../kernel/src/fs/breenfs/recover.rs"]
pub mod recover;
#[path = "../../../kernel/src/fs/breenfs/recovery_service.rs"]
pub mod recovery_service;
#[path = "../../../kernel/src/fs/breenfs/reserve.rs"]
pub mod reserve;
#[path = "../../../kernel/src/fs/breenfs/space.rs"]
pub mod space;
#[path = "../../../kernel/src/fs/breenfs/journal.rs"]
pub mod journal;
#[path = "../../../kernel/src/fs/breenfs/journal_apply.rs"]
pub mod journal_apply;
#[path = "../../../kernel/src/fs/breenfs/front.rs"]
pub mod front;
#[cfg_attr(test, allow(dead_code))]
#[path = "../../../kernel/src/fs/breenfs/txn.rs"]
pub mod txn;

/// Convert an exclusively held, offline image. Already journalled images
/// keep their current checkpoint; a rejected journal slot bars conversion.
pub fn convert_journal(device: &dyn block::BlockDevice) -> Result<Option<format::Superblock>, commit::Error> {
    let chosen = recover::recover_detailed(device, false, None)
        .map_err(|failure| failure.error)?
        .into_superblock(true)?;
    if chosen.journal().is_some() {
        return Ok(Some(chosen));
    }
    journal_apply::add_region(device, chosen, journal::DEFAULT_REGION_BLOCKS)
}

#[path = "../../../kernel/src/block/read_failure.rs"]
pub mod read_failure;

/// Synchronous device surface used by the shared no_std writer.
pub mod block {
    pub use crate::read_failure;
    use read_failure::VirtioReadFailure;
    pub use crate::buffer_cache as cache;
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum BlockError {
        IoError,
        KillClaimed,
        VirtioRead(VirtioReadFailure),
        AhciRead(read_failure::AhciReadError),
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
        /// As the kernel trait: whether its sectors are another filesystem's file.
        fn stacked(&self) -> bool {
            false
        }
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
        fn max_single_write_bytes(&self) -> usize { 0 }
        fn max_write_window_bytes(&self) -> usize { 0 }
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

#[cfg(test)]
mod tests {
    mod crc32c {
        #[test]
        fn rfc3720_vector() {
            use crate::crc32c::{checksum, Crc32c};
            assert_eq!(checksum(b"123456789"), 0xe306_9283);
            assert_eq!(checksum(&[0; 32]), 0x8a91_36aa);
            assert_eq!(checksum(&[0xff; 32]), 0x62a8_ab43);
            let mut crc = Crc32c::new();
            crc.update(b"1234");
            crc.update(b"");
            crc.update(b"56789");
            assert_eq!(crc.finish(), 0xe306_9283);
        }
    }

    mod siphash {
        #[test]
        fn reference_vector() {
            let key = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
            let message = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14];
            assert_eq!(crate::siphash::hash(&key, &message), 0xa129_ca61_49be_45e5);
        }
    }
}

#[path = "../../../kernel/src/block/cache.rs"]
pub mod buffer_cache;
pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

#[path = "../../../kernel/src/fs/breenfs/preempt.rs"]
pub mod preempt;

/// The kernel's lock names over host locks: this offline tool has no
/// preemption depth to raise.
pub mod sync {
    pub type SpinLock<T> = spin::Mutex<T>;
}

/// Under `cfg(test)` commit.rs and space.rs ask the kernel's checkpoint
/// workspace whether one is active. This crate does not compile the workspace
/// (kernel/src/memory/checkpoint.rs), so the answers are the kernel's own for an
/// idle workspace (`ACTIVE == 0`) and the same as the tool's non-test build.
#[cfg(test)]
mod checkpoint {
    pub(crate) fn using_scratch() -> bool {
        false
    }
    pub(crate) fn persistent<T>(run: impl FnOnce() -> T) -> T {
        run()
    }
    pub(crate) fn using_credit() -> bool {
        false
    }
}
