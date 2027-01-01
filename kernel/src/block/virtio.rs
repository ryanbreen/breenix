//! VirtIO Block Device Wrapper
//!
//! Implements the BlockDevice trait for VirtIO block devices, providing
//! a generic interface to the VirtIO-specific driver.

use super::stats::{self, Kind, Request, Stats};
use super::{BlockDevice, BlockError};

// Use PCI-based VirtIO block driver on x86_64, MMIO-based on ARM64
#[cfg(target_arch = "x86_64")]
use crate::drivers::virtio::block::{get_device_by_index, VirtioBlockDevice, SECTOR_SIZE};
#[cfg(target_arch = "aarch64")]
use crate::drivers::virtio::block_mmio as block_driver;
#[cfg(target_arch = "aarch64")]
use crate::drivers::virtio::block_mmio::SECTOR_SIZE;

#[cfg(target_arch = "x86_64")]
use alloc::sync::Arc;
#[cfg(target_arch = "x86_64")]
use core::ops::Range;

/// Wrapper for VirtIO block device that implements the generic BlockDevice trait
///
/// This wrapper provides a unified interface to the VirtIO block driver,
/// handling device selection and error translation.

// x86_64 version: uses PCI-based VirtIO with device instances
#[cfg(target_arch = "x86_64")]
#[allow(dead_code)] // Part of public block device API, will be used by ext2 filesystem
pub struct VirtioBlockWrapper {
    /// Reference to the underlying VirtIO device
    device: Arc<VirtioBlockDevice>,
    /// Stable backend coordinate shared by independently opened wrappers.
    device_index: usize,
    /// The bytes of the disk's logical blocks, which this counts in. The
    /// driver counts in sectors of 512 bytes, as the VirtIO protocol does.
    block_size: usize,
    stats: Option<&'static Stats>,
    /// The disk's losses when this was opened (`BlockDevice::flush_since`).
    known_losses: u32,
}

#[cfg(target_arch = "x86_64")]
impl VirtioBlockWrapper {
    /// Create a new VirtIO block device wrapper
    ///
    /// # Arguments
    /// * `device_index` - Index of the VirtIO block device to wrap (0 for primary)
    ///
    /// # Returns
    /// `Some(VirtioBlockWrapper)` if the device exists, `None` otherwise
    #[allow(dead_code)] // Part of public block device API, will be used by ext2 filesystem
    pub fn new(device_index: usize) -> Option<Self> {
        let device = get_device_by_index(device_index)?;

        let block_size = device.block_bytes();
        let mut wrapper = VirtioBlockWrapper {
            device,
            device_index,
            block_size,
            stats: None,
            known_losses: 0,
        };
        wrapper.known_losses = wrapper.hold(0..wrapper.num_blocks());
        wrapper.stats = stats::of(wrapper.identity(), 0);
        Some(wrapper)
    }

    /// The driver's sectors that `blocks` are.
    fn sectors(&self, blocks: Range<u64>) -> Range<u64> {
        let each = (self.block_size / SECTOR_SIZE) as u64;
        blocks.start * each..blocks.end * each
    }

    /// Get the primary (first) VirtIO block device
    #[allow(dead_code)] // Part of public block device API, will be used by ext2 filesystem
    pub fn primary() -> Option<Self> {
        Self::new(0)
    }
}

#[cfg(target_arch = "x86_64")]
impl BlockDevice for VirtioBlockWrapper {
    fn identity(&self) -> usize {
        0x5649_0000_0000_0000 | self.device_index
    }

    fn is_read_only(&self) -> bool { self.device.is_read_only() }

    fn hardware_disk(&self) -> Option<super::HardwareDisk> {
        Some(super::HardwareDisk::Virtio(Arc::as_ptr(&self.device) as usize))
    }

    fn read_block(&self, block_num: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        // Validate buffer size
        if buf.len() < self.block_size {
            return Err(BlockError::IoError);
        }

        // Validate block number
        if block_num >= self.num_blocks() {
            return Err(BlockError::OutOfBounds);
        }

        self.read_blocks(block_num, 1, buf)
    }

    fn read_blocks(&self, start_block: u64, block_count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        let bytes = block_count.checked_mul(self.block_size).ok_or(BlockError::IoError)?;
        if buf.len() < bytes { return Err(BlockError::IoError); }
        if bytes == 0 { return Ok(()); }
        if start_block > self.num_blocks() { return Err(BlockError::OutOfBounds); }
        let start = self.sectors(start_block..start_block).start;
        let request = Request::begin(self.stats, Kind::Read);
        self.device.read_sectors(start, &mut buf[..bytes]).map_err(BlockError::from)?;
        request.completed(bytes);
        crate::task::usage::io(false, bytes);
        Ok(())
    }

    fn write_blocks(&self, start_block: u64, block_count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let bytes = block_count.checked_mul(self.block_size).ok_or(BlockError::IoError)?;
        if buf.len() < bytes { return Err(BlockError::IoError); }
        if bytes == 0 { return Ok(()); }
        if start_block > self.num_blocks() { return Err(BlockError::OutOfBounds); }
        let start = self.sectors(start_block..start_block).start;
        let request = Request::begin(self.stats, Kind::Write);
        self.device.write_sectors(start, &buf[..bytes]).map_err(BlockError::from)?;
        request.completed(bytes);
        crate::task::usage::io(true, bytes);
        Ok(())
    }

    fn max_single_write_bytes(&self) -> usize {
        self.device.max_single_write_bytes()
    }

    fn topology(&self) -> super::topology::Topology {
        self.device.topology()
    }

    fn about(&self) -> Option<super::topology::About> {
        Some(self.device.about())
    }

    fn write_block(&self, block_num: u64, buf: &[u8]) -> Result<(), BlockError> {
        // Validate buffer size
        if buf.len() < self.block_size {
            return Err(BlockError::IoError);
        }

        // Validate block number
        if block_num >= self.num_blocks() {
            return Err(BlockError::OutOfBounds);
        }

        self.write_blocks(block_num, 1, buf)
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    fn num_blocks(&self) -> u64 {
        // A part of a block at the end is not used.
        self.device.capacity() / (self.block_size / SECTOR_SIZE) as u64
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.flush_since(self.known_losses, 0..self.num_blocks())
    }

    fn flush_since(&self, known: u32, blocks: Range<u64>) -> Result<(), BlockError> {
        let request = Request::begin(self.stats, Kind::Flush);
        self.device.flush(known, self.sectors(blocks)).map_err(BlockError::from)?;
        request.completed(0);
        Ok(())
    }

    fn hold(&self, blocks: Range<u64>) -> u32 {
        self.device.hold(self.sectors(blocks))
    }

    fn release(&self, blocks: Range<u64>) {
        self.device.release(self.sectors(blocks));
    }
}

#[cfg(target_arch = "x86_64")]
impl Drop for VirtioBlockWrapper {
    fn drop(&mut self) {
        self.release(0..self.num_blocks());
    }
}

// ARM64 version: uses MMIO-based VirtIO with module-level interface
#[cfg(target_arch = "aarch64")]
#[allow(dead_code)] // Part of public block device API, will be used by ext2 filesystem
pub struct VirtioBlockWrapper {
    /// The bytes of the disk's logical blocks, which this counts in. The
    /// driver counts in sectors of 512 bytes, as the VirtIO protocol does.
    block_size: usize,
    /// Device index (only one device supported on ARM64 currently)
    device_index: usize,
    stats: Option<&'static Stats>,
}

#[cfg(target_arch = "aarch64")]
impl VirtioBlockWrapper {
    /// Create a new VirtIO block device wrapper
    ///
    /// # Arguments
    /// * `device_index` - Index of the VirtIO block device to wrap (0 or 1)
    ///
    /// # Returns
    /// `Some(VirtioBlockWrapper)` if the device exists, `None` otherwise
    #[allow(dead_code)] // Part of public block device API, will be used by ext2 filesystem
    pub fn new(device_index: usize) -> Option<Self> {
        // Check if device index is within the supported range
        if device_index >= block_driver::MAX_BLOCK_DEVICES {
            return None;
        }

        // A device that is not initialized has no block size.
        let mut wrapper = VirtioBlockWrapper {
            block_size: block_driver::block_bytes(device_index)?,
            device_index,
            stats: None,
        };
        wrapper.stats = stats::of(wrapper.identity(), 0);
        Some(wrapper)
    }

    /// The driver's sectors in each block.
    fn each(&self) -> u64 {
        (self.block_size / SECTOR_SIZE) as u64
    }

    /// Get the primary (first) VirtIO block device
    #[allow(dead_code)] // Part of public block device API, will be used by ext2 filesystem
    pub fn primary() -> Option<Self> {
        Self::new(0)
    }
}

#[cfg(target_arch = "aarch64")]
impl BlockDevice for VirtioBlockWrapper {
    fn identity(&self) -> usize {
        0x5649_0000_0000_0000 | self.device_index
    }

    fn is_read_only(&self) -> bool {
        block_driver::is_readonly(self.device_index).unwrap_or(true)
    }

    fn read_block(&self, block_num: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        // Validate buffer size
        if buf.len() < self.block_size {
            return Err(BlockError::IoError);
        }

        // Validate block number
        if block_num >= self.num_blocks() {
            return Err(BlockError::OutOfBounds);
        }

        self.read_blocks(block_num, 1, buf)
    }

    fn read_blocks(&self, start_block: u64, block_count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        let bytes = block_count.checked_mul(self.block_size).ok_or(BlockError::IoError)?;
        if buf.len() < bytes { return Err(BlockError::IoError); }
        if bytes == 0 { return Ok(()); }
        if start_block.checked_add(block_count as u64).is_none_or(|end| end > self.num_blocks()) {
            return Err(BlockError::OutOfBounds);
        }
        let request = Request::begin(self.stats, Kind::Read);
        block_driver::read_sectors(self.device_index, start_block * self.each(), &mut buf[..bytes])
            .map_err(BlockError::VirtioRead)?;
        request.completed(bytes);
        crate::task::usage::io(false, bytes);
        Ok(())
    }

    fn write_block(&self, block_num: u64, buf: &[u8]) -> Result<(), BlockError> {
        // Validate buffer size
        if buf.len() < self.block_size {
            return Err(BlockError::IoError);
        }

        // Validate block number
        if block_num >= self.num_blocks() {
            return Err(BlockError::OutOfBounds);
        }

        self.write_blocks(block_num, 1, buf)
    }

    /// One virtio request per driver transfer limit, instead of one per
    /// sector (E24 ledger 368, #3040).
    fn write_blocks(&self, start_block: u64, block_count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let bytes = block_count.checked_mul(self.block_size).ok_or(BlockError::IoError)?;
        if buf.len() < bytes { return Err(BlockError::IoError); }
        if bytes == 0 { return Ok(()); }
        if start_block.checked_add(block_count as u64).is_none_or(|end| end > self.num_blocks()) {
            return Err(BlockError::OutOfBounds);
        }
        let request = Request::begin(self.stats, Kind::Write);
        block_driver::write_sectors(self.device_index, start_block * self.each(), &buf[..bytes])
            .map_err(BlockError::from)?;
        request.completed(bytes);
        crate::task::usage::io(true, bytes);
        Ok(())
    }

    fn max_single_write_bytes(&self) -> usize {
        block_driver::max_single_write_bytes(self.device_index)
    }

    fn topology(&self) -> super::topology::Topology {
        let plain = super::topology::Topology::plain(self.block_size as u32);
        block_driver::topology(self.device_index).unwrap_or(plain)
    }

    fn about(&self) -> Option<super::topology::About> {
        block_driver::about(self.device_index)
    }

    fn max_write_window_bytes(&self) -> usize {
        block_driver::max_write_window_bytes(self.device_index)
    }

    fn start_write(&self, start_block: u64, buf: &[u8]) -> Result<Option<crate::block::WriteTicket>, BlockError> {
        if buf.is_empty() || buf.len() % self.block_size != 0 { return Err(BlockError::IoError); }
        let count = (buf.len() / self.block_size) as u64;
        if start_block.checked_add(count).is_none_or(|end| end > self.num_blocks()) {
            return Err(BlockError::OutOfBounds);
        }
        let request = Request::begin(self.stats, Kind::Write);
        let ticket = block_driver::start_write(self.device_index, start_block * self.each(), buf).map_err(BlockError::from)?;
        if ticket.is_some() { request.started() } else { request.completed(buf.len()) }
        crate::task::usage::io(true, buf.len());
        Ok(ticket)
    }

    fn finish_write(&self, ticket: crate::block::WriteTicket) -> Result<(), BlockError> {
        let bytes = ticket.bytes;
        let result = block_driver::finish_write(self.device_index, ticket).map_err(BlockError::from);
        stats::finish_started(self.stats, bytes, result.is_ok());
        result
    }

    /// One chain: `start_write` keeps at most one chain per call.
    fn max_started_write_bytes(&self) -> usize {
        block_driver::max_single_write_bytes(self.device_index)
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    fn num_blocks(&self) -> u64 {
        // A part of a block at the end is not used.
        block_driver::capacity(self.device_index).unwrap_or(0) / self.each()
    }

    fn flush(&self) -> Result<(), BlockError> {
        let request = Request::begin(self.stats, Kind::Flush);
        block_driver::flush(self.device_index).map_err(BlockError::from)?;
        request.completed(0);
        Ok(())
    }
}

/// Initialize the block device subsystem
///
/// This should be called after VirtIO initialization to make block devices
/// available through the generic BlockDevice interface.
#[allow(dead_code)] // Part of public block device API, will be called during kernel init
pub fn init() -> Result<(), &'static str> {
    // VirtIO block driver is already initialized by drivers::virtio::block::init()
    // This function exists for symmetry and future initialization needs

    // Verify that at least one block device is available
    if VirtioBlockWrapper::primary().is_none() {
        return Err("No VirtIO block device available");
    }

    #[cfg(target_arch = "x86_64")]
    log::info!("Block device subsystem initialized");
    #[cfg(target_arch = "aarch64")]
    crate::serial_println!("[block] Block device subsystem initialized");

    Ok(())
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn test_block_size() {
        // This test requires a VirtIO device to be initialized
        // In practice, this would be run as part of integration tests
        if let Some(device) = VirtioBlockWrapper::primary() {
            assert_eq!(device.block_size() % SECTOR_SIZE, 0);
        }
    }
}
