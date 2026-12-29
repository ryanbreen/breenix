//! A pinned inode's mapped data transfer and durability barrier, moved from
//! mapped_io.rs so ext2-host-tests builds them against the real allocator.
use super::{file, mapped_io::DataFile, Ext2Fs};
use crate::block::{write_behind::Role, BlockDevice};
use alloc::vec::Vec;

impl DataFile {
    /// Certify only this inode's candidates. A mount-wide barrier can run
    /// concurrently with another inode's transfer, so its epoch is posted by
    /// that transfer's commit, after its last device completion.
    pub(crate) fn sync(&self, first: u64, last: u64) -> Result<(), &'static str> {
        let before = {
            let _guard = super::data_commit_guard(self.handle.object.mount);
            self.handle.object.map.disk_write_seq()
        };
        self.device
            .flush()
            .map_err(super::block_group::device_error("Failed to flush mapped file"))?;
        let _guard = super::data_commit_guard(self.handle.object.mount);
        self.handle.object.map.record_data_durable(before);
        self.handle.object.map.complete_writeback(first, last);
        Ok(())
    }

    pub(crate) fn write(&self, offset: u64, bytes: &[u8]) -> Result<usize, &'static str> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let end = offset
            .checked_add(bytes.len() as u64)
            .ok_or("File too large")?;
        if end > self.size() {
            return Err("Mapped write exceeds EOF");
        }
        let size = self.superblock.block_size();
        let first = offset / size as u64;
        let last = end.div_ceil(size as u64);
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact((last - first) as usize)
            .map_err(|_| "No memory for mapped transfer")?;
        let mut commit_groups;
        {
            let mut guard = super::data_commit_guard(self.handle.object.mount);
            let fs = guard.as_mut().expect("pinned mount");
            fs.ensure_writable()?;
            if end > fs.max_file_size() { return Err("File too large"); }
            let inode = fs.read_inode(self.handle.object.key.inode)?;
            let before = super::directory_io::copy(&fs.block_groups)?;
            commit_groups = super::directory_io::copy(&fs.block_groups)?;
            let metadata = file::MetadataBatch::new(fs.device.as_ref(), &fs.superblock, &fs.block_groups);
            let planned = (|| {
                for logical in first..last {
                    let existing =
                        file::get_block_num(&metadata, &inode, &fs.superblock, logical as u32)
                            .map_err(super::block_group::device_error("Failed to read mapped block pointer"))?;
                    let (physical, allocated) = match existing {
                        Some(block) => (block, false),
                        None => (
                            super::block_group::allocate_data_block(
                                &metadata,
                                &fs.superblock,
                                &mut fs.block_groups,
                            )?,
                            true,
                        ),
                    };
                    blocks.push((logical as u32, physical, allocated));
                }
                Ok::<(), &'static str>(())
            })();
            if planned.is_err() {
                for (_, physical, allocated) in &blocks {
                    if *allocated
                        && super::block_group::free_block(
                            &metadata,
                            *physical,
                            &fs.superblock,
                            &mut fs.block_groups,
                        )
                        .is_err()
                    {
                        drop(metadata);
                        fs.fail_writes();
                        return Err("Failed to release mapped reservation");
                    }
                }
            }
            if let Err(error) = metadata.publish() {
                if error == crate::block::BlockError::OutOfMemory {
                    metadata.restore_counts(&mut fs.block_groups);
                    return Err("No memory for mapped transfer");
                }
                drop(metadata);
                fs.fail_writes();
                return Err("Failed to reserve mapped blocks");
            }
            drop(metadata);
            persist_counts(fs, &before)?;
            planned?;
        }
        // No namespace, map, allocator or process guard survives this scope.
        let mut completed = 0;
        let mut changed = false;
        let transfer = (|| {
            let mut image = [0u8; 4096];
            for (logical, physical, allocated) in &blocks {
                let block_offset = *logical as u64 * size as u64;
                let start = offset.saturating_sub(block_offset) as usize;
                let stop = size.min((end - block_offset) as usize);
                let at = (block_offset + start as u64 - offset) as usize;
                if *allocated {
                    image[..size].fill(0);
                } else {
                    file::read_ext2_block(
                        self.device.as_ref(),
                        *physical,
                        size,
                        &mut image[..size],
                    )
                    .map_err(super::block_group::device_error("Failed to read mapped data"))?;
                }
                if *allocated || image[start..stop] != bytes[at..at + stop - start] {
                    image[start..stop].copy_from_slice(&bytes[at..at + stop - start]);
                    // A failed write may have landed too; retain dirty custody.
                    changed = true;
                    file::write_ext2_block_as(self.device.as_ref(), Role::Data, *physical, size, &image[..size])
                        .map_err(super::block_group::device_error("Failed to write mapped data"))?;
                }
                completed += 1;
            }
            Ok::<(), &'static str>(())
        })();
        let mut guard = super::data_commit_guard(self.handle.object.mount);
        let fs = guard.as_mut().expect("pinned mount");
        let ino = self
            .handle
            .verify(fs)
            .expect("transfer retains pinned inode");
        // Namespace operations may have changed links, ownership or timestamps.
        // Reload those fields instead of overwriting them with the snapshot.
        let mut inode = match fs.read_inode(ino) {
            Ok(inode) => inode,
            Err(error) => {
                fs.fail_writes();
                return Err(error);
            }
        };
        commit_groups.copy_from_slice(&fs.block_groups);
        let before = commit_groups;
        let metadata = file::MetadataBatch::new(fs.device.as_ref(), &fs.superblock, &fs.block_groups);
        let published = (|| {
            for (index, (logical, physical, allocated)) in blocks.iter().enumerate() {
                if !allocated {
                    continue;
                }
                if index < completed {
                    file::set_block_num(
                        &metadata,
                        &mut inode,
                        &fs.superblock,
                        &mut fs.block_groups,
                        *logical,
                        *physical,
                    )
                    .map_err(|_| "Failed to publish mapped pointer")?;
                    inode.i_blocks = { inode.i_blocks }.wrapping_add((size / 512) as u32);
                } else {
                    super::block_group::free_block(
                        &metadata,
                        *physical,
                        &fs.superblock,
                        &mut fs.block_groups,
                    )?;
                }
            }
            Ok::<(), &'static str>(())
        })();
        if metadata.publish().is_err() || published.is_err() {
            // An uncertain partial pointer/bitmap write fences the mount,
            // retaining reservations and refusing subsequent writers.
            drop(metadata);
            fs.fail_writes();
            return Err("Failed to publish mapped allocation");
        }
        drop(metadata);
        persist_counts(fs, &before)?;
        let mode_before = inode.i_mode;
        inode.i_mode &= !super::content_privilege(inode.i_mode);
        if changed {
            inode.update_timestamps(false, true, true);
        }
        if changed || inode.i_mode != mode_before || blocks.iter().any(|(_, _, allocated)| *allocated) {
            if fs.write_inode(ino, &inode).is_err() {
                fs.fail_writes();
                return Err("Failed to publish mapped inode");
            }
            self.handle.object.map.note_disk_write(fs.write_epoch());
        }
        transfer?;
        Ok(bytes.len())
    }
}

pub(super) fn persist_counts(
    fs: &mut Ext2Fs,
    before: &[super::Ext2BlockGroupDesc],
) -> Result<(), &'static str> {
    let total = fs
        .block_groups
        .iter()
        .map(|g| u32::from(g.bg_free_blocks_count))
        .sum();
    let total_changed = fs.superblock.s_free_blocks_count != total;
    fs.superblock.s_free_blocks_count = total;
    if super::Ext2BlockGroupDesc::write_table_changed(
        fs.device.as_ref(),
        &fs.superblock,
        &fs.block_groups,
        before,
    )
    .is_err()
        || (total_changed && fs.superblock.write_to(fs.device.as_ref()).is_err())
    {
        fs.fail_writes();
        return Err("Failed to persist mapped allocation counts");
    }
    Ok(())
}
