//! Where a FAT filesystem has its parts, from its first sector: the Microsoft
//! FAT Specification of August 30, 2005, sections 3 and 5.
//!
//! The sector is a stranger's. Every number in it is checked here, so that each
//! place this names is inside the device, and every cluster has a table entry.

use super::disk::Disk;
use crate::fs::errno::Errno;
use crate::syscall::errno::EINVAL;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Fat12,
    Fat16,
    Fat32,
}

/// Places and lengths are in bytes, from the start of the device.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub width: Width,
    /// The bytes of a cluster.
    pub cluster: u32,
    /// The clusters are 2 to `clusters + 1`.
    pub clusters: u32,
    /// The table that is read, and the bytes of each table.
    table: u64,
    table_length: u64,
    tables: u64,
    /// Changes go into every table.
    mirrored: bool,
    /// The root directory of FAT12 and FAT16, and how many entries it has room
    /// for; that of FAT32 starts at `root_cluster`.
    pub root: u64,
    pub root_entries: u32,
    pub root_cluster: u32,
    /// Cluster 2.
    data: u64,
    /// The FSInfo sector of FAT32.
    pub info: Option<u64>,
    /// The byte whose lowest bit says that the filesystem is in use, or was
    /// when the machine stopped.
    pub state: u64,
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]]).into()
}

pub fn long(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

impl Shape {
    pub fn read(disk: &Disk) -> Result<Self, Errno> {
        let mut boot = [0; 512];
        if disk.size() < boot.len() as u64 {
            return Err(Errno(EINVAL));
        }
        disk.read(0, &mut boot)?;
        Self::parse(&boot, disk.size()).map_err(|why| {
            log::warn!("vfat: not mounted: {}", why);
            Errno(EINVAL)
        })
    }

    pub fn parse(boot: &[u8; 512], size: u64) -> Result<Self, &'static str> {
        let sector = word(boot, 11) as u64;
        let per_cluster = boot[13];
        let reserved = word(boot, 14) as u64;
        let tables = boot[16] as u64;
        let root_entries = word(boot, 17);
        if !matches!(sector, 512 | 1024 | 2048 | 4096) || !per_cluster.is_power_of_two() || reserved == 0 || tables == 0 {
            return Err("the first sector does not describe a FAT filesystem");
        }
        if boot[21] != 0xf0 && boot[21] < 0xf8 {
            return Err("the first sector has an unknown media type");
        }
        // Of the two forms of the sector, the one without a 16-bit table length
        // is FAT32's, also with fewer clusters than the specification asks for,
        // as the small partitions of EFI have.
        let short = word(boot, 22);
        let wide = short == 0;
        let table_sectors = if wide { long(boot, 36) } else { short } as u64;
        let total = match word(boot, 19) {
            0 => long(boot, 32),
            total => total,
        } as u64;
        if table_sectors == 0 || wide != (root_entries == 0) {
            return Err("the first sector has no table length that fits its root directory");
        }
        if wide && word(boot, 42) != 0 {
            return Err("this version of FAT32 is unknown");
        }
        if total * sector > size {
            return Err("the device is smaller than the filesystem on it");
        }
        let root_sectors = (root_entries as u64 * 32).div_ceil(sector);
        let root = reserved + tables * table_sectors;
        let data = root + root_sectors;
        let room = total.checked_sub(data).ok_or("the tables take more than the filesystem")? / per_cluster as u64;
        let width = match room {
            0 => return Err("the filesystem has no cluster"),
            _ if wide => Width::Fat32,
            1..4085 => Width::Fat12,
            4085..65525 => Width::Fat16,
            _ => return Err("the filesystem has too many clusters for its kind"),
        };
        // A table shorter than the clusters need leaves the last ones unused.
        let entries = table_sectors * sector * 8
            / match width {
                Width::Fat12 => 12,
                Width::Fat16 => 16,
                Width::Fat32 => 32,
            };
        let clusters = room.min(entries.saturating_sub(2)).min(0x0fff_fff5) as u32;
        if clusters == 0 {
            return Err("the filesystem has no cluster");
        }
        let flags = if wide { word(boot, 40) as u64 } else { 0 };
        let mirrored = flags & 0x80 == 0;
        let active = if mirrored { 0 } else { flags & 15 };
        if active >= tables {
            return Err("the table in use is not there");
        }
        let root_cluster = if wide { long(boot, 44) } else { 0 };
        if wide && !(2..clusters + 2).contains(&root_cluster) {
            return Err("the root directory is not there");
        }
        let info = word(boot, 48) as u64;
        let table_length = table_sectors * sector;
        Ok(Self {
            width,
            cluster: per_cluster as u32 * sector as u32,
            clusters,
            table: reserved * sector + active * table_length,
            table_length,
            tables,
            mirrored,
            root: root * sector,
            root_entries,
            root_cluster,
            data: data * sector,
            info: (wide && info != 0 && info < reserved).then_some(info * sector),
            state: if wide { 65 } else { 37 },
        })
    }

    pub fn is_cluster(&self, number: u32) -> bool {
        (2..self.clusters + 2).contains(&number)
    }

    /// The first byte of a cluster that `is_cluster` knows.
    pub fn place(&self, cluster: u32) -> u64 {
        self.data + (cluster - 2) as u64 * self.cluster as u64
    }

    /// Where entry `number` of the table starts.
    pub fn entry(&self, number: u32) -> u64 {
        self.table
            + match self.width {
                Width::Fat12 => number as u64 + number as u64 / 2,
                Width::Fat16 => number as u64 * 2,
                Width::Fat32 => number as u64 * 4,
            }
    }

    /// Whether entry `number` lies in two sectors, of which a power cut can
    /// leave one: only those of FAT12, with a byte and a half, can.
    pub fn spans(&self, number: u32) -> bool {
        self.width == Width::Fat12 && self.entry(number) % 512 == 511
    }

    /// For a cluster whose entry lies in two sectors: the end of a chain that
    /// has the same bits as `next` in the first one, if there is such an end. It
    /// can become any other end by a write of the first sector, and `next` by one
    /// of the second.
    pub fn between(&self, last: u32, next: u32) -> Option<u32> {
        let value = next | if last & 1 != 0 { 0xff0 } else { 0xf00 };
        (self.spans(last) && value >= 0xff8).then_some(value)
    }

    /// Whether `next` can come behind `last` in a chain, or be cut off.
    pub fn joins(&self, last: u32, next: u32) -> bool {
        !self.spans(last) || self.between(last, next).is_some()
    }

    pub fn in_table(&self, at: u64) -> bool {
        (self.table..self.table + self.table_length).contains(&at)
    }

    /// How far behind the table that is read the others are.
    pub fn copies(&self) -> impl Iterator<Item = u64> {
        let (length, count) = (self.table_length, if self.mirrored { self.tables } else { 1 });
        (1..count).map(move |copy| copy * length)
    }
}
