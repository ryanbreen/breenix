//! What ext4 lays down in another way than ext2: which of its features this driver
//! reads and writes, contents inside of an inode, and checksums (Linux kernel
//! documentation, "ext4 Data Structures and Algorithms"). Files in extents are in
//! `extents.rs`, and the journal in `journal.rs` and `block::journaled`.
//!
//! An inode that was read from an ext4 has its own number and block, in
//! two fields that ext4 does not use (`Ext2Inode::placed`), because its checksums
//! and contents need them. Its write puts back what the disk has there.

use super::{file::read_ext2_block, xattr, Access, Ext2BlockGroupDesc, Ext2Fs, Ext2Inode, Ext2Superblock, EXT2_ERROR_FS};
use crate::block::{BlockDevice, BlockError};
use crate::fs::breenfs::crc32c::Crc32c;
use alloc::vec::Vec;

/// `s_feature_incompat`: a journal has changes that the rest does not, and the
/// bitmaps and inodes of some groups lie together in the first of them.
const RECOVER: u32 = 0x4;
const FLEX_BG: u32 = 0x200;
const META_BG: u32 = 0x10;
const BIT_64: u32 = 0x80;
const EA_INODE: u32 = 0x400;
const CSUM_SEED: u32 = 0x2000;
/// "Multiple mount protection": another host can have it mounted, and only a
/// protocol that this driver does not have tells.
const GUARDED: u32 = 0x100;
/// Records of folders with the type of the file.
const FILETYPE: u32 = 0x2;
/// Files whose blocks are in a tree of extents.
const HAS_EXTENTS: u32 = 0x40;
/// All of them that this reads: besides these large directories and inline data.
const READABLE: u32 = RECOVER | META_BG | HAS_EXTENTS | BIT_64 | GUARDED | FLEX_BG | EA_INODE | CSUM_SEED | 0x4000 | 0x8000;
/// `s_feature_compat`: there is a journal, and copies of the superblock in two
/// groups alone.
const JOURNAL: u32 = 0x4;
const EXT_ATTR: u32 = 0x8;
const EXCLUDE_BITMAP: u32 = 0x100;
const SPARSE_2: u32 = 0x200;
/// `s_feature_compat` too: the journal has an area of commits in another form, and
/// orphans are listed in a file (`ORPHANS_LISTED`).
const FAST_COMMIT: u32 = 0x400;
const ORPHAN_FILE: u32 = 0x1000;
/// `s_feature_ro_compat`: copies of the superblock in some groups only, files
/// whose blocks are counted in 48 bits, descriptors of groups with flags and a
/// checksum, folders with more folders in them than their count of links can tell,
/// and room behind each inode for later fields.
const SPARSE: u32 = 0x1;
const LARGE_FILES: u32 = 0x2;
const HUGE_FILES: u32 = 0x8;
const GDT_CSUM: u32 = 0x10;
const DIR_NLINK: u32 = 0x20;
const EXTRA_ISIZE: u32 = 0x40;
const METADATA_CSUM: u32 = 0x400;
/// The file of orphans can have some.
const ORPHANS_LISTED: u32 = 0x1_0000;
/// Those of them that this writes and that ext2 does not have.
const WRITTEN: u32 = HUGE_FILES | GDT_CSUM | DIR_NLINK | EXTRA_ISIZE | METADATA_CSUM;
const WRITTEN_INCOMPATIBLE: u32 = RECOVER | META_BG | HAS_EXTENTS | BIT_64 | FLEX_BG | CSUM_SEED;

/// `i_flags`: `i_blocks` counts blocks of the filesystem, the blocks are in a
/// tree of extents, and the contents are in the inode.
const HUGE_FILE: u32 = 0x4_0000;
pub(super) const EXTENTS: u32 = 0x8_0000;
const INLINE: u32 = 0x1000_0000;

/// The most sectors that an inode can count.
const MOST_SECTORS: u64 = (1 << 48) - 1;

pub(super) fn word(bytes: &[u8], at: usize) -> u32 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]]).into()
}

pub(super) fn long(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

pub(super) fn sum(seed: u32, parts: &[&[u8]]) -> u32 {
    let mut crc = Crc32c::resume(seed);
    for part in parts {
        crc.update(part);
    }
    crc.running()
}

impl Ext2Superblock {
    /// The number at byte `at` of the superblock, past the fields of ext2.
    fn later(&self, at: usize) -> u32 {
        long(&{ self.identity }, at - 104)
    }

    fn compatible(&self) -> u32 {
        long(&{ self.ignorable }, 2)
    }

    /// What the features of the filesystem let this driver do. The documentation
    /// says of a bit that one does not know: in `s_feature_incompat`, "it should
    /// not mount"; in `s_feature_ro_compat`, "it can still mount read-only"; and in
    /// `s_feature_compat`, "it can still read/write". Some of the last are more than
    /// that for an ext4 here (`has_more_to_keep`).
    ///
    /// The first format has no such words. Compressed, encrypted, or case-folded
    /// files, and a device that is another's journal, are not for us at all.
    pub fn access(&self) -> Access {
        let (needed, written) = match self.s_rev_level {
            0 => (0, 0),
            _ => (self.s_feature_incompat, self.s_feature_ro_compat),
        };
        if needed & !(FILETYPE | READABLE) != 0 || !self.is_reachable() {
            Access::None
        } else if needed & !WRITTEN_INCOMPATIBLE != FILETYPE
            || written & !(SPARSE | LARGE_FILES | WRITTEN | if self.has_journal() { ORPHANS_LISTED } else { 0 }) != 0
            || (self.has_more_to_keep() && self.is_ext4())
        {
            // Every record this driver writes has a file type.
            Access::Read
        } else {
            Access::Write
        }
    }

    /// Whether structures on the disk are ext4's.
    #[inline]
    pub(super) fn is_ext4(&self) -> bool {
        self.s_rev_level != 0
            && ({ self.s_feature_incompat } & READABLE != 0 || { self.s_feature_ro_compat } & WRITTEN != 0)
    }

    fn written(&self, feature: u32) -> bool {
        self.s_rev_level != 0 && { self.s_feature_ro_compat } & feature != 0
    }

    /// Whether the descriptors of the groups have checksums, and nothing else has.
    pub(super) fn has_old_sums(&self) -> bool {
        self.written(GDT_CSUM) && !self.written(METADATA_CSUM)
    }

    /// Whether new files and folders have their blocks in a tree of extents.
    pub(super) fn makes_extents(&self) -> bool {
        self.s_rev_level != 0 && { self.s_feature_incompat } & HAS_EXTENTS != 0
    }

    /// Whether a file can have more than 2 TiB of blocks.
    pub(super) fn counts_many_sectors(&self) -> bool {
        self.written(HUGE_FILES)
    }

    /// Whether a folder's count of links can be 1 for any number of them.
    pub(super) fn counts_many_links(&self) -> bool {
        self.written(DIR_NLINK)
    }

    /// The bytes behind the first 128 of a new inode that are fields.
    pub(super) fn extra_size(&self) -> usize {
        if self.written(EXTRA_ISIZE) { word(&{ self.identity }, 0x15e - 104) as usize } else { 0 }
    }

    /// The start of every checksum, on a filesystem that has them.
    pub(super) fn seed(&self) -> Option<u32> {
        if self.s_rev_level == 0 || { self.s_feature_ro_compat } & METADATA_CSUM == 0 {
            return None;
        }
        Some(match { self.s_feature_incompat } & CSUM_SEED {
            0 => sum(!0, &[&{ self.identity }[..16]]),
            _ => self.later(0x270),
        })
    }

    /// Whether files can have extended attributes ("ext_attr", ext4(5)).
    pub(super) fn has_attributes(&self) -> bool {
        self.s_rev_level != 0 && self.compatible() & EXT_ATTR != 0
    }

    /// Whether an attribute can have its value in an inode of its own.
    pub(super) fn has_attribute_inodes(&self) -> bool {
        self.s_rev_level != 0 && { self.s_feature_incompat } & EA_INODE != 0
    }

    /// Whether the superblock is as it was written, as far as that can be told.
    pub(super) fn is_whole(&self) -> bool {
        if self.seed().is_none() {
            return true;
        }
        // SAFETY: the superblock is 1024 bytes of plain numbers, without gaps.
        let bytes = unsafe { &*(self as *const Self).cast::<[u8; 1024]>() };
        sum(!0, &[&bytes[..0x3fc]]) == long(bytes, 0x3fc)
    }

    /// Take a superblock that is not whole for one of which a loss of power left one
    /// sector as it was when the last step of a replay changed its marks. Its
    /// checksum holds with other marks then, and that step is to be made again.
    pub(super) fn mend(&mut self) -> bool {
        for (replays, state) in [(true, 0), (false, 0), (true, EXT2_ERROR_FS), (false, EXT2_ERROR_FS)] {
            let mut other = *self;
            other.replays(replays);
            other.s_state ^= state;
            if other.is_whole() {
                self.replays(true);
                return true;
            }
        }
        false
    }

    /// Its 1024 bytes on the disk. They are two sectors, of which a loss of power can
    /// leave one as it was, and nothing on the disk could then be read. All that a
    /// mount changes is in the first, and the checksum at the end of the second stays:
    /// `s_snapshot_id`, which no system uses, gets the bits that make it hold.
    pub(super) fn store(&self, bytes: &mut [u8]) {
        const FREE: usize = 0x184;
        const SUM: usize = 0x3fc;
        /// What to change at `FREE` for each bit of the checksum: that bit alone, as
        /// many steps back as there are bits from there to the checksum.
        const BACK: [u32; 32] = {
            let mut table = [0; 32];
            let mut bit = 0;
            while bit < 32 {
                let (mut value, mut steps) = (1u32 << bit, 8 * (SUM - FREE));
                while steps > 0 {
                    value = if value >> 31 != 0 { (value ^ 0x82f6_3b78) << 1 | 1 } else { value << 1 };
                    steps -= 1;
                }
                table[bit] = value;
                bit += 1;
            }
            table
        };
        // SAFETY: as in `is_whole`.
        bytes.copy_from_slice(unsafe { &*(self as *const Self).cast::<[u8; 1024]>() });
        if self.seed().is_some() {
            bytes[FREE..FREE + 4].fill(0);
            let change = sum(!0, &[&bytes[..SUM]]) ^ long(bytes, SUM);
            let free = (0..32).filter(|bit| change >> bit & 1 != 0).fold(0, |free, bit| free ^ BACK[bit]);
            bytes[FREE..FREE + 4].copy_from_slice(&free.to_le_bytes());
        }
    }

    /// Whether every block has a number of 32 bits.
    pub(super) fn is_reachable(&self) -> bool {
        self.s_feature_incompat & BIT_64 == 0 || self.later(0x150) == 0
    }

    pub(crate) fn needs_replay(&self) -> bool {
        self.s_rev_level != 0 && { self.s_feature_incompat } & RECOVER != 0
    }

    /// Say whether the journal has something that the rest does not have.
    pub(super) fn replays(&mut self, yes: bool) {
        self.s_feature_incompat = self.s_feature_incompat & !RECOVER | if yes { RECOVER } else { 0 };
    }

    /// Whether another host can have it mounted.
    pub(super) fn is_guarded(&self) -> bool {
        self.s_rev_level != 0 && { self.s_feature_incompat } & GUARDED != 0
    }

    /// Count what is free from the groups.
    pub(super) fn count_free(&mut self, groups: &[Ext2BlockGroupDesc]) {
        self.s_free_blocks_count = groups.iter().map(|group| u32::from(group.bg_free_blocks_count)).sum();
        self.s_free_inodes_count = groups.iter().map(|group| u32::from(group.bg_free_inodes_count)).sum();
    }

    /// The first inode that has no name, or that is longer than it was to be.
    pub(super) fn last_orphan(&self) -> u32 {
        if self.compatible() & JOURNAL != 0 { self.later(0xe8) } else { 0 }
    }

    pub(super) fn set_last_orphan(&mut self, ino: u32) {
        self.identity[0xe8 - 104..][..4].copy_from_slice(&ino.to_le_bytes());
    }

    /// Whether it has a journal on another disk, or one with fast commits, or maps of
    /// what snapshots keep, which no released system has. An ext4 with one of them is
    /// not written.
    pub(super) fn has_more_to_keep(&self) -> bool {
        self.compatible() & (FAST_COMMIT | EXCLUDE_BITMAP) != 0
            || (self.compatible() & JOURNAL != 0 && self.journal().is_none())
    }

    /// Whether changes go through a journal. An ext3 with nothing of ext4 is written
    /// as an ext2, and its journal stays empty.
    pub(crate) fn has_journal(&self) -> bool {
        self.is_ext4() && self.journal().is_some()
    }

    /// The inode of the file with orphans, if that can have some.
    pub(super) fn orphan_file(&self) -> Option<u32> {
        self.file_for_orphans().filter(|_| self.written(ORPHANS_LISTED))
    }

    /// The inode of the file that is there for orphans, though it can have none.
    pub(super) fn file_for_orphans(&self) -> Option<u32> {
        (self.compatible() & ORPHAN_FILE != 0).then(|| self.later(0x280))
    }

    /// The file with orphans has none.
    pub(super) fn empty_orphan_file(&mut self) {
        self.s_feature_ro_compat &= !ORPHANS_LISTED;
    }

    pub(super) fn has_wide_numbers(&self) -> bool {
        self.s_rev_level != 0 && { self.s_feature_incompat } & BIT_64 != 0
    }

    /// The inode with the journal, if it is on this device.
    pub(super) fn journal(&self) -> Option<u32> {
        Some(self.later(0xe0)).filter(|ino| self.compatible() & JOURNAL != 0 && *ino != 0)
    }

    /// The bytes of a group's descriptor.
    pub(super) fn descriptor_size(&self) -> Result<usize, BlockError> {
        if self.s_rev_level == 0 || { self.s_feature_incompat } & BIT_64 == 0 {
            return Ok(32);
        }
        let size = word(&{ self.identity }, 0xfe - 104) as usize;
        if size.is_power_of_two() && (64..=self.block_size()).contains(&size) { Ok(size) } else { Err(BlockError::IoError) }
    }

    /// The block with part `index` of the descriptors: behind the superblock,
    /// or, with META_BG, at the start of the groups that it describes.
    pub(super) fn descriptor_block(&self, index: u32, each: u32) -> u64 {
        let first = u64::from(self.s_first_data_block);
        if index < self.descriptors_together() {
            return first + 1 + u64::from(index);
        }
        let group = u64::from(index) * u64::from(each);
        first + group * u64::from(self.s_blocks_per_group) + u64::from(self.has_superblock(group))
    }

    /// How many blocks of descriptors lie behind the superblock.
    pub(super) fn descriptors_together(&self) -> u32 {
        if self.s_rev_level == 0 || { self.s_feature_incompat } & META_BG == 0 { u32::MAX } else { self.later(0x104) }
    }

    pub(super) fn has_superblock(&self, group: u64) -> bool {
        let power = |base: u64| {
            let mut value = base;
            while value < group {
                value *= base;
            }
            value == group
        };
        if group == 0 {
            true
        } else if self.compatible() & SPARSE_2 != 0 {
            [0x24c, 0x250].iter().any(|at| u64::from(self.later(*at)) == group)
        } else {
            self.s_feature_ro_compat & SPARSE == 0 || group == 1 || [3, 5, 7].into_iter().any(power)
        }
    }

    /// Whether descriptor `bytes` of `group` is as it was written.
    pub(super) fn is_descriptor(&self, group: u32, bytes: &[u8]) -> bool {
        self.descriptor_sum(group, bytes).is_none_or(|sum| u32::from(sum) == word(bytes, 0x1e))
    }
}

/// Whether inode `ino`, all of whose bytes are `raw`, is as it was written.
pub(super) fn is_inode(superblock: &Ext2Superblock, ino: u32, raw: &[u8]) -> bool {
    inode_sum(superblock, ino, raw).is_none_or(|(sum, is_long)| {
        sum & 0xffff == word(raw, 124) && (!is_long || sum >> 16 == word(raw, 130))
    })
}

/// Put the checksum into inode `ino`, all of whose bytes are `raw`.
pub(super) fn finish_inode(superblock: &Ext2Superblock, ino: u32, raw: &mut [u8]) {
    if let Some((sum, is_long)) = inode_sum(superblock, ino, raw) {
        raw[124..126].copy_from_slice(&(sum as u16).to_le_bytes());
        if is_long {
            raw[130..132].copy_from_slice(&((sum >> 16) as u16).to_le_bytes());
        }
    }
}

/// The checksum of an inode, and whether the inode has room for its high half.
fn inode_sum(superblock: &Ext2Superblock, ino: u32, raw: &[u8]) -> Option<(u32, bool)> {
    let seed = superblock.seed()?;
    let (base, extra) = raw.split_at(128);
    let long_sum = extra.len() >= 4 && word(extra, 0) >= 4;
    let tail: [&[u8]; 3] = match extra {
        [] => [&[], &[], &[]],
        extra if long_sum => [&extra[..2], &[0; 2], &extra[4..]],
        extra => [extra, &[], &[]],
    };
    let sum = sum(seed, &[&ino.to_le_bytes(), &base[100..104], &base[..124], &[0; 2], &base[126..], tail[0], tail[1], tail[2]]);
    Some((sum, long_sum))
}

impl Ext2Inode {
    /// Whether it is damaged: its block of attributes has a number of more than 32
    /// bits, or what is written has contents in a form that the disk has not.
    pub(super) fn is_impossible(&self, superblock: &Ext2Superblock) -> bool {
        (superblock.s_feature_incompat & BIT_64 != 0 && word(&{ self.i_osd2 }, 2) != 0)
            || (self.i_flags & if superblock.makes_extents() { INLINE } else { EXTENTS | INLINE } != 0
                && superblock.access() == Access::Write)
    }

    /// The inode with its number, and the block that it lies in.
    pub(super) fn placed(mut self, superblock: &Ext2Superblock, ino: u32, block: u64) -> Self {
        (self.i_osd1, self.i_faddr) = (ino, block as u32);
        if self.i_flags & HUGE_FILE != 0 {
            self.set_sectors(self.sectors().saturating_mul(superblock.block_size() as u64 / 512));
        }
        self
    }

    /// The sectors of 512 bytes that the inode has. ext4 counts them in 48 bits, of
    /// which the high 16 are in a field that ext2 has for fragments, and that are
    /// no more there than here.
    pub(crate) fn sectors(&self) -> u64 {
        u64::from(self.i_blocks) | u64::from(word(&{ self.i_osd2 }, 0)) << 32
    }

    fn set_sectors(&mut self, sectors: u64) {
        let sectors = sectors.min(MOST_SECTORS);
        self.i_blocks = sectors as u32;
        self.i_osd2[..2].copy_from_slice(&((sectors >> 32) as u16).to_le_bytes());
    }

    /// The inode has `count` blocks more, or less.
    pub(super) fn add_blocks(&mut self, superblock: &Ext2Superblock, count: i64) {
        self.set_sectors(self.sectors().saturating_add_signed(count * (superblock.block_size() / 512) as i64));
    }

    /// The inode has `count` blocks.
    pub(super) fn count_blocks(&mut self, superblock: &Ext2Superblock, count: u32) {
        self.set_sectors(u64::from(count) * (superblock.block_size() / 512) as u64);
    }

    /// Refuse a change of the blocks of an inode with a count of them that no disk
    /// has: it could not be written.
    pub(super) fn check_count(&self) -> Result<(), &'static str> {
        if self.sectors() == MOST_SECTORS { Err("File too large") } else { Ok(()) }
    }

    /// The inode as the disk is to have it, where it has `was`: the reverse of
    /// `placed`. An impossible count stays.
    pub(super) fn stored(mut self, superblock: &Ext2Superblock, was: &Self) -> Self {
        (self.i_osd1, self.i_faddr) = (was.i_osd1, was.i_faddr);
        if self.sectors() == MOST_SECTORS {
            self.set_sectors(was.sectors());
        } else if self.i_flags & HUGE_FILE != 0 {
            self.set_sectors(self.sectors() / (superblock.block_size() as u64 / 512));
        }
        self
    }

    pub(super) fn has_extents(&self, superblock: &Ext2Superblock) -> bool {
        self.i_flags & EXTENTS != 0 && superblock.is_ext4()
    }

    pub(super) fn is_inline(&self, superblock: &Ext2Superblock) -> bool {
        self.i_flags & INLINE != 0 && superblock.is_ext4()
    }

    /// Whether the target of this symbolic link is in `i_block`.
    pub(super) fn is_fast_link(&self, superblock: &Ext2Superblock) -> bool {
        // A block of attributes counts too.
        let attributes = if self.i_file_acl != 0 { superblock.block_size() as u64 / 512 } else { 0 };
        self.sectors() <= attributes && self.i_size <= 60 && !(superblock.is_ext4() && self.i_flags & (EXTENTS | INLINE) != 0)
    }

    /// The start of the checksums of this inode's blocks.
    pub(super) fn seed(&self, superblock: &Ext2Superblock) -> Option<u32> {
        superblock.folder_seed(self.i_osd1, self.i_generation)
    }
}

impl Ext2Fs {
    /// What the disk has of an inode that is free. On ext4 it can be one that was
    /// never written, without a checksum, and is not checked.
    pub(super) fn read_free_inode(&self, ino: u32) -> Result<Ext2Inode, &'static str> {
        if !self.superblock.is_ext4() {
            return self.read_inode(ino);
        }
        let mut inode = None;
        Ext2Inode::change_raw(self.device.as_ref(), ino, &self.superblock, &self.block_groups, |raw| {
            inode = Some(Ext2Inode::from_bytes(&raw[..128]));
            false
        })
        .map_err(super::block_group::device_error("Failed to read inode"))?;
        inode.ok_or("Failed to read inode")
    }
}

/// The contents that lie behind an inode of `raw` bytes, in the attribute
/// `system.data`.
fn behind(raw: &[u8]) -> Result<&[u8], &'static str> {
    let Some(start) = xattr::behind(raw)? else { return Ok(&[]) };
    let area = &raw[start..];
    let entry = xattr::entries(area, 0, true)?.find(|entry| entry.index == 7 && entry.name == b"data" && entry.inode == 0);
    Ok(entry.and_then(|entry| area.get(entry.start..entry.start.checked_add(entry.size)?)).unwrap_or(&[]))
}

/// What a file or a directory holds, if it holds it in its inode. A directory
/// gets the records of `.` and `..` that others have.
pub(super) fn inline<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &Ext2Inode,
    superblock: &Ext2Superblock,
) -> Result<Option<Vec<u8>>, BlockError> {
    if !inode.is_inline(superblock) {
        return Ok(None);
    }
    let size = superblock.block_size();
    let mut block = [0; 4096];
    read_ext2_block(device, inode.i_faddr, size, &mut block[..size])?;
    let index = { inode.i_osd1 }.wrapping_sub(1) % superblock.s_inodes_per_group;
    let raw = &block[index as usize * superblock.inode_size() % size..][..superblock.inode_size()];
    let (head, rest) = (&raw[40..100], behind(raw).map_err(|_| BlockError::IoError)?);
    let mut text = Vec::new();
    text.try_reserve_exact(24 + head.len() + rest.len()).map_err(|_| BlockError::OutOfMemory)?;
    if inode.is_dir() {
        for (ino, name) in [(inode.i_osd1, b"\x0c\0\x01\x02.\0\0\0"), (long(head, 0), b"\x0c\0\x02\x02..\0\0")] {
            text.extend_from_slice(&ino.to_le_bytes());
            text.extend_from_slice(name);
        }
        text.extend_from_slice(&head[4..]);
        text.extend_from_slice(rest);
    } else {
        text.extend_from_slice(head);
        text.extend_from_slice(rest);
        if inode.size() > text.len() as u64 {
            return Err(BlockError::IoError);
        }
        text.truncate(inode.size() as usize);
    }
    Ok(Some(text))
}

/// Check the blocks of a directory that end in a checksum: all but those of its
/// index, whose checksum is of another kind.
pub(super) fn check_directory(inode: &Ext2Inode, superblock: &Ext2Superblock, records: &[u8]) -> Result<(), BlockError> {
    let Some(seed) = inode.seed(superblock) else { return Ok(()) };
    let indexed = inode.i_flags & super::EXT2_INDEX_FL != 0;
    let size = superblock.block_size();
    for (number, block) in records.chunks_exact(size).enumerate() {
        if indexed && number == 0 || !super::folders::has_end(block, number == 0) {
            continue;
        }
        let (records, tail) = block.split_at(size - 12);
        if sum(seed, &[records]) != long(tail, 8) {
            return Err(BlockError::IoError);
        }
    }
    Ok(())
}
