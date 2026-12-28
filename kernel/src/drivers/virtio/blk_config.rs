//! Virtio 1.2 sections 2.5 and 5.2.4–6. Addressing uses 512-byte sectors,
//! whatever the size of the disk's blocks.
use super::blk_queue::{Limits, SECTOR_BYTES};

pub const SIZE_MAX: u64 = 1 << 1;
pub const SEG_MAX: u64 = 1 << 2;
pub const BLK_SIZE: u64 = 1 << 6;
pub const TOPOLOGY: u64 = 1 << 10;
pub const VERSION_1: u64 = 1 << 32;

/// The largest block this kernel reads and writes: a page.
const MOST_BLOCK_BYTES: usize = 4096;

/// `block_bytes`, the size of a disk's logical blocks, if a transfer can be
/// made of whole ones: a disk may refuse a part of a block.
pub fn block_bytes(block_bytes: u32) -> Result<usize, &'static str> {
    match block_bytes as usize {
        bytes @ SECTOR_BYTES..=MOST_BLOCK_BYTES if bytes.is_power_of_two() => Ok(bytes),
        _ => Err("only disks with blocks of 512 to 4096 bytes are supported"),
    }
}

/// What one chain of `chain_bytes` moves in whole blocks.
pub fn chain_blocks(chain_bytes: usize, block_bytes: usize) -> Result<usize, &'static str> {
    match chain_bytes / block_bytes * block_bytes {
        0 => Err("a request to the disk cannot carry a block"),
        bytes => Ok(bytes),
    }
}

/// The end of a transfer of `len` bytes from `sector`: whole blocks within
/// the disk's `capacity` in sectors.
pub fn transfer_end(sector: u64, len: usize, block_bytes: usize, capacity: u64) -> Result<u64, &'static str> {
    if len == 0 || len % block_bytes != 0 {
        return Err("Buffer size must be a nonzero multiple of the block size");
    }
    if sector % (block_bytes / SECTOR_BYTES) as u64 != 0 {
        return Err("Transfer does not start at a block");
    }
    sector
        .checked_add((len / SECTOR_BYTES) as u64)
        .filter(|end| *end <= capacity)
        .ok_or("Sector out of range")
}

/// Read one sector, a part of a block on a disk with larger ones. `read` reads
/// whole blocks from a sector on.
#[cfg(any(target_arch = "aarch64", test))]
pub fn read_sector<E>(
    sector: u64,
    block_bytes: usize,
    buffer: &mut [u8; SECTOR_BYTES],
    read: impl FnOnce(u64, &mut [u8]) -> Result<(), E>,
) -> Result<(), E> {
    if block_bytes == SECTOR_BYTES {
        return read(sector, buffer);
    }
    let skip = sector % (block_bytes / SECTOR_BYTES) as u64;
    let mut block = [0; MOST_BLOCK_BYTES];
    read(sector - skip, &mut block[..block_bytes])?;
    buffer.copy_from_slice(&block[skip as usize * SECTOR_BYTES..][..SECTOR_BYTES]);
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockConfig {
    pub capacity: u64,
    pub limits: Limits,
    pub block_hint: u32,
    pub physical_exp: u8,
    pub alignment_offset: u8,
    pub min_io_blocks: u16,
    pub opt_io_blocks: u32,
}

#[cfg(target_arch = "x86_64")]
pub fn required_config_bytes(features: u64) -> usize {
    if features & TOPOLOGY != 0 { 32 }
    else if features & BLK_SIZE != 0 { 24 }
    else if features & SEG_MAX != 0 { 16 }
    else if features & SIZE_MAX != 0 { 12 }
    else { 8 }
}

/// Sample the negotiated fields together. Legacy transports have no
/// generation counter, so require two matching samples.
pub fn read_config(
    features: u64,
    generation: impl Fn() -> Option<u32>,
    read8: impl Fn(usize) -> u8,
    read16: impl Fn(usize) -> u16,
    read32: impl Fn(usize) -> u32,
) -> Result<BlockConfig, &'static str> {
    let sample = || {
        let low = u64::from(read32(0));
        let high = u64::from(read32(4));
        let (physical_exp, alignment_offset, min_io_blocks, opt_io_blocks) =
            if features & TOPOLOGY != 0 { (read8(24), read8(25), read16(26), read32(28)) }
            else { (0, 0, 0, 0) };
        BlockConfig {
            capacity: (high << 32) | low,
            limits: Limits {
                size_max: if features & SIZE_MAX != 0 { read32(8) } else { 0 },
                seg_max: if features & SEG_MAX != 0 { read32(12) } else { 0 },
                exact_used_len: features & VERSION_1 != 0,
            },
            block_hint: if features & BLK_SIZE != 0 { read32(20) } else { SECTOR_BYTES as u32 },
            physical_exp,
            alignment_offset,
            min_io_blocks,
            opt_io_blocks,
        }
    };
    for _ in 0..100 {
        let before = generation();
        let config = sample();
        let stable = match before {
            Some(_) => generation() == before,
            None => sample() == config,
        };
        if stable {
            return config.validate(features);
        }
    }
    Err("Unstable VirtIO block configuration")
}

impl BlockConfig {
    fn validate(self, features: u64) -> Result<Self, &'static str> {
        if self.capacity == 0 || self.capacity.checked_mul(SECTOR_BYTES as u64).is_none() {
            return Err("Invalid VirtIO block capacity");
        }
        if self.block_hint < SECTOR_BYTES as u32 || !self.block_hint.is_power_of_two() {
            return Err("Invalid VirtIO preferred block size");
        }
        let ratio = 1u32.checked_shl(u32::from(self.physical_exp))
            .ok_or("Invalid VirtIO physical block exponent")?;
        if self.block_hint.checked_mul(ratio).is_none() || u32::from(self.alignment_offset) >= ratio {
            return Err("Invalid VirtIO block topology");
        }
        if features & SIZE_MAX != 0 && self.limits.size_max < SECTOR_BYTES as u32 {
            return Err("VirtIO maximum segment smaller than a sector");
        }
        if features & SEG_MAX != 0 && self.limits.seg_max == 0 {
            return Err("VirtIO block device allows no data segments");
        }
        Ok(self)
    }
}
