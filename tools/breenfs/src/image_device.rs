//! File I/O for the formatter and offline converter.
use breenfs::block::{BlockDevice, BlockError};
use breenfs::format::BLOCK_SIZE;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

pub struct ImageDevice {
    pub file: Mutex<File>,
    pub blocks: u64,
    // Disjoint half-open ranges for --extents, coalesced as blocks arrive.
    pub written: Mutex<Option<BTreeMap<u64, u64>>>,
}

impl BlockDevice for ImageDevice {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        if block >= self.blocks || buf.len() != BLOCK_SIZE {
            return Err(BlockError::OutOfBounds);
        }
        let mut file = self.file.lock().map_err(|_| BlockError::IoError)?;
        file.seek(SeekFrom::Start(block * BLOCK_SIZE as u64))
            .and_then(|_| file.read_exact(buf))
            .map_err(|_| BlockError::IoError)
    }

    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        if block >= self.blocks || buf.len() != BLOCK_SIZE {
            return Err(BlockError::OutOfBounds);
        }
        let mut file = self.file.lock().map_err(|_| BlockError::IoError)?;
        file.seek(SeekFrom::Start(block * BLOCK_SIZE as u64))
            .and_then(|_| file.write_all(buf))
            .map_err(|_| BlockError::IoError)?;
        if let Some(written) = self.written.lock().map_err(|_| BlockError::IoError)?.as_mut() {
            let mut start = block;
            if let Some((&prev, &end)) = written.range(..=block).next_back() {
                if block < end {
                    return Ok(());
                }
                if block == end {
                    start = prev;
                }
            }
            let end = written.remove(&(block + 1)).unwrap_or(block + 1);
            written.insert(start, end);
        }
        Ok(())
    }

    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        self.blocks
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.file.lock().map_err(|_| BlockError::IoError)?.sync_all()
            .map_err(|_| BlockError::IoError)
    }
}
