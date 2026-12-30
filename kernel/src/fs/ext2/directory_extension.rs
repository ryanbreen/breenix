use super::{Ext2BlockGroupDesc, Ext2Inode, Ext2Superblock};
use crate::block::{write_behind::Role, BlockDevice, BlockError};
use alloc::vec::Vec;

// Stage a directory extension, including allocation bitmaps and inode sectors.
// No disk bytes change before the whole plan is prepared. On publish failure,
// restore references first, then allocation bits; never recycle a block while
// an uncertain pointer write could still refer to it.
pub(super) struct Extension<'a, B: BlockDevice + ?Sized> {
    device: &'a B,
    /// Each with whether it is one of the descriptors or the superblock, and with
    /// its bytes before and after.
    sectors: spin::Mutex<Vec<(u64, bool, Vec<u8>, Vec<u8>)>>,
    bitmaps: Vec<(u64, u64)>,
    sectors_per_block: u64,
}
impl<'a, B: BlockDevice + ?Sized> Extension<'a, B> {
    pub(super) fn new(
        device: &'a B,
        sb: &Ext2Superblock,
        groups: &[Ext2BlockGroupDesc],
    ) -> Result<Self, &'static str> {
        let unit = device.block_size();
        if unit == 0
            || unit > 4096
            || unit % 4 != 0
            || sb.block_size() < unit
            || sb.block_size() % unit != 0
        {
            return Err("Invalid directory block geometry");
        }
        let mut bitmaps = Vec::new();
        bitmaps
            .try_reserve_exact(groups.len())
            .map_err(|_| "No memory for directory transaction")?;
        let scale = sb.block_size() as u64 / device.block_size() as u64;
        for group in groups {
            let start = group.bg_block_bitmap as u64 * scale;
            bitmaps.push((start, start + scale));
        }
        Ok(Self {
            device,
            sectors: spin::Mutex::new(Vec::new()),
            bitmaps,
            sectors_per_block: scale,
        })
    }
    fn bitmap(&self, sector: u64) -> bool {
        self.bitmaps
            .iter()
            .any(|&(start, end)| sector >= start && sector < end)
    }
    /// Resolve this append's addressing chain from staged bytes, in child-first order.
    /// i_block has twelve direct pointers followed by single/double/triple roots.
    ///
    /// In a tree of extents the way to `data` has every node that is new. When one
    /// was split, the block of the inode comes behind these, and then the old node
    /// that lost entries, which is not on the way (`extents`).
    pub(super) fn block_order(
        &self,
        inode: &Ext2Inode,
        superblock: &Ext2Superblock,
        logical: u32,
        data: u32,
    ) -> Result<[u32; 7], BlockError> {
        let addresses = inode.i_block;
        let mut order = [0; 7];
        order[0] = data;
        if inode.has_extents(superblock) {
            if super::extents::run(self, inode, superblock, logical)?.0 != Some(data) {
                return Err(BlockError::IoError);
            }
            let way = super::extents::way(self, inode, superblock, logical)?;
            let nodes = way.into_iter().rev().chain([inode.i_faddr]).filter(|block| *block != 0);
            order[1..].iter_mut().zip(nodes).for_each(|(place, block)| *place = block);
            return Ok(order);
        }
        if logical < 12 {
            return if addresses[logical as usize] == data {
                Ok(order)
            } else {
                Err(BlockError::IoError)
            };
        }
        let pointers = (self.sectors_per_block * self.block_size() as u64 / 4) as u32;
        if pointers == 0 {
            return Err(BlockError::IoError);
        }
        let mut relative = logical - 12;
        let (root, depth) = if relative < pointers {
            (12, 1)
        } else {
            relative -= pointers;
            if relative < pointers * pointers {
                (13, 2)
            } else {
                relative -= pointers * pointers;
                (14, 3)
            }
        };
        let mut block = addresses[root];
        let mut divisor = pointers.pow(depth - 1);
        let mut sector = [0u8; 4096];
        for level in 0..depth as usize {
            if block == 0 || self.block_size() > sector.len() {
                return Err(BlockError::IoError);
            }
            order[depth as usize - level] = block;
            let index = relative / divisor;
            if index >= pointers {
                return Err(BlockError::IoError);
            }
            relative %= divisor;
            let offset = index as usize * 4;
            let number =
                block as u64 * self.sectors_per_block + (offset / self.block_size()) as u64;
            self.read_block(number, &mut sector[..self.block_size()])?;
            let at = offset % self.block_size();
            block = u32::from_le_bytes(
                sector[at..at + 4]
                    .try_into()
                    .map_err(|_| BlockError::IoError)?,
            );
            divisor = (divisor / pointers).max(1);
        }
        if block != data {
            return Err(BlockError::IoError);
        }
        Ok(order)
    }

    pub(super) fn publish(&self, blocks: &[u32]) -> Result<(), bool> {
        let mut sectors = self.sectors.lock();
        // Staged initialization writes may later be replaced by pointer writes.
        // First-seen sector order is therefore insufficient for safe publication.
        // What is free comes behind the allocation bits, and before what refers to
        // these.
        sectors.sort_unstable_by_key(|(sector, is_count, _, _)| {
            let rank = if self.bitmap(*sector) {
                0
            } else if *is_count {
                1
            } else {
                blocks
                    .iter()
                    .position(|&block| {
                        block != 0 && *sector / self.sectors_per_block == block as u64
                    })
                    .map_or(blocks.len() + 2, |index| index + 2)
            };
            (rank, *sector)
        });
        let mut attempted = 0;
        while attempted < sectors.len() {
            let (sector, _, _, new) = &sectors[attempted];
            let mut image = [0u8; 4096];
            let mut count = 1;
            image[..new.len()].copy_from_slice(new);
            // One change of a block, where each is a step that the next waits for.
            while let Some((next, _, _, new)) = sectors.get(attempted + count).filter(|(next, ..)| {
                self.device.holds_back() && *next == sector + count as u64 && next % self.sectors_per_block != 0
            }) {
                image[(next - sector) as usize * new.len()..][..new.len()].copy_from_slice(new);
                count += 1;
            }
            attempted += count;
            if self.device.write_blocks(*sector, count, &image[..count * new.len()]).is_err() {
                let mut restored = true;
                for (number, _, old, _) in sectors[..attempted]
                    .iter()
                    .rev()
                    .filter(|(n, ..)| !self.bitmap(*n))
                {
                    if self.device.write_block(*number, old).is_err() {
                        restored = false;
                    }
                }
                // A failed restore retains allocation bits, even if that leaks space:
                // corruption would be worse. Successful restores reclaim all blocks.
                if restored {
                    for (number, _, old, _) in sectors[..attempted]
                        .iter()
                        .rev()
                        .filter(|(n, ..)| self.bitmap(*n))
                    {
                        if self.device.write_block(*number, old).is_err() {
                            restored = false;
                        }
                    }
                }
                return Err(restored);
            }
        }
        Ok(())
    }
}
impl<B: BlockDevice + ?Sized> BlockDevice for Extension<'_, B> {
    fn is_read_only(&self) -> bool { self.device.is_read_only() }

    fn keep_freed(&self, start: u64, map: &mut [u8]) { self.device.keep_freed(start, map) }

    fn check_place(&self, start: u64, count: usize) -> Result<(), BlockError> { self.device.check_place(start, count) }

    fn identity(&self) -> usize {
        self.device.identity()
    }
    fn block_size(&self) -> usize {
        self.device.block_size()
    }
    fn num_blocks(&self) -> u64 {
        self.device.num_blocks()
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.device.flush()
    }
    fn read_block(&self, sector: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let sectors = self.sectors.lock();
        if let Some((.., new)) = sectors.iter().find(|(n, ..)| *n == sector) {
            bytes[..new.len()].copy_from_slice(new);
            Ok(())
        } else {
            self.device.read_block(sector, bytes)
        }
    }
    fn write_block(&self, sector: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.stage(sector, false, bytes)
    }
    fn write_as(&self, role: Role, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        let mut sectors = (start..).zip(bytes.chunks_exact(self.block_size())).take(count);
        sectors.try_for_each(|(sector, bytes)| self.stage(sector, role == Role::Counts, bytes))
    }
}
impl<B: BlockDevice + ?Sized> Extension<'_, B> {
    fn stage(&self, sector: u64, is_count: bool, bytes: &[u8]) -> Result<(), BlockError> {
        let size = self.block_size();
        if bytes.len() < size {
            return Err(BlockError::IoError);
        }
        let mut sectors = self.sectors.lock();
        if let Some((.., new)) = sectors.iter_mut().find(|(n, ..)| *n == sector) {
            new.copy_from_slice(&bytes[..size]);
            return Ok(());
        }
        sectors
            .try_reserve(1)
            .map_err(|_| BlockError::OutOfMemory)?;
        let mut old = Vec::new();
        let mut new = Vec::new();
        old.try_reserve_exact(size)
            .map_err(|_| BlockError::OutOfMemory)?;
        new.try_reserve_exact(size)
            .map_err(|_| BlockError::OutOfMemory)?;
        old.resize(size, 0);
        self.device.read_block(sector, &mut old)?;
        new.extend_from_slice(&bytes[..size]);
        sectors.push((sector, is_count, old, new));
        Ok(())
    }
}
