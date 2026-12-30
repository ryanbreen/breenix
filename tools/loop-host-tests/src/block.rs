//! The part of kernel/src/block/mod.rs a loop device uses, and the kernel's
//! own loop files.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockError {
    IoError,
    BackingFull,
    KillClaimed,
    OutOfMemory,
    OutOfBounds,
    DeviceNotReady,
}

pub trait BlockDevice: Send + Sync {
    fn is_read_only(&self) -> bool {
        false
    }
    fn stacked(&self) -> bool {
        false
    }
    fn identity(&self) -> usize;
    fn extent(&self) -> claims::Extent;
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError>;
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError>;
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError>;
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError>;
    fn max_single_write_bytes(&self) -> usize {
        0
    }
    fn block_size(&self) -> usize;
    fn num_blocks(&self) -> u64;
    fn flush(&self) -> Result<(), BlockError>;
}

#[path = "../../../kernel/src/block/claims.rs"]
pub mod claims;
#[path = "../../../kernel/src/block/loop_abi.rs"]
pub mod loop_abi;
#[path = "../../../kernel/src/block/loop_channel.rs"]
pub mod loop_channel;
#[path = "../../../kernel/src/block/loops.rs"]
pub mod loops;
#[path = "../../../kernel/src/block/stacked.rs"]
pub mod stacked;
#[path = "../../../kernel/src/block/stats.rs"]
pub mod stats;
