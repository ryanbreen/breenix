//! The disk a mounted file system writes through.
//!
//! A file system cannot take back what it has decided to write: a journal
//! entry has its place, a commit its generation, and a dirty page its extent.
//! So each write and flush it asks for runs in a kill-custody section, and a
//! kill of the calling thread takes effect after the request, not in its wait
//! for the disk. An error from here is then the disk's own, on which a mount
//! may latch. A write to a device node goes to the disk without this, and a
//! kill ends its wait.
//!
//! Reads go straight through: a read that a kill ends says so
//! (`BlockError::KillClaimed`, `AhciReadError::Interrupted`), and nothing was
//! decided yet.

use alloc::sync::Arc;

use crate::block::{claims::Extent, BlockDevice, BlockError, WriteTicket};
use crate::task::thread::KillCustody;

pub(crate) struct Held(Arc<dyn BlockDevice>);

/// `device`, for a mount. Refused only without memory.
pub(crate) fn hold(device: Arc<dyn BlockDevice>) -> Result<Arc<dyn BlockDevice>, BlockError> {
    Ok(Arc::try_new(Held(device)).map_err(|_| BlockError::OutOfMemory)?)
}

impl Held {
    fn request<T>(&self, request: impl FnOnce(&dyn BlockDevice) -> Result<T, BlockError>) -> Result<T, BlockError> {
        let _custody = KillCustody::try_enter().ok_or(BlockError::KillClaimed)?;
        request(self.0.as_ref())
    }
}

impl BlockDevice for Held {
    fn is_read_only(&self) -> bool { self.0.is_read_only() }
    fn stacked(&self) -> bool { self.0.stacked() }
    fn identity(&self) -> usize { self.0.identity() }
    fn extent(&self) -> Extent { self.0.extent() }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn max_single_write_bytes(&self) -> usize { self.0.max_single_write_bytes() }
    fn max_write_window_bytes(&self) -> usize { self.0.max_write_window_bytes() }
    fn max_started_write_bytes(&self) -> usize { self.0.max_started_write_bytes() }
    fn hardware_disk(&self) -> Option<crate::block::HardwareDisk> { self.0.hardware_disk() }

    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_block(block, buf)
    }
    fn read_block_for_update(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_block_for_update(block, buf)
    }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_blocks(start, count, buf)
    }

    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.request(|device| device.write_block(block, buf))
    }
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        self.request(|device| device.write_blocks(start, count, buf))
    }
    fn start_write(&self, start: u64, buf: &[u8]) -> Result<Option<WriteTicket>, BlockError> {
        self.request(|device| device.start_write(start, buf))
    }
    fn finish_write(&self, ticket: WriteTicket) -> Result<(), BlockError> {
        self.request(|device| device.finish_write(ticket))
    }
    fn discard(&self, start: u64, count: u64) -> Result<(), BlockError> {
        self.request(|device| device.discard(start, count))
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.request(|device| device.flush())
    }
}
