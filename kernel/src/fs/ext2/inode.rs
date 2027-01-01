//! ext2 Inode Structures and Operations
//!
//! This module provides the core inode structure for ext2 filesystems, including
//! file type detection, permissions handling, and inode reading from block devices.

use crate::block::{BlockDevice, BlockError};
use crate::block::write_behind::Role;
use crate::fs::ext2::file::write_ext2_block_as;

/// Convert a namespace inode number to ext2's on-disk width.
pub fn ino32(ino: u64) -> Result<u32, crate::fs::errno::Errno> {
    u32::try_from(ino).map_err(|_| crate::fs::errno::Errno(crate::syscall::errno::ENOENT))
}

/// File type constants (from i_mode upper bits)
pub const EXT2_S_IFSOCK: u16 = 0xC000; // Socket
pub const EXT2_S_IFLNK: u16 = 0xA000; // Symbolic link
pub const EXT2_S_IFREG: u16 = 0x8000; // Regular file
pub const EXT2_S_IFBLK: u16 = 0x6000; // Block device
pub const EXT2_S_IFDIR: u16 = 0x4000; // Directory
pub const EXT2_S_IFCHR: u16 = 0x2000; // Character device
pub const EXT2_S_IFIFO: u16 = 0x1000; // FIFO

/// File type mask
const EXT2_S_IFMT: u16 = 0xF000;

/// Permission bits
pub const EXT2_S_IRUSR: u16 = 0x0100; // User read
pub const EXT2_S_IWUSR: u16 = 0x0080; // User write
pub const EXT2_S_IXUSR: u16 = 0x0040; // User execute
pub const EXT2_S_IRGRP: u16 = 0x0020; // Group read
pub const EXT2_S_IWGRP: u16 = 0x0010; // Group write
pub const EXT2_S_IXGRP: u16 = 0x0008; // Group execute
pub const EXT2_S_IROTH: u16 = 0x0004; // Other read
pub const EXT2_S_IWOTH: u16 = 0x0002; // Other write
pub const EXT2_S_IXOTH: u16 = 0x0001; // Other execute

/// Permission mask
const EXT2_S_PERM_MASK: u16 = 0x0FFF;

/// `i_flags` bit: the directory has a hash index of its names, which this driver
/// neither reads nor keeps. The root of the index lies behind `..` in the first
/// block, and its other blocks look like one empty record each, so a reader of
/// the records sees a directory like any other (Linux kernel documentation,
/// ext4, "Hash Tree Directories").
pub const EXT2_INDEX_FL: u32 = 0x1000;

/// The first 128 bytes of an inode as they lie on the disk, little-endian
/// (Dave Poirier, The Second Extended File System, "Inode Table"). A larger
/// inode has more behind them (`read_with_time_extra`).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct Ext2Inode {
    /// The file's type (`EXT2_S_IFMT`) and its permission bits.
    pub i_mode: u16,
    /// The low half of the owner's number; the high half is in `i_osd2`.
    pub i_uid: u16,
    /// The low half of the length in bytes; a regular file's high half is
    /// `i_dir_acl`.
    pub i_size: u32,
    /// Last read, in seconds since 1970, as the three after it.
    pub i_atime: u32,
    /// Last change of the inode.
    pub i_ctime: u32,
    /// Last change of the contents.
    pub i_mtime: u32,
    /// When the inode was freed, 0 while it is in use.
    pub i_dtime: u32,
    /// The low half of the group's number; the high half is in `i_osd2`.
    pub i_gid: u16,
    /// Names and directory entries that lead here.
    pub i_links_count: u16,
    /// Space the file takes, its pointer blocks included, in units of 512
    /// bytes whatever the block size.
    pub i_blocks: u32,
    pub i_flags: u32,
    /// Meaning left to the operating system that made the filesystem.
    pub i_osd1: u32,
    /// Where the contents are: 12 data blocks, then a block of pointers, a
    /// block of pointers to those, and one more level. 0 is a hole. A short
    /// symbolic link keeps its target here, a device its number.
    pub i_block: [u32; 15],
    /// Tells apart the files that had this inode one after the other.
    pub i_generation: u32,
    /// The block with the extended attributes, or 0.
    pub i_file_acl: u32,
    /// The high half of a regular file's length.
    pub i_dir_acl: u32,
    /// Where a fragment would be. Fragments were never used.
    pub i_faddr: u32,
    /// As `i_osd1`; bytes 4 to 7 are the high halves of the owner and group.
    pub i_osd2: [u8; 12],
}

const _: () = assert!(core::mem::size_of::<Ext2Inode>() == 128);

/// File type enumeration
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileType {
    Regular,
    Directory,
    CharDevice,
    BlockDevice,
    Fifo,
    Socket,
    SymLink,
    Unknown,
}

impl Ext2Inode {
    /// Parse an inode from a 128-byte slice
    ///
    /// # Safety
    /// The slice must be exactly 128 bytes and contain a valid ext2 inode structure.
    ///
    /// # Panics
    /// Panics if the slice length is not exactly 128 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        assert_eq!(bytes.len(), 128, "inode must be exactly 128 bytes");

        // Safety: We're casting a byte slice to a packed struct
        // This is safe because:
        // 1. The struct is #[repr(C, packed)] matching on-disk layout
        // 2. We've verified exactly 128 bytes (size of Ext2Inode)
        // 3. All field types are Copy and have no invalid bit patterns
        unsafe {
            let ptr = bytes.as_ptr() as *const Ext2Inode;
            ptr.read_unaligned()
        }
    }

    /// Read an inode from the device
    ///
    /// Inode numbers are 1-indexed (inode 1 is bad blocks, inode 2 is root).
    ///
    /// # Algorithm
    /// 1. Calculate which block group contains this inode
    /// 2. Calculate the local index within that block group's inode table
    /// 3. Read from the inode table block at the appropriate offset
    ///
    /// # Arguments
    /// * `device` - The block device to read from
    /// * `inode_num` - The inode number (1-indexed)
    /// * `superblock` - The ext2 superblock (for inodes_per_group, inode_size)
    /// * `block_groups` - Array of block group descriptors
    ///
    /// # Returns
    /// The inode structure, or a BlockError if reading fails
    pub fn read_from<B: BlockDevice + ?Sized>(
        device: &B,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
    ) -> Result<Self, BlockError> {
        Self::read_prefix(device, inode_num, superblock, block_groups, false)
            .map(|(inode, _)| inode)
    }

    /// Read the inode and its atime, mtime and ctime extension words. `write_to`
    /// clears the one of a time that it changes.
    pub fn read_with_time_extra<B: BlockDevice + ?Sized>(
        device: &B,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
    ) -> Result<(Self, [u32; 3]), BlockError> {
        Self::read_prefix(device, inode_num, superblock, block_groups, true)
    }

    /// Where inode `inode_num` lies: the first device block of its ext2 block,
    /// and its offset in that ext2 block. A directory record can name any
    /// number, so one past the filesystem's count, or that no block group
    /// holds, is an error.
    pub(super) fn position(
        device_block_size: usize,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
    ) -> Result<(u64, usize), BlockError> {
        // Inode numbers start at 1.
        let index = inode_num.checked_sub(1).ok_or(BlockError::OutOfBounds)?;
        if index >= superblock.s_inodes_count {
            return Err(BlockError::OutOfBounds);
        }
        let per_group = superblock.s_inodes_per_group;
        let group = block_groups.get((index / per_group) as usize).ok_or(BlockError::OutOfBounds)?;
        let offset = (index % per_group) as usize * superblock.inode_size();
        let block_size = superblock.block_size();
        let block = u64::from(group.bg_inode_table) + (offset / block_size) as u64;
        Ok((block * (block_size / device_block_size) as u64, offset % block_size))
    }

    /// All bytes of an inode, in `block`, which gets those of its sectors.
    pub(super) fn raw<'a, B: BlockDevice + ?Sized>(
        device: &B,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
        block: &'a mut [u8; 4096],
    ) -> Result<&'a [u8], BlockError> {
        let sector = device.block_size();
        let (start, offset) = Self::position(sector, inode_num, superblock, block_groups)?;
        let end = offset + superblock.inode_size();
        let sectors = offset / sector..end.div_ceil(sector);
        let bytes = block.get_mut(sectors.start * sector..sectors.end * sector).ok_or(BlockError::OutOfBounds)?;
        device.read_blocks(start + sectors.start as u64, sectors.len(), bytes)?;
        Ok(&block[offset..end])
    }

    fn read_prefix<B: BlockDevice + ?Sized>(
        device: &B,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
        extended_times: bool,
    ) -> Result<(Self, [u32; 3]), BlockError> {
        let device_block_size = device.block_size();
        let (start_device_block, offset_in_ext2_block) =
            Self::position(device_block_size, inode_num, superblock, block_groups)?;

        // Cap the extension at this inode's length, even if the next inode
        // lies in the same device sector.
        let tail_size = superblock.inode_size().saturating_sub(128);
        let summed = superblock.seed().is_some();
        let prefix_size = 128 + if summed { tail_size } else if extended_times { tail_size.min(16) } else { 0 };
        let first_sector = offset_in_ext2_block / device_block_size;
        let sector_end = (offset_in_ext2_block + prefix_size).div_ceil(device_block_size);
        let mut block_buf = [0u8; 4096];
        for i in first_sector..sector_end {
            device.read_block(
                start_device_block + i as u64,
                &mut block_buf[i * device_block_size..(i + 1) * device_block_size],
            )?;
        }

        let prefix = &block_buf[offset_in_ext2_block..offset_in_ext2_block + prefix_size];
        if summed && !super::ext4::is_inode(superblock, inode_num, prefix) {
            return Err(BlockError::IoError);
        }
        let (base, extra) = prefix.split_at(128);
        let mut time_extra = [0; 3];
        if let Some(size) = extra.get(..2) {
            let size = u16::from_le_bytes(size.try_into().unwrap()) as usize;
            if size > tail_size {
                return Err(BlockError::IoError);
            }
            let fields = &extra[..size.min(extra.len())];
            for (word, offset) in time_extra.iter_mut().zip([12, 8, 4]) {
                if let Some(bytes) = fields.get(offset..offset + 4) {
                    *word = u32::from_le_bytes(bytes.try_into().unwrap());
                }
            }
        }
        let mut inode = Self::from_bytes(base);
        if superblock.is_ext4() {
            if inode.is_impossible(superblock) {
                return Err(BlockError::IoError);
            }
            let block = start_device_block / (superblock.block_size() / device_block_size) as u64;
            inode = inode.placed(superblock, inode_num, block);
        }
        Ok((inode, time_extra))
    }

    /// Linux ext2 stores the upper half of each ownership ID in i_osd2.
    pub fn uid(&self) -> u32 {
        self.i_uid as u32 | ((u16::from_le_bytes([self.i_osd2[4], self.i_osd2[5]]) as u32) << 16)
    }

    pub fn gid(&self) -> u32 {
        self.i_gid as u32 | ((u16::from_le_bytes([self.i_osd2[6], self.i_osd2[7]]) as u32) << 16)
    }

    /// The mode, owner and group an access check reads.
    pub fn attrs(&self) -> crate::fs::attrs::InodeAttrs {
        crate::fs::attrs::InodeAttrs::new(self.i_mode as u32, self.uid(), self.gid())
    }

    pub fn set_owner(&mut self, uid: u32, gid: u32) {
        self.i_uid = uid as u16;
        self.i_gid = gid as u16;
        self.i_osd2[4..6].copy_from_slice(&((uid >> 16) as u16).to_le_bytes());
        self.i_osd2[6..8].copy_from_slice(&((gid >> 16) as u16).to_le_bytes());
    }

    /// Get file type from mode
    pub fn file_type(&self) -> FileType {
        // Safety: Reading from packed struct requires unaligned access
        let mode = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.i_mode)) };
        match mode & EXT2_S_IFMT {
            EXT2_S_IFREG => FileType::Regular,
            EXT2_S_IFDIR => FileType::Directory,
            EXT2_S_IFCHR => FileType::CharDevice,
            EXT2_S_IFBLK => FileType::BlockDevice,
            EXT2_S_IFIFO => FileType::Fifo,
            EXT2_S_IFSOCK => FileType::Socket,
            EXT2_S_IFLNK => FileType::SymLink,
            _ => FileType::Unknown,
        }
    }

    /// Check if this is a directory
    pub fn is_dir(&self) -> bool {
        matches!(self.file_type(), FileType::Directory)
    }

    /// Check if this is a regular file
    pub fn is_file(&self) -> bool {
        matches!(self.file_type(), FileType::Regular)
    }

    /// Check if this is a symbolic link
    pub fn is_symlink(&self) -> bool {
        matches!(self.file_type(), FileType::SymLink)
    }

    /// Get file size (combines i_size and i_dir_acl for large files)
    ///
    /// For regular files in ext2 revision 1+, the high 32 bits of the file size
    /// are stored in i_dir_acl. This allows files larger than 4GB.
    pub fn size(&self) -> u64 {
        // Safety: Reading from packed struct requires unaligned access
        let low_bits =
            unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.i_size)) } as u64;

        // For regular files, i_dir_acl contains high 32 bits of size
        if self.is_file() {
            let high_bits =
                unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.i_dir_acl)) } as u64;
            (high_bits << 32) | low_bits
        } else {
            low_bits
        }
    }

    /// Get permissions (lower 12 bits of mode)
    pub fn permissions(&self) -> u16 {
        // Safety: Reading from packed struct requires unaligned access
        let mode = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.i_mode)) };
        mode & EXT2_S_PERM_MASK
    }

    /// Whether a successful read should refresh this inode under relatime.
    pub fn needs_atime_update(&self) -> bool {
        let now = crate::time::current_unix_time() as u32;
        self.i_flags & crate::fs::attrs::inode_flags::NOATIME == 0
            && now > self.i_atime
            && (self.i_atime <= self.i_mtime
                || self.i_atime <= self.i_ctime
                || now.saturating_sub(self.i_atime) >= 86400)
    }

    /// Update timestamps on the inode
    ///
    /// # Arguments
    /// * `update_atime` - Update access time
    /// * `update_mtime` - Update modification time
    /// * `update_ctime` - Update change time
    ///
    /// # Example
    /// ```
    /// # use kernel::fs::ext2::Ext2Inode;
    /// # let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
    /// // After writing to a file
    /// inode.update_timestamps(false, true, true);
    ///
    /// // After reading from a file
    /// inode.update_timestamps(true, false, false);
    ///
    /// // After changing inode metadata (chmod, chown, etc.)
    /// inode.update_timestamps(false, false, true);
    /// ```
    pub fn update_timestamps(
        &mut self,
        update_atime: bool,
        update_mtime: bool,
        update_ctime: bool,
    ) {
        let now = crate::time::current_unix_time() as u32;

        if update_atime {
            self.i_atime = now;
        }
        if update_mtime {
            self.i_mtime = now;
        }
        if update_ctime {
            self.i_ctime = now;
        }
    }
}

/// What becomes of the bytes behind an inode's first 128 when it is written.
#[derive(Clone, Copy)]
pub(crate) enum Behind<'a> {
    /// They stay, but for the finer half of a time whose seconds are others.
    Stays,
    /// They stay, but the ctime is set, and so may the two others be, perhaps
    /// to the seconds that they had.
    Times { mtime: bool, atime: bool },
    /// The ctime is set, and the last of them are these: the attributes.
    Attributes(&'a [u8]),
    /// None stays: a new file takes the inode and inherits nothing.
    Goes,
}

/// Root directory inode number
pub const EXT2_ROOT_INO: u32 = 2;

/// Bad blocks inode
pub const EXT2_BAD_INO: u32 = 1;

/// First non-reserved inode (ext2 uses 11 for rev 0, s_first_ino for rev 1+)
pub const EXT2_FIRST_INO: u32 = 11;

/// Count a new directory inode in its group's directory count.
pub(super) fn note_directory_used(
    ino: u32,
    superblock: &super::Ext2Superblock,
    groups: &mut [super::Ext2BlockGroupDesc],
) {
    let Some(adjusted) = ino.checked_sub(1) else { return };
    if let Some(group) = groups.get_mut((adjusted / superblock.s_inodes_per_group) as usize) {
        group.bg_used_dirs_count = group.bg_used_dirs_count.saturating_add(1);
    }
}

/// Take a freed directory inode out of its group's directory count, which
/// mkdir raised when it allocated the inode.
pub(super) fn note_directory_freed(
    ino: u32,
    superblock: &super::Ext2Superblock,
    groups: &mut [super::Ext2BlockGroupDesc],
) {
    let Some(adjusted) = ino.checked_sub(1) else { return };
    if let Some(group) = groups.get_mut((adjusted / superblock.s_inodes_per_group) as usize) {
        group.bg_used_dirs_count = group.bg_used_dirs_count.saturating_sub(1);
    }
}

/// Clear an orphan inode's bitmap bit and post it to its group. Same
/// contract as orphan block release: retain write custody until counts post.
pub(super) fn release_orphan_inode<B: BlockDevice + ?Sized>(
    device: &B, ino: u32, superblock: &super::Ext2Superblock, groups: &mut [super::Ext2BlockGroupDesc],
    write_attempted: &mut bool,
) -> Result<bool, &'static str> {
    let Some(adjusted) = ino.checked_sub(1) else { return Ok(false) };
    let index = (adjusted / superblock.s_inodes_per_group) as usize;
    if index >= groups.len() { return Ok(false); }
    let local = adjusted % superblock.s_inodes_per_group;
    let size = superblock.block_size();
    if local as usize / 8 >= size { return Ok(false); }
    let mut bitmap = [0u8; 4096];
    let is_good = super::groups::read_map(device, superblock, groups, index, true, &mut bitmap[..size])
        .map_err(super::block_group::device_error("Failed to read inode bitmap"))?;
    // One that was good is not once a write of it failed.
    if !is_good && !*write_attempted { return Ok(false); }
    let group = &mut groups[index];
    let bit = 1 << (local % 8);
    if bitmap[local as usize / 8] & bit != 0 {
        bitmap[local as usize / 8] &= !bit;
        *write_attempted = true;
        write_ext2_block_as(device, Role::Freed, group.bg_inode_bitmap, size, &bitmap[..size])
            .map_err(super::block_group::device_error("Failed to write inode bitmap"))?;
    } else if !*write_attempted {
        return Ok(false);
    }
    super::groups::note_map(superblock, group, true, &bitmap[..size]);
    group.bg_free_inodes_count = group.bg_free_inodes_count.saturating_add(1);
    Ok(true)
}

impl Ext2Inode {
    /// Write an inode to the device
    ///
    /// Writes the inode structure to the correct location in the inode table.
    ///
    /// # Arguments
    /// * `device` - The block device to write to
    /// * `inode_num` - The inode number (1-indexed)
    /// * `superblock` - The ext2 superblock
    /// * `block_groups` - Array of block group descriptors
    pub fn write_to<B: BlockDevice + ?Sized>(
        &self,
        device: &B,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
    ) -> Result<(), BlockError> {
        self.write_with(device, inode_num, superblock, block_groups, Behind::Stays, None)
    }

    /// `write_to`, for a change that says what becomes of the bytes behind.
    /// `held` gets all bytes that the inode had, if it has room for them.
    pub(super) fn write_with<B: BlockDevice + ?Sized>(
        &self,
        device: &B,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
        behind: Behind,
        held: Option<&mut alloc::vec::Vec<u8>>,
    ) -> Result<(), BlockError> {
        Self::change_raw(device, inode_num, superblock, block_groups, |bytes| {
            if let Some(held) = held.filter(|held| held.capacity() - held.len() >= bytes.len()) {
                held.extend_from_slice(bytes);
            }
            let (base, extra) = bytes.split_at_mut(128);
            let was = Self::from_bytes(base);
            let stored = match behind {
                _ if !superblock.is_ext4() => *self,
                Behind::Goes => self.stored(superblock, &Self { i_osd1: 0, i_faddr: 0, ..was }),
                _ => self.stored(superblock, &was),
            };
            // SAFETY: an inode is 128 bytes of plain numbers, without gaps.
            let now = unsafe { &*(&raw const stored).cast::<[u8; 128]>() };
            let changed = self.write_extra(&was, extra, behind, superblock.extra_size()) || *base != *now;
            base.copy_from_slice(now);
            changed
        })
    }

    /// Put back `raw`, all bytes of an inode as they were before a change that
    /// failed, of which `was` is the inode. Its ctime can be one that waited for
    /// its write then, and that the change took over.
    pub(super) fn restore<B: BlockDevice + ?Sized>(
        device: &B,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
        raw: &[u8],
        was: &Self,
    ) -> Result<(), BlockError> {
        Self::change_raw(device, inode_num, superblock, block_groups, |bytes| {
            bytes.copy_from_slice(raw);
            true
        })?;
        let mut inode = Self::from_bytes(&raw[..128]);
        if inode.i_ctime == was.i_ctime {
            return Ok(());
        }
        if superblock.is_ext4() {
            inode = inode.placed(superblock, inode_num, 0);
        }
        inode.i_ctime = was.i_ctime;
        inode.write_to(device, inode_num, superblock, block_groups)
    }

    /// Read an inode's bytes, let `change` say whether it changed them, and
    /// write them back.
    pub(super) fn change_raw<B: BlockDevice + ?Sized>(
        device: &B,
        inode_num: u32,
        superblock: &super::Ext2Superblock,
        block_groups: &[super::Ext2BlockGroupDesc],
        change: impl FnOnce(&mut [u8]) -> bool,
    ) -> Result<(), BlockError> {
        let device_block_size = device.block_size();
        let (start_device_block, offset_in_ext2_block) =
            Self::position(device_block_size, inode_num, superblock, block_groups)?;

        // Preserve neighboring inodes and extended inode fields, but do not
        // read or rewrite sectors this inode does not occupy.
        let first_sector = offset_in_ext2_block / device_block_size;
        let sector_end = (offset_in_ext2_block + superblock.inode_size()).div_ceil(device_block_size);
        let mut block_buf = [0u8; 4096];
        for i in first_sector..sector_end {
            device.read_block_for_update(
                start_device_block + i as u64,
                &mut block_buf[i * device_block_size..(i + 1) * device_block_size],
            )?;
        }

        let raw = &mut block_buf[offset_in_ext2_block..offset_in_ext2_block + superblock.inode_size()];
        if !change(raw) {
            return Ok(());
        }
        super::ext4::finish_inode(superblock, inode_num, raw);

        // Only the sectors with this inode, all of them at once.
        device.write_as(
            Role::Inode,
            start_device_block + first_sector as u64,
            sector_end - first_sector,
            &block_buf[first_sector * device_block_size..sector_end * device_block_size],
        )
    }

    /// `extra` is what an inode of more than 128 bytes has behind them: its
    /// length, the finer halves of the times, and extended attributes (Linux
    /// kernel documentation, ext4, "Index Nodes"). A time that changed or was
    /// set has the bits past 31 that its seconds need, and no part of a second.
    /// `fields` of them are for a new inode, the time that it was made among them.
    /// Returns whether a byte is another now.
    fn write_extra(&self, was: &Self, extra: &mut [u8], behind: Behind, fields: usize) -> bool {
        let set = match behind {
            Behind::Goes => {
                let mut new = [0; 32];
                if (4..=extra.len()).contains(&fields) {
                    new[..2].copy_from_slice(&(fields as u16).to_le_bytes());
                    let finer = |time: u32| time >> 31;
                    let words = [finer(self.i_ctime), finer(self.i_mtime), finer(self.i_atime), self.i_ctime, finer(self.i_ctime)];
                    for (at, word) in (4..fields.min(24)).step_by(4).zip(words) {
                        new[at..at + 4].copy_from_slice(&word.to_le_bytes());
                    }
                }
                let new = &new[..extra.len().min(32)];
                let changed = !extra.starts_with(new) || extra[new.len()..].iter().any(|byte| *byte != 0);
                extra.fill(0);
                extra[..new.len()].copy_from_slice(new);
                return changed;
            }
            Behind::Stays => [false; 3],
            Behind::Times { mtime, atime } => [true, mtime, atime],
            Behind::Attributes(_) => [true, false, false],
        };
        let mut changed = false;
        if let Behind::Attributes(area) = behind {
            let start = extra.len() - area.len();
            changed = extra[start..] != *area;
            extra[start..].copy_from_slice(area);
        }
        let &mut [low, high, ..] = extra else { return changed };
        let Some(fields) = extra.get_mut(..usize::from(u16::from_le_bytes([low, high]))) else { return changed };
        for ((at, was, now), set) in [
            (4, was.i_ctime, self.i_ctime), (8, was.i_mtime, self.i_mtime), (12, was.i_atime, self.i_atime),
        ].into_iter().zip(set) {
            if let Some(field) = fields.get_mut(at..at + 4).filter(|_| set || was != now) {
                let bits = (now >> 31).to_le_bytes();
                changed |= *field != bits;
                field.copy_from_slice(&bits);
            }
        }
        changed
    }

    /// Create a new empty regular file inode
    ///
    /// Initializes all fields for a new regular file with the given mode.
    ///
    /// # Arguments
    /// * `mode` - File mode (permissions) - file type bits are added automatically
    /// * `uid`, `gid` - Owner and group (the creator's effective IDs)
    pub fn new_regular_file(mode: u16, uid: u16, gid: u16) -> Self {
        let now = crate::time::current_unix_time() as u32;

        Self {
            i_mode: EXT2_S_IFREG | (mode & 0o7777),
            i_uid: uid,
            i_size: 0,
            i_atime: now,
            i_ctime: now,
            i_mtime: now,
            i_dtime: 0,
            i_gid: gid,
            i_links_count: 1, // One link from the directory entry
            i_blocks: 0,      // No data blocks allocated yet
            i_flags: 0,
            i_osd1: 0,
            i_block: [0; 15], // No blocks allocated
            i_generation: 0,
            i_file_acl: 0,
            i_dir_acl: 0,
            i_faddr: 0,
            i_osd2: [0; 12],
        }
    }

    /// Create a new symbolic link inode
    ///
    /// Initializes all fields for a new symbolic link. The target path can be stored
    /// either inline in i_block (fast symlink, for paths of less than 60 bytes, since
    /// e2fsck wants a NUL behind it) or in a data block (for longer paths).
    ///
    /// # Arguments
    /// * `target` - The symlink target path
    ///
    /// # Returns
    /// A new inode configured as a symbolic link
    pub fn new_symlink(target: impl AsRef<[u8]>) -> Self {
        let target = target.as_ref();
        let now = crate::time::current_unix_time() as u32;
        let target_len = target.len();

        let mut inode = Self {
            i_mode: EXT2_S_IFLNK | 0o777, // Symlinks typically have full permissions
            i_uid: 0,                     // root for now
            i_size: target_len as u32,    // Size is the length of the target path
            i_atime: now,
            i_ctime: now,
            i_mtime: now,
            i_dtime: 0,
            i_gid: 0,         // root for now
            i_links_count: 1, // One link from the directory entry
            i_blocks: 0,      // Updated if using data block
            i_flags: 0,
            i_osd1: 0,
            i_block: [0; 15], // Will store target if fast symlink
            i_generation: 0,
            i_file_acl: 0,
            i_dir_acl: 0,
            i_faddr: 0,
            i_osd2: [0; 12],
        };

        // Fast symlink: store target in i_block array if it fits with a NUL
        // i_block is 15 * 4 = 60 bytes
        if target_len < 60 {
            let target_bytes = target;
            // Safety: We're writing bytes into the i_block array which is u32[15]
            // We treat it as a byte array of 60 bytes
            // Use addr_of_mut! to get a raw pointer without creating a reference to packed field
            let block_ptr = core::ptr::addr_of_mut!(inode.i_block) as *mut u8;
            let block_bytes = unsafe { core::slice::from_raw_parts_mut(block_ptr, 60) };
            block_bytes[..target_len].copy_from_slice(target_bytes);
            // i_blocks stays 0 for fast symlinks (no data blocks used)
        }
        // For longer targets, the caller must allocate a data block and store the target there

        inode
    }

    /// Create a new directory inode
    ///
    /// Initializes all fields for a new directory with the given mode.
    /// The directory starts with link count 2 (self via "." and parent via entry).
    ///
    /// # Arguments
    /// * `mode` - Directory permissions (e.g., 0o755) - directory type bits are added automatically
    pub fn new_directory(mode: u16) -> Self {
        let now = crate::time::current_unix_time() as u32;

        Self {
            // Sticky and set-group-ID (inherited from a set-group-ID parent) survive.
            i_mode: EXT2_S_IFDIR | (mode & 0o3777),
            i_uid: 0,  // root for now
            i_size: 0, // Will be set when directory data is written
            i_atime: now,
            i_ctime: now,
            i_mtime: now,
            i_dtime: 0,
            i_gid: 0,         // root for now
            i_links_count: 2, // Self via "." and parent via directory entry
            i_blocks: 0,      // Will be set when blocks are allocated
            i_flags: 0,
            i_osd1: 0,
            i_block: [0; 15], // No blocks allocated yet
            i_generation: 0,
            i_file_acl: 0,
            i_dir_acl: 0,
            i_faddr: 0,
            i_osd2: [0; 12],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper function to create a mock 128-byte ext2 inode buffer
    ///
    /// Layout (little-endian):
    /// - offset 0x00: i_mode (u16) - file type + permissions
    /// - offset 0x02: i_uid (u16) - owner UID
    /// - offset 0x04: i_size (u32) - file size (lower 32 bits)
    /// - offset 0x08: i_atime (u32)
    /// - offset 0x0C: i_ctime (u32)
    /// - offset 0x10: i_mtime (u32)
    /// - offset 0x14: i_dtime (u32)
    /// - offset 0x18: i_gid (u16) - group ID
    /// - offset 0x1A: i_links_count (u16)
    /// - offset 0x1C: i_blocks (u32)
    /// - offset 0x20: i_flags (u32)
    /// - offset 0x24: i_osd1 (u32)
    /// - offset 0x28: i_block[15] (15 * u32 = 60 bytes)
    /// - offset 0x64: i_generation (u32)
    /// - offset 0x68: i_file_acl (u32)
    /// - offset 0x6C: i_dir_acl (u32) - or high 32 bits of size for regular files
    /// - offset 0x70: i_faddr (u32)
    /// - offset 0x74: i_osd2[12] (12 bytes)
    fn create_mock_inode(
        mode: u16,
        uid: u16,
        gid: u16,
        size: u32,
        links_count: u16,
        blocks: &[u32; 15],
    ) -> [u8; 128] {
        let mut buf = [0u8; 128];

        // i_mode at offset 0
        buf[0..2].copy_from_slice(&mode.to_le_bytes());
        // i_uid at offset 2
        buf[2..4].copy_from_slice(&uid.to_le_bytes());
        // i_size at offset 4
        buf[4..8].copy_from_slice(&size.to_le_bytes());
        // i_atime at offset 8 (leave as 0)
        // i_ctime at offset 12 (leave as 0)
        // i_mtime at offset 16 (leave as 0)
        // i_dtime at offset 20 (leave as 0)
        // i_gid at offset 24
        buf[24..26].copy_from_slice(&gid.to_le_bytes());
        // i_links_count at offset 26
        buf[26..28].copy_from_slice(&links_count.to_le_bytes());
        // i_blocks at offset 28 (leave as 0)
        // i_flags at offset 32 (leave as 0)
        // i_osd1 at offset 36 (leave as 0)
        // i_block[15] at offset 40
        for (i, &block) in blocks.iter().enumerate() {
            let offset = 40 + i * 4;
            buf[offset..offset + 4].copy_from_slice(&block.to_le_bytes());
        }
        // i_generation at offset 100 (leave as 0)
        // i_file_acl at offset 104 (leave as 0)
        // i_dir_acl at offset 108 (leave as 0)
        // i_faddr at offset 112 (leave as 0)
        // i_osd2[12] at offset 116 (leave as 0)

        buf
    }

    #[test]
    fn test_inode_struct_size() {
        // Verify the inode structure is exactly 128 bytes
        assert_eq!(core::mem::size_of::<Ext2Inode>(), 128);
    }

    #[test]
    fn test_file_type_constants() {
        // Verify file type constants are correct
        assert_eq!(EXT2_S_IFREG & EXT2_S_IFMT, EXT2_S_IFREG);
        assert_eq!(EXT2_S_IFDIR & EXT2_S_IFMT, EXT2_S_IFDIR);
        assert_eq!(EXT2_S_IFLNK & EXT2_S_IFMT, EXT2_S_IFLNK);
    }

    #[test]
    fn test_inode_file_type_regular() {
        // Create a regular file inode (mode = 0o100644 = S_IFREG | rw-r--r--)
        let mode = EXT2_S_IFREG | 0o644;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 1000, 1000, 1024, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.file_type(), FileType::Regular);
        assert!(inode.is_file());
        assert!(!inode.is_dir());
        assert!(!inode.is_symlink());
    }

    #[test]
    fn test_inode_file_type_directory() {
        // Create a directory inode (mode = 0o040755 = S_IFDIR | rwxr-xr-x)
        let mode = EXT2_S_IFDIR | 0o755;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 4096, 2, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.file_type(), FileType::Directory);
        assert!(inode.is_dir());
        assert!(!inode.is_file());
        assert!(!inode.is_symlink());
    }

    #[test]
    fn test_inode_file_type_symlink() {
        // Create a symbolic link inode (mode = 0o120777 = S_IFLNK | rwxrwxrwx)
        let mode = EXT2_S_IFLNK | 0o777;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 32, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.file_type(), FileType::SymLink);
        assert!(inode.is_symlink());
        assert!(!inode.is_file());
        assert!(!inode.is_dir());
    }

    #[test]
    fn test_inode_file_type_block_device() {
        let mode = EXT2_S_IFBLK | 0o660;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 0, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.file_type(), FileType::BlockDevice);
    }

    #[test]
    fn test_inode_file_type_char_device() {
        let mode = EXT2_S_IFCHR | 0o666;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 0, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.file_type(), FileType::CharDevice);
    }

    #[test]
    fn test_inode_file_type_fifo() {
        let mode = EXT2_S_IFIFO | 0o644;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 0, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.file_type(), FileType::Fifo);
    }

    #[test]
    fn test_inode_file_type_socket() {
        let mode = EXT2_S_IFSOCK | 0o755;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 0, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.file_type(), FileType::Socket);
    }

    #[test]
    fn test_inode_size_regular_file() {
        // Test a regular file with size = 1024 bytes
        let mode = EXT2_S_IFREG | 0o644;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 1000, 1000, 1024, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.size(), 1024);
    }

    #[test]
    fn test_inode_size_directory() {
        // Test a directory with size = 4096 bytes
        let mode = EXT2_S_IFDIR | 0o755;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 4096, 2, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.size(), 4096);
    }

    #[test]
    fn test_inode_size_large_file() {
        // Test a large file using i_dir_acl for high 32 bits
        // Total size = (1 << 32) + 1000 = 4294968296 bytes
        let mode = EXT2_S_IFREG | 0o644;
        let blocks = [0u32; 15];
        let mut buf = create_mock_inode(mode, 1000, 1000, 1000, 1, &blocks);

        // Set i_dir_acl (offset 108) to 1 for high 32 bits
        buf[108..112].copy_from_slice(&1u32.to_le_bytes());

        let inode = Ext2Inode::from_bytes(&buf);

        // For regular files, size = (i_dir_acl << 32) | i_size
        assert_eq!(inode.size(), (1u64 << 32) + 1000);
    }

    #[test]
    fn test_inode_mode_parsing_permissions() {
        // Test permission bits extraction: rw-r--r-- = 0o644
        let mode = EXT2_S_IFREG | 0o644;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 1000, 1000, 1024, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.permissions(), 0o644);
        assert!(inode.permissions() & EXT2_S_IRUSR != 0); // User read
        assert!(inode.permissions() & EXT2_S_IWUSR != 0); // User write
        assert!(inode.permissions() & EXT2_S_IXUSR == 0); // No user execute
        assert!(inode.permissions() & EXT2_S_IRGRP != 0); // Group read
        assert!(inode.permissions() & EXT2_S_IWGRP == 0); // No group write
        assert!(inode.permissions() & EXT2_S_IROTH != 0); // Other read
    }

    #[test]
    fn test_inode_mode_parsing_executable() {
        // Test permission bits for executable: rwxr-xr-x = 0o755
        let mode = EXT2_S_IFREG | 0o755;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 2048, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.permissions(), 0o755);
        assert!(inode.permissions() & EXT2_S_IXUSR != 0); // User execute
        assert!(inode.permissions() & EXT2_S_IXGRP != 0); // Group execute
        assert!(inode.permissions() & EXT2_S_IXOTH != 0); // Other execute
    }

    #[test]
    fn test_inode_block_pointers() {
        // Create an inode with specific block pointers
        let mode = EXT2_S_IFREG | 0o644;
        let blocks: [u32; 15] = [
            100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110,
            111, // Direct blocks [0-11]
            200, // Single indirect [12]
            300, // Double indirect [13]
            400, // Triple indirect [14]
        ];
        let buf = create_mock_inode(mode, 1000, 1000, 1024, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        // Verify direct blocks [0-11]
        for i in 0..12 {
            // Safety: reading from packed struct
            let block = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_block[i])) };
            assert_eq!(block, 100 + i as u32, "Direct block {} mismatch", i);
        }

        // Verify indirect block pointers
        let single_indirect = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_block[12])) };
        let double_indirect = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_block[13])) };
        let triple_indirect = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_block[14])) };

        assert_eq!(single_indirect, 200, "Single indirect block mismatch");
        assert_eq!(double_indirect, 300, "Double indirect block mismatch");
        assert_eq!(triple_indirect, 400, "Triple indirect block mismatch");
    }

    #[test]
    fn test_inode_uid_gid() {
        // Test UID and GID parsing
        let mode = EXT2_S_IFREG | 0o644;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 1000, 500, 1024, 1, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        // Safety: reading from packed struct
        let uid = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_uid)) };
        let gid = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_gid)) };

        assert_eq!(uid, 1000);
        assert_eq!(gid, 500);
    }

    #[test]
    fn test_inode_links_count() {
        // Test links count parsing
        let mode = EXT2_S_IFDIR | 0o755;
        let blocks = [0u32; 15];
        let buf = create_mock_inode(mode, 0, 0, 4096, 5, &blocks);

        let inode = Ext2Inode::from_bytes(&buf);

        // Safety: reading from packed struct
        let links = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_links_count)) };
        assert_eq!(links, 5);
    }

    #[test]
    #[should_panic(expected = "inode must be exactly 128 bytes")]
    fn test_inode_from_bytes_wrong_size() {
        // Test that from_bytes panics with wrong size
        let buf = [0u8; 64];
        let _ = Ext2Inode::from_bytes(&buf);
    }

    #[test]
    fn test_inode_zero_initialized() {
        // Test a zero-initialized inode
        let buf = [0u8; 128];
        let inode = Ext2Inode::from_bytes(&buf);

        assert_eq!(inode.file_type(), FileType::Unknown);
        assert_eq!(inode.size(), 0);
        assert_eq!(inode.permissions(), 0);
    }
}
