//! File I/O for the formatter and offline converter.
use breenfs::block::{BlockDevice, BlockError};
use breenfs::format::BLOCK_SIZE;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

pub struct ImageDevice {
    pub file: Mutex<File>,
    pub blocks: u64,
    pub written: Mutex<Option<BTreeSet<u64>>>,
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
            written.insert(block);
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
