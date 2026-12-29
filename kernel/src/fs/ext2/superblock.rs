//! ext2 superblock structures and parsing
//!
//! The superblock contains critical filesystem metadata and is always located
//! at byte offset 1024 from the start of the device.

use super::ext4::READABLE;
use crate::block::{BlockDevice, BlockError};
use core::mem;

/// ext2 magic number - identifies an ext2 filesystem
const EXT2_SUPER_MAGIC: u16 = 0xEF53;

/// Superblock offset from start of device (always 1024 bytes)
const SUPERBLOCK_OFFSET: usize = 1024;

/// `s_state` bit: errors were detected, so the filesystem needs checking.
pub const EXT2_ERROR_FS: u16 = 2;

/// Most names one inode may have, which pathconf(3) reports as `_PC_LINK_MAX`
/// (`libbreenix-libc`, `conf.rs`). The count on disk has 16 bits, so this
/// leaves it room.
pub const MAX_LINKS: u16 = 32_000;

/// `s_feature_incompat` bit: a directory record has the file's type in the
/// high byte of the name's length.
const FEATURE_FILETYPE: u32 = 2;

/// The `s_feature_ro_compat` bits of what this driver keeps when it writes:
/// copies of the superblock in some groups only (1), and files of 2 GiB and
/// more (2).
const WRITABLE_FEATURES: u32 = 1 | 2;

/// What this driver may do with a filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Write,
    Read,
    /// Not even read it: something in it means other than what it says here.
    None,
}

/// The superblock as it lies on the disk, 1024 bytes, little-endian (Dave
/// Poirier, The Second Extended File System, "Superblock Structure").
///
/// The fields the kernel uses have the document's names. It writes the other
/// bytes back as it read them, so they are kept together under a name that
/// says what they hold.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct Ext2Superblock {
    /// Inodes in the filesystem, used and free, over all groups.
    pub s_inodes_count: u32,
    /// Blocks in the filesystem, used, free, and reserved.
    pub s_blocks_count: u32,
    /// Blocks set aside for the superuser.
    pub s_r_blocks_count: u32,
    /// Blocks no file and no table uses, the reserved ones included.
    pub s_free_blocks_count: u32,
    pub s_free_inodes_count: u32,
    /// The block that holds the superblock: 1 with 1024-byte blocks, else 0.
    pub s_first_data_block: u32,
    /// The block size is 1024 shifted left by this.
    pub s_log_block_size: u32,
    /// The size of a fragment, in the same form. Fragments were never used.
    pub fragment_size: u32,
    pub s_blocks_per_group: u32,
    pub fragments_per_group: u32,
    pub s_inodes_per_group: u32,
    /// Bytes 44 to 55: when it was last mounted and written, how often it was
    /// mounted since its last check, and after how many mounts to check it.
    pub mount_history: [u8; 12],
    /// `EXT2_SUPER_MAGIC`.
    pub s_magic: u16,
    /// Bit 0 set after a clean unmount, bit 1 (`EXT2_ERROR_FS`) after errors.
    pub s_state: u16,
    /// Bytes 60 to 75: what to do about an error, the minor revision, when it
    /// was last checked and how often to, and the system that made it.
    pub check_policy: [u8; 16],
    /// 0 for the first format, whose inode size and first free inode are
    /// fixed, and 1 for the one with the two fields below.
    pub s_rev_level: u32,
    /// Bytes 80 to 83: the user and the group the reserved blocks are for.
    pub reserved_blocks_owner: [u16; 2],
    /// The first inode a file may have. Those before it are for the system.
    pub s_first_ino: u32,
    /// Bytes from one inode to the next in the tables.
    pub s_inode_size: u16,
    /// Bytes 90 to 95: which group this copy is in, and the features that a
    /// driver which does not know them may ignore. An index in a directory is
    /// one (`drop_index`).
    pub ignorable: [u8; 6],
    /// Features without which the filesystem cannot be read.
    pub s_feature_incompat: u32,
    /// Features without which it can be read, but not written.
    pub s_feature_ro_compat: u32,
    /// Bytes 104 to 1023: the identifier and the label, and what later
    /// features put here.
    pub identity: [u8; 920],
}

const _: () = assert!(mem::size_of::<Ext2Superblock>() == 1024);

impl Ext2Superblock {
    /// Read superblock from block device (always at offset 1024)
    ///
    /// # Arguments
    /// * `device` - The block device to read from
    ///
    /// # Returns
    /// * `Ok(Ext2Superblock)` - Successfully read and parsed superblock
    /// * `Err(BlockError)` - I/O error or invalid superblock
    pub fn read_from<B: BlockDevice + ?Sized>(device: &B) -> Result<Self, BlockError> {
        // The superblock is always at byte offset 1024, which may span multiple
        // device blocks depending on the device's native block size
        let device_block_size = device.block_size();

        // Calculate which device blocks we need to read
        let start_block = SUPERBLOCK_OFFSET / device_block_size;
        let offset_in_block = SUPERBLOCK_OFFSET % device_block_size;

        // We need to read enough blocks to get 1024 bytes of superblock data
        let superblock_size = mem::size_of::<Ext2Superblock>();
        let bytes_needed = offset_in_block + superblock_size;
        let blocks_needed = (bytes_needed + device_block_size - 1) / device_block_size;

        // Read the necessary blocks into a buffer
        let mut buffer = [0u8; 4096]; // Large enough for typical cases
        for i in 0..blocks_needed {
            let blk = (start_block + i) as u64;
            device.read_block(
                blk,
                &mut buffer[i * device_block_size..(i + 1) * device_block_size],
            )?;
        }

        // Extract superblock from the buffer
        let sb_bytes = &buffer[offset_in_block..offset_in_block + superblock_size];

        // SAFETY: We're reading from a properly aligned buffer into a packed struct
        // The buffer is guaranteed to be large enough by the calculation above
        let superblock: Ext2Superblock =
            unsafe { core::ptr::read_unaligned(sb_bytes.as_ptr() as *const Ext2Superblock) };

        if !superblock.is_valid() {
            return Err(BlockError::IoError);
        }

        Ok(superblock)
    }

    /// Whether this is an ext2 superblock whose sizes the driver can work
    /// with. The rest of the driver divides by them and indexes with them
    /// unchecked, so each mount asks this first:
    /// - blocks of 1, 2, or 4 KiB;
    /// - in a group, no more blocks and inodes than its two bitmaps, a block
    ///   each, have bits, and not none;
    /// - inodes of at least 128 bytes that do not cross a block's end;
    /// - the superblock in block 0, or 1 with blocks of 1 KiB, and blocks
    ///   behind it.
    pub fn is_valid(&self) -> bool {
        self.s_magic == EXT2_SUPER_MAGIC && self.s_log_block_size <= 2 && {
            let first = u32::from(self.s_log_block_size == 0);
            self.s_first_data_block == first && self.s_blocks_count > first
        } && {
            let bitmap = 1..=8 * self.block_size() as u32;
            bitmap.contains(&{ self.s_blocks_per_group })
                && bitmap.contains(&{ self.s_inodes_per_group })
                && (128..=self.block_size()).contains(&self.inode_size())
                && self.inode_size().is_power_of_two()
        }
    }

    /// What the features of the filesystem let this driver do. ext4 marks
    /// with them everything that ext2 does not have. Most of it is for reading
    /// alone (`ext4`), and compressed, encrypted, or case-folded files, and a
    /// device that is another's journal, are not for us at all.
    pub fn access(&self) -> Access {
        // The first format has no feature bits, and no file types.
        let (needed, written) = match self.s_rev_level {
            0 => (0, 0),
            _ => (self.s_feature_incompat, self.s_feature_ro_compat),
        };
        if needed & !(FEATURE_FILETYPE | READABLE) != 0 || !self.is_reachable() {
            Access::None
        } else if needed != FEATURE_FILETYPE || written & !WRITABLE_FEATURES != 0 {
            // Every record this driver writes has a file type.
            Access::Read
        } else {
            Access::Write
        }
    }

    /// Calculate block size in bytes
    ///
    /// ext2 block size is computed as: 1024 << s_log_block_size
    /// Valid values: 1024, 2048, 4096 (s_log_block_size = 0, 1, 2)
    ///
    /// # Returns
    /// Block size in bytes
    pub fn block_size(&self) -> usize {
        1024 << self.s_log_block_size
    }

    /// Calculate number of block groups
    ///
    /// The number of block groups is determined by dividing the number of
    /// blocks from the first data block on by the blocks per group (rounding
    /// up).
    ///
    /// # Returns
    /// Number of block groups in the filesystem
    pub fn block_group_count(&self) -> u32 {
        { self.s_blocks_count }.saturating_sub(self.s_first_data_block).div_ceil(self.s_blocks_per_group)
    }

    /// Calculate inode size (128 for rev 0, s_inode_size for rev 1+)
    ///
    /// # Returns
    /// Inode size in bytes
    pub fn inode_size(&self) -> usize {
        if self.s_rev_level == 0 {
            128 // Default for original ext2
        } else {
            self.s_inode_size as usize
        }
    }

    /// Create superblock from a byte slice
    ///
    /// This method is useful for testing and for parsing superblock data
    /// that has already been read into memory.
    ///
    /// # Arguments
    /// * `bytes` - A slice containing at least 1024 bytes of superblock data
    ///
    /// # Returns
    /// * `Some(Ext2Superblock)` - Successfully parsed superblock
    /// * `None` - Slice too small
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let superblock_size = mem::size_of::<Ext2Superblock>();
        if bytes.len() < superblock_size {
            return None;
        }

        // SAFETY: We've verified the slice is large enough.
        // The struct is packed so alignment is not a concern.
        let superblock: Ext2Superblock =
            unsafe { core::ptr::read_unaligned(bytes.as_ptr() as *const Ext2Superblock) };

        Some(superblock)
    }

    /// Write superblock to block device (at byte offset 1024)
    ///
    /// # Arguments
    /// * `device` - The block device to write to
    ///
    /// # Returns
    /// * `Ok(())` - Successfully wrote superblock
    /// * `Err(BlockError)` - I/O error during write
    pub fn write_to<B: BlockDevice + ?Sized>(&self, device: &B) -> Result<(), BlockError> {
        let device_block_size = device.block_size();
        let superblock_size = mem::size_of::<Ext2Superblock>();

        // Calculate which device blocks contain the superblock
        let start_block = SUPERBLOCK_OFFSET / device_block_size;
        let offset_in_block = SUPERBLOCK_OFFSET % device_block_size;

        // We need to read-modify-write the blocks containing the superblock
        let bytes_needed = offset_in_block + superblock_size;
        let blocks_needed = (bytes_needed + device_block_size - 1) / device_block_size;

        // Read existing blocks first
        let mut buffer = [0u8; 4096];
        for i in 0..blocks_needed {
            device.read_block_for_update(
                (start_block + i) as u64,
                &mut buffer[i * device_block_size..(i + 1) * device_block_size],
            )?;
        }

        // Copy superblock into the buffer
        // Safety: We're writing the packed superblock structure as raw bytes
        let sb_bytes = unsafe {
            core::slice::from_raw_parts(self as *const Ext2Superblock as *const u8, superblock_size)
        };
        buffer[offset_in_block..offset_in_block + superblock_size].copy_from_slice(sb_bytes);

        // Write the blocks back
        for i in 0..blocks_needed {
            device.write_as(
                crate::block::write_behind::Role::Counts,
                (start_block + i) as u64,
                1,
                &buffer[i * device_block_size..(i + 1) * device_block_size],
            )?;
        }

        Ok(())
    }

    /// Decrement the free inode count
    ///
    /// Call this after allocating an inode and before writing the superblock.
    pub fn decrement_free_inodes(&mut self) {
        let current =
            unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.s_free_inodes_count)) };
        if current > 0 {
            unsafe {
                core::ptr::write_unaligned(
                    core::ptr::addr_of_mut!(self.s_free_inodes_count),
                    current - 1,
                );
            }
        }
    }

    /// Decrement free block count
    ///
    /// Call this after allocating a block and before writing the superblock.
    pub fn decrement_free_blocks(&mut self) {
        let current =
            unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.s_free_blocks_count)) };
        if current > 0 {
            unsafe {
                core::ptr::write_unaligned(
                    core::ptr::addr_of_mut!(self.s_free_blocks_count),
                    current - 1,
                );
            }
        }
    }

    /// Increment the free inode count
    ///
    /// Call this after freeing an inode and before writing the superblock.
    pub fn increment_free_inodes(&mut self) {
        let current =
            unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.s_free_inodes_count)) };
        unsafe {
            core::ptr::write_unaligned(
                core::ptr::addr_of_mut!(self.s_free_inodes_count),
                current.saturating_add(1),
            );
        }
    }

    /// Increment free block count by a specified amount
    ///
    /// Call this after freeing blocks and before writing the superblock.
    pub fn increment_free_blocks(&mut self, count: u32) {
        let current =
            unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(self.s_free_blocks_count)) };
        unsafe {
            core::ptr::write_unaligned(
                core::ptr::addr_of_mut!(self.s_free_blocks_count),
                current.saturating_add(count),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Create a mock ext2 superblock with typical values
    fn create_mock_superblock_bytes() -> [u8; 1024] {
        let mut bytes = [0u8; 1024];

        // s_inodes_count (offset 0): 1024 inodes
        bytes[0..4].copy_from_slice(&1024u32.to_le_bytes());
        // s_blocks_count (offset 4): 8192 blocks
        bytes[4..8].copy_from_slice(&8192u32.to_le_bytes());
        // s_r_blocks_count (offset 8): 409 reserved blocks (~5%)
        bytes[8..12].copy_from_slice(&409u32.to_le_bytes());
        // s_free_blocks_count (offset 12): 7000 free blocks
        bytes[12..16].copy_from_slice(&7000u32.to_le_bytes());
        // s_free_inodes_count (offset 16): 1000 free inodes
        bytes[16..20].copy_from_slice(&1000u32.to_le_bytes());
        // s_first_data_block (offset 20): 0 for 4KB blocks
        bytes[20..24].copy_from_slice(&0u32.to_le_bytes());
        // s_log_block_size (offset 24): 2 means 4096 byte blocks (1024 << 2)
        bytes[24..28].copy_from_slice(&2u32.to_le_bytes());
        // s_log_frag_size (offset 28): 2
        bytes[28..32].copy_from_slice(&2u32.to_le_bytes());
        // s_blocks_per_group (offset 32): 8192 blocks per group
        bytes[32..36].copy_from_slice(&8192u32.to_le_bytes());
        // s_frags_per_group (offset 36): 8192
        bytes[36..40].copy_from_slice(&8192u32.to_le_bytes());
        // s_inodes_per_group (offset 40): 1024
        bytes[40..44].copy_from_slice(&1024u32.to_le_bytes());
        // s_mtime (offset 44): mount time
        bytes[44..48].copy_from_slice(&0u32.to_le_bytes());
        // s_wtime (offset 48): write time
        bytes[48..52].copy_from_slice(&0u32.to_le_bytes());
        // s_mnt_count (offset 52): mount count
        bytes[52..54].copy_from_slice(&1u16.to_le_bytes());
        // s_max_mnt_count (offset 54): max mount count
        bytes[54..56].copy_from_slice(&20u16.to_le_bytes());
        // s_magic (offset 56): ext2 magic number 0xEF53
        bytes[56..58].copy_from_slice(&EXT2_SUPER_MAGIC.to_le_bytes());
        // s_state (offset 58): clean state
        bytes[58..60].copy_from_slice(&1u16.to_le_bytes());
        // s_errors (offset 60): continue on errors
        bytes[60..62].copy_from_slice(&1u16.to_le_bytes());
        // s_minor_rev_level (offset 62): 0
        bytes[62..64].copy_from_slice(&0u16.to_le_bytes());
        // s_lastcheck (offset 64): last check time
        bytes[64..68].copy_from_slice(&0u32.to_le_bytes());
        // s_checkinterval (offset 68): check interval
        bytes[68..72].copy_from_slice(&0u32.to_le_bytes());
        // s_creator_os (offset 72): Linux
        bytes[72..76].copy_from_slice(&0u32.to_le_bytes());
        // s_rev_level (offset 76): revision 1
        bytes[76..80].copy_from_slice(&1u32.to_le_bytes());
        // s_def_resuid (offset 80): default reserved UID
        bytes[80..82].copy_from_slice(&0u16.to_le_bytes());
        // s_def_resgid (offset 82): default reserved GID
        bytes[82..84].copy_from_slice(&0u16.to_le_bytes());
        // s_first_ino (offset 84): first non-reserved inode (11 for ext2)
        bytes[84..88].copy_from_slice(&11u32.to_le_bytes());
        // s_inode_size (offset 88): 256 bytes per inode
        bytes[88..90].copy_from_slice(&256u16.to_le_bytes());

        bytes
    }

    #[test]
    fn test_superblock_magic_validation() {
        let bytes = create_mock_superblock_bytes();
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");

        assert!(
            sb.is_valid(),
            "Superblock should be valid with correct magic 0xEF53"
        );
        let s_magic = sb.s_magic;
        assert_eq!(s_magic, 0xEF53, "Magic number should be 0xEF53");
    }

    #[test]
    fn test_superblock_block_size() {
        let mut bytes = create_mock_superblock_bytes();

        // Test with s_log_block_size = 2 (4096 bytes)
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(
            sb.block_size(),
            4096,
            "Block size should be 4096 when log=2"
        );

        // Test with s_log_block_size = 0 (1024 bytes)
        bytes[24..28].copy_from_slice(&0u32.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(
            sb.block_size(),
            1024,
            "Block size should be 1024 when log=0"
        );

        // Test with s_log_block_size = 1 (2048 bytes)
        bytes[24..28].copy_from_slice(&1u32.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(
            sb.block_size(),
            2048,
            "Block size should be 2048 when log=1"
        );
    }

    #[test]
    fn test_superblock_block_group_count() {
        let mut bytes = create_mock_superblock_bytes();

        // With 8192 blocks and 8192 blocks_per_group, should be 1 group
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(sb.block_group_count(), 1, "Should have 1 block group");

        // With 16384 blocks and 8192 blocks_per_group, should be 2 groups
        bytes[4..8].copy_from_slice(&16384u32.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(sb.block_group_count(), 2, "Should have 2 block groups");

        // With 10000 blocks and 8192 blocks_per_group, should be 2 groups (rounds up)
        bytes[4..8].copy_from_slice(&10000u32.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(
            sb.block_group_count(),
            2,
            "Should have 2 block groups (10000/8192 rounds up)"
        );

        // With 1 block and 8192 blocks_per_group, should be 1 group
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(
            sb.block_group_count(),
            1,
            "Should have 1 block group for minimal filesystem"
        );
    }

    #[test]
    fn test_invalid_magic() {
        let mut bytes = create_mock_superblock_bytes();

        // Set wrong magic number
        bytes[56..58].copy_from_slice(&0x0000u16.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert!(
            !sb.is_valid(),
            "Superblock should be invalid with wrong magic 0x0000"
        );

        // Another wrong magic
        bytes[56..58].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert!(
            !sb.is_valid(),
            "Superblock should be invalid with wrong magic 0xFFFF"
        );

        // Almost correct magic (swapped bytes)
        bytes[56..58].copy_from_slice(&0x53EFu16.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert!(
            !sb.is_valid(),
            "Superblock should be invalid with swapped magic bytes"
        );
    }

    #[test]
    fn test_from_bytes_too_small() {
        let small_buffer = [0u8; 100];
        assert!(
            Ext2Superblock::from_bytes(&small_buffer).is_none(),
            "from_bytes should return None for buffer smaller than superblock size"
        );
    }

    #[test]
    fn test_inode_size() {
        let mut bytes = create_mock_superblock_bytes();

        // Rev 1 with s_inode_size = 256
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(sb.inode_size(), 256, "Inode size should be 256 for rev 1");

        // Rev 0 should always return 128 regardless of s_inode_size field
        bytes[76..80].copy_from_slice(&0u32.to_le_bytes()); // s_rev_level = 0
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");
        assert_eq!(sb.inode_size(), 128, "Inode size should be 128 for rev 0");
    }

    #[test]
    fn test_superblock_field_values() {
        let bytes = create_mock_superblock_bytes();
        let sb = Ext2Superblock::from_bytes(&bytes).expect("Failed to parse superblock");

        let s_inodes_count = sb.s_inodes_count;

        assert_eq!(s_inodes_count, 1024, "Inodes count should be 1024");
        let s_blocks_count = sb.s_blocks_count;
        assert_eq!(s_blocks_count, 8192, "Blocks count should be 8192");
        let s_blocks_per_group = sb.s_blocks_per_group;
        assert_eq!(
            s_blocks_per_group, 8192,
            "Blocks per group should be 8192"
        );
        let s_inodes_per_group = sb.s_inodes_per_group;
        assert_eq!(
            s_inodes_per_group, 1024,
            "Inodes per group should be 1024"
        );
        let s_first_ino = sb.s_first_ino;
        assert_eq!(s_first_ino, 11, "First non-reserved inode should be 11");
    }
}
