//! A new volume with nothing in it but its root folder: where breenfs-mkfs (this folder) and
//! mkfs.breenfs (userspace/commands/mkfs-breenfs) both begin.
use crate::block::BlockDevice;
use crate::commit::{self, Committer, DeviceStore};
use crate::format::{JournalFields, Superblock, Time, BLOCK_SIZE};
use crate::journal_apply;
use crate::ops::{Error, Files};

/// How many blocks a volume can have.
pub const BLOCKS: core::ops::RangeInclusive<u64> = 16384..=1 << 48;
/// Blocks at either end of a device where another filesystem, a RAID, or a partition table can
/// have what it is known by: 1 MiB.
const KNOWN_BY: u64 = 256;

pub struct Volume<'a> {
    pub blocks: u64,
    pub uuid: [u8; 16],
    pub hash_key: [u8; 16],
    pub label: [u8; 64],
    pub time: Time,
    pub writer: &'a [u8],
    pub journal: bool,
    /// The device may hold anything, and does not read as zeros.
    pub used: bool,
}

/// An open volume, which `ImageRuns::commit` closes.
pub struct Open<'a> {
    pub files: Files<'a, DeviceStore<'a>>,
    pub committer: Committer,
    pub journal: Option<JournalFields>,
}

impl Volume<'_> {
    /// Remove what says that the device holds something else, before `begin`. Then a format that
    /// stops halfway leaves nothing, and not an old filesystem with other blocks in it.
    /// breenfs-mkfs keeps the first blocks of an image, which can have a boot record.
    pub fn clear(&self, device: &dyn BlockDevice) -> Result<(), Error> {
        let zeros = [0; BLOCK_SIZE];
        for block in (0..KNOWN_BY).chain(self.blocks - KNOWN_BY..self.blocks) {
            commit::write_run(device, block, &zeros)?;
        }
        device.flush().map_err(|_| Error::EIO)
    }

    pub fn begin<'a>(&self, device: &'a dyn BlockDevice) -> Result<Open<'a>, Error> {
        let mut writer = [0; 32];
        writer[..self.writer.len()].copy_from_slice(self.writer);
        let sb = Superblock {
            fs_uuid: self.uuid,
            generation: 1,
            slot: 1,
            total_blocks: self.blocks,
            global_reserve: (self.blocks / 200).clamp(4096, 262144),
            next_root_id: 2,
            dirhash_key: self.hash_key,
            commit_time: self.time,
            mkfs_time: self.time,
            label: self.label,
            writer,
            ..Superblock::default()
        };
        let mut files = Files::format(DeviceStore(device), &sb)?;
        let mut committer = Committer::format(sb);
        let mut journal = None;
        if self.journal {
            let fields = files.allocate_initial_journal()?;
            if self.used {
                journal_apply::initialize_region(device, fields)?;
            }
            committer.set_journal(fields);
            journal = Some(fields);
        }
        Ok(Open { files, committer, journal })
    }
}
