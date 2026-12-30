//! Byte-granular reads and writes of a block device, for its device node.
//!
//! The size is fixed: a read at or past the end gives 0 bytes (read(2)), and a
//! write there has no room (write(2), ENOSPC). One that reaches the end stops
//! at it.

use super::{BlockDevice, BlockError};
use alloc::vec::Vec;

/// The most one call moves, so a request does not size a kernel allocation.
/// read(2) and write(2) allow a shorter transfer than the one asked for.
pub const MOST: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Device,
    NoSpace,
    NoMemory,
}

impl From<BlockError> for Error {
    fn from(error: BlockError) -> Self {
        match error {
            BlockError::OutOfMemory => Self::NoMemory,
            BlockError::BackingFull => Self::NoSpace,
            _ => Self::Device,
        }
    }
}

pub fn size(device: &dyn BlockDevice) -> u64 {
    device.num_blocks().saturating_mul(device.block_size() as u64)
}

/// The device's whole sectors `length` bytes from `offset` cover, as its first
/// sector and how many, refused for an empty range, for one that starts or
/// ends inside a sector, and for one past the device's end. blkdiscard(8) has its
/// offset and length aligned to the sector size; BLKPG's start and length are
/// bytes too.
pub fn sectors(device: &dyn BlockDevice, offset: u64, length: u64) -> Option<(u64, u64)> {
    let sector = device.block_size() as u64;
    let end = offset.checked_add(length)?;
    if length == 0 || offset % sector != 0 || length % sector != 0 || end > size(device) {
        return None;
    }
    Some((offset / sector, length / sector))
}

fn buffer(len: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| Error::NoMemory)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

/// Pass up to `count` bytes from `offset` to `deliver`, in one piece.
pub fn read<E: From<Error>>(
    device: &dyn BlockDevice,
    offset: u64,
    count: usize,
    deliver: impl FnOnce(&[u8]) -> Result<(), E>,
) -> Result<usize, E> {
    let left = size(device).saturating_sub(offset);
    let count = count.min(MOST).min(usize::try_from(left).unwrap_or(usize::MAX));
    if count == 0 {
        return Ok(0);
    }
    let block = device.block_size();
    let skip = (offset % block as u64) as usize;
    let blocks = (skip + count).div_ceil(block);
    let mut bytes = buffer(blocks * block)?;
    device.read_blocks(offset / block as u64, blocks, &mut bytes).map_err(Error::from)?;
    deliver(&bytes[skip..skip + count])?;
    Ok(count)
}

/// Write `bytes` at `offset`. A part of a sector is read, changed, and written
/// back, so the caller keeps other writers out for the whole call. An error
/// after some bytes reached the device returns their count.
pub fn write(device: &dyn BlockDevice, offset: u64, bytes: &[u8]) -> Result<usize, Error> {
    let left = size(device).saturating_sub(offset);
    let count = bytes.len().min(MOST).min(usize::try_from(left).unwrap_or(usize::MAX));
    if count == 0 {
        return if bytes.is_empty() { Ok(0) } else { Err(Error::NoSpace) };
    }
    let block = device.block_size();
    let mut sector = Vec::new();
    let mut done = 0;
    while done < count {
        let at = offset + done as u64;
        let skip = (at % block as u64) as usize;
        let whole = (count - done) / block * block;
        let result = if skip == 0 && whole != 0 {
            device.write_blocks(at / block as u64, whole / block, &bytes[done..done + whole]).map(|()| whole)
        } else {
            let len = (block - skip).min(count - done);
            if sector.is_empty() {
                match buffer(block) {
                    Ok(buffer) => sector = buffer,
                    Err(error) => return if done == 0 { Err(error) } else { Ok(done) },
                }
            }
            device.read_block(at / block as u64, &mut sector).and_then(|()| {
                sector[skip..skip + len].copy_from_slice(&bytes[done..done + len]);
                device.write_block(at / block as u64, &sector)
            }).map(|()| len)
        };
        match result {
            Ok(len) => done += len,
            Err(_) if done != 0 => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::SpinLock;
    use alloc::vec;

    struct Disk {
        block: usize,
        bytes: SpinLock<Vec<u8>>,
        writes: SpinLock<Vec<(u64, usize)>>,
        unwritable: Option<u64>,
    }

    impl BlockDevice for Disk {
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            let at = block as usize * self.block;
            buf.copy_from_slice(&self.bytes.lock()[at..at + self.block]);
            Ok(())
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
            self.write_blocks(block, 1, buf)
        }
        fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
            if self.unwritable == Some(start) {
                return Err(BlockError::IoError);
            }
            self.writes.lock().push((start, count));
            let at = start as usize * self.block;
            self.bytes.lock()[at..at + buf.len()].copy_from_slice(buf);
            Ok(())
        }
        fn block_size(&self) -> usize { self.block }
        fn num_blocks(&self) -> u64 { (self.bytes.lock().len() / self.block) as u64 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    fn disk(block: usize, blocks: usize) -> Disk {
        let bytes = (0..block * blocks).map(|at| (at / 7) as u8).collect();
        Disk { block, bytes: SpinLock::new(bytes), writes: SpinLock::new(vec![]), unwritable: None }
    }

    #[test]
    fn unaligned_transfers_touch_only_their_own_bytes() {
        for block in [512, 4096] {
            for (offset, count) in [(0, 1), (3, block), (block, 2 * block), (block - 1, 2), (block + 5, 3 * block)] {
                let disk = disk(block, 8);
                let mut want = disk.bytes.lock().clone();
                let patch = vec![0xee; count];
                assert_eq!(write(&disk, offset as u64, &patch), Ok(count));
                want[offset..offset + count].copy_from_slice(&patch);
                assert_eq!(*disk.bytes.lock(), want, "{block}: {count} bytes at {offset}");
                let mut got = vec![];
                let read = read::<Error>(&disk, offset as u64, count, |bytes| { got.extend_from_slice(bytes); Ok(()) });
                assert_eq!((read, got), (Ok(count), patch));
            }
        }
        // Whole sectors go to the device in one request, without a read first.
        let disk = disk(512, 8);
        write(&disk, 512, &[1; 3 * 512]).unwrap();
        assert_eq!(*disk.writes.lock(), [(1, 3)]);
    }

    #[test]
    fn the_end_of_the_device_ends_a_read_and_refuses_a_write() {
        let disk = disk(512, 4);
        let end = 4 * 512;
        let count = |offset, count| read::<Error>(&disk, offset, count, |_| Ok(()));
        assert_eq!((count(end, 10), count(u64::MAX, 10), count(end - 3, 10)), (Ok(0), Ok(0), Ok(3)));
        assert_eq!(write(&disk, end - 3, &[9; 10]), Ok(3));
        for offset in [end, end + 1, u64::MAX] {
            assert_eq!(write(&disk, offset, &[9]), Err(Error::NoSpace));
            assert_eq!(write(&disk, offset, &[]), Ok(0));
        }
    }

    #[test]
    fn a_byte_range_names_whole_sectors_of_the_device_or_none() {
        let disk = disk(512, 8);
        assert_eq!(sectors(&disk, 1024, 2048), Some((2, 4)));
        assert_eq!(sectors(&disk, 0, 8 * 512), Some((0, 8)));
        // Part of a sector, past the end, or no sectors at all.
        for (offset, length) in [(1, 512), (512, 511), (4096, 512), (3584, 1024), (0, 0), (u64::MAX - 511, 512)] {
            assert_eq!(sectors(&disk, offset, length), None, "{offset} {length}");
        }
    }

    #[test]
    fn a_failed_write_reports_what_reached_the_device() {
        let mut disk = disk(512, 4);
        disk.unwritable = Some(1);
        assert_eq!(write(&disk, 0, &[9; 600]), Ok(512));
        disk.unwritable = Some(0);
        assert_eq!(write(&disk, 0, &[9; 600]), Err(Error::Device));
    }
}
