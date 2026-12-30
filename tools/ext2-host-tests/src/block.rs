#[path = "../../../kernel/src/block/read_failure.rs"]
pub mod read_failure;
use read_failure::VirtioReadFailure;
use core::fmt;
/// Mirrors kernel/src/block/mod.rs `WriteTicket`.
#[must_use]
#[derive(Debug)]
pub struct WriteTicket {
    pub slot: usize,
    pub token: u64,
    pub record: usize,
    pub bytes: usize,
}
/// Generic block device interface
///
/// This trait provides a uniform interface for block-based storage devices.
/// Block sizes are device-specific (typically 512 bytes for raw sectors,
/// but filesystems may use 1024, 2048, or 4096 byte blocks).
pub trait BlockDevice: Send + Sync {
    fn cache_units(&self) -> usize { 1 }
    fn is_read_only(&self) -> bool { false }
    fn stacked(&self) -> bool { false }
    fn hardware_disk(&self) -> Option<HardwareDisk> { None }
    fn topology(&self) -> topology::Topology { topology::Topology::plain(self.block_size() as u32) }
    fn names(&self) -> Option<topology::Names> { None }

    /// Stable allocation-quarantine identity, retained by operation-local wrappers.
    fn identity(&self) -> usize { self as *const Self as *const () as usize }

    /// The sectors of which disk this device covers (`claims`): a whole disk
    /// unless the device is a partition.
    fn extent(&self) -> claims::Extent {
        claims::Extent { disk: self.identity(), first: 0, sectors: self.num_blocks() }
    }

    /// Read a block into the provided buffer
    ///
    /// # Arguments
    /// * `block_num` - The block number to read (0-indexed)
    /// * `buf` - Buffer to read into (must be at least `block_size()` bytes)
    ///
    /// # Errors
    /// Returns `BlockError::OutOfBounds` if block_num >= num_blocks()
    /// Returns `BlockError::IoError` if the read operation fails
    fn read_block(&self, block_num: u64, buf: &mut [u8]) -> Result<(), BlockError>;

    fn read_block_for_update(&self, block_num: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.read_block(block_num, buf)
    }

    /// Read consecutive blocks into the provided buffer.
    ///
    /// The default implementation preserves compatibility for simple block
    /// devices. Drivers with native multi-block commands should override this
    /// to avoid issuing one hardware command per sector.
    fn read_blocks(
        &self,
        start_block: u64,
        block_count: usize,
        buf: &mut [u8],
    ) -> Result<(), BlockError> {
        let block_size = self.block_size();
        if buf.len() < block_count.saturating_mul(block_size) {
            return Err(BlockError::IoError);
        }

        for i in 0..block_count {
            self.read_block(
                start_block + i as u64,
                &mut buf[i * block_size..(i + 1) * block_size],
            )?;
        }

        Ok(())
    }

    /// Write a block from the provided buffer
    ///
    /// # Arguments
    /// * `block_num` - The block number to write (0-indexed)
    /// * `buf` - Buffer to write from (must be at least `block_size()` bytes)
    ///
    /// # Errors
    /// Returns `BlockError::OutOfBounds` if block_num >= num_blocks()
    /// Returns `BlockError::IoError` if the write operation fails
    fn write_block(&self, block_num: u64, buf: &[u8]) -> Result<(), BlockError>;


    /// Write consecutive blocks, using one command per sector unless the
    /// backend supplies a native multi-block implementation.
    fn write_blocks(&self, start_block: u64, block_count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let block_size = self.block_size();
        let byte_count = block_count.checked_mul(block_size).ok_or(BlockError::IoError)?;
        if buf.len() < byte_count { return Err(BlockError::IoError); }
        for i in 0..block_count {
            self.write_block(start_block + i as u64, &buf[i * block_size..(i + 1) * block_size])?;
        }
        Ok(())
    }

    /// `write_blocks` of a filesystem that says what the blocks are to it. A
    /// device that holds writes back orders them by that, and one that does not
    /// writes them now.
    fn write_as(&self, role: write_behind::Role, start_block: u64, block_count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let _ = role;
        self.write_blocks(start_block, block_count, buf)
    }

    /// Whether a write can stay in memory until a flush, or for some seconds.
    fn holds_back(&self) -> bool { false }

    /// Set the bits of `map`, a filesystem's bitmap from block `start_block` on, that
    /// were cleared, and that a loss of power could still set again.
    fn keep_freed(&self, start_block: u64, map: &mut [u8]) { let _ = (start_block, map); }

    /// An error for blocks that a filesystem is made of itself, which no file has: they
    /// are damage where one is given out, given back, or written for a file.
    fn check_place(&self, start_block: u64, block_count: usize) -> Result<(), BlockError> {
        let _ = (start_block, block_count);
        Ok(())
    }

    fn max_single_write_bytes(&self) -> usize { 0 }

    /// As the kernel trait (kernel/src/block/mod.rs): bytes one call can keep
    /// in flight across several write chains; 0 keeps the buffered path.
    fn max_write_window_bytes(&self) -> usize { 0 }

    /// Get the block size in bytes
    ///
    /// This is the native block size for this device. For raw sector devices,
    /// this is typically 512 bytes. Filesystems may use larger block sizes
    /// (1024, 2048, 4096) and perform multiple sector reads/writes as needed.
    fn block_size(&self) -> usize;

    /// Get the total number of blocks on the device
    fn num_blocks(&self) -> u64;

    /// Flush any cached writes to persistent storage
    ///
    /// Request persistence of cached writes.
    /// Implementations that don't cache writes may return Ok(()) immediately.
    fn flush(&self) -> Result<(), BlockError>;
    /// Mirrors kernel/src/block/mod.rs: a device that loses no writes.
    fn flush_since(&self, known: u32, blocks: core::ops::Range<u64>) -> Result<(), BlockError> {
        let _ = (known, blocks);
        self.flush()
    }
    fn hold(&self, blocks: core::ops::Range<u64>) -> u32 {
        let _ = blocks;
        0
    }
    fn release(&self, blocks: core::ops::Range<u64>) {
        let _ = blocks;
    }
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

    /// Mirrors kernel/src/block/mod.rs: no driver discards yet.
    fn discard(&self, start: u64, count: u64) -> Result<(), BlockError> {
        let _ = (start, count);
        Err(BlockError::Unsupported)
    }
}

/// Errors that can occur during block device operations
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    /// The filesystem has no free block for data or addressing.
    NoSpace,
    BackingFull,
    /// A fallible filesystem buffer allocation failed.
    OutOfMemory,
    /// I/O error occurred during operation
    IoError,
    /// A kill of the calling thread ended the request before it was issued.
    KillClaimed,
    VirtioRead(VirtioReadFailure),
    AhciRead(read_failure::AhciReadError),
    /// Block number is out of bounds
    OutOfBounds,
    /// Device is not ready or not responding
    DeviceNotReady,
    /// Operation timed out
    Timeout,
    /// Deferred allocation metadata could not be published; inode links must not be published.
    MetadataPublishFailed,
    /// The device does not do this kind of request.
    Unsupported,
}

impl fmt::Display for BlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BlockError::NoSpace => write!(f, "no space left"),
            BlockError::BackingFull => write!(f, "no space left for the device's file"),
            BlockError::OutOfMemory => write!(f, "out of memory"),
            BlockError::IoError => write!(f, "I/O error"),
            BlockError::KillClaimed => write!(f, "request ended by a kill of its thread"),
            BlockError::VirtioRead(failure) => failure.fmt(f),
            BlockError::AhciRead(error) => error.fmt(f),
            BlockError::OutOfBounds => write!(f, "block number out of bounds"),
            BlockError::DeviceNotReady => write!(f, "device not ready"),
            BlockError::Timeout => write!(f, "operation timed out"),
            BlockError::MetadataPublishFailed => write!(f, "allocation metadata publication failed"),
            BlockError::Unsupported => write!(f, "request not supported by the device"),
        }
    }
}

impl From<&'static str> for BlockError {
    fn from(s: &'static str) -> Self {
        // Map common error strings from VirtIO driver to BlockError variants
        match s {
            "Sector out of range" | "Start sector out of range" => BlockError::OutOfBounds,
            "Read request timed out" | "Write request timed out" => BlockError::Timeout,
            "Block device not initialized" => BlockError::DeviceNotReady,
            _ => BlockError::IoError,
        }
    }
}

#[path = "../../../kernel/src/block/write_behind.rs"]
pub mod write_behind;

#[path = "../../../kernel/src/block/ramdisk.rs"]
pub mod ramdisk;

#[path = "../../../kernel/src/block/read_only.rs"]
pub mod read_only;

#[allow(dead_code)] // A BreenFS mount's disk: this crate mounts ext2 only.
#[path = "../../../kernel/src/block/held.rs"]
pub(crate) mod held;

#[path = "../../../kernel/src/block/claims.rs"]
pub mod claims;
#[path = "../../../kernel/src/block/stacked.rs"]
pub mod stacked;
#[path = "../../../kernel/src/block/stats.rs"]
pub mod stats;
#[path = "../../../kernel/src/block/gpt.rs"]
pub mod gpt;
#[allow(dead_code)] // Root selection, which vfs-host-tests runs, cuts partitions.
#[path = "../../../kernel/src/block/partition.rs"]
pub mod partition;
#[path = "../../../kernel/src/block/table.rs"]
pub mod table;
#[path = "../../../kernel/src/block/bytes.rs"]
pub mod bytes;
#[path = "../../../kernel/src/block/topology.rs"]
pub mod topology;
#[path = "../../../kernel/src/block/whole.rs"]
pub mod whole;

#[path = "../../../kernel/src/block/install.rs"]
pub mod install;

#[path = "../../../kernel/src/block/write_policy.rs"]
pub mod write_policy;
pub use write_policy::{HardwareDisk, Opening};

pub use crate::fs::ext2::cache;
#[path = "cache_host.rs"]
pub mod cache_kernel;
