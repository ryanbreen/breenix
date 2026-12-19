//! The disks and their partitions as root-owned block nodes: `/dev/disk<N>` and
//! `/dev/disk<N>p<M>`. `disk_file` is an open one.

use super::entries::NodeName;
use super::DeviceType;
use crate::fs::attrs::InodeAttrs;

// Separate from the character devices and the shm/mqueue directory inodes.
pub(super) const DISK_INODES: u64 = 0x2000;
pub(super) const PARTITION_INODES: u64 = 0x2_0000;

/// The major numbers, from the kernel's published device list (devices.txt):
/// 8 is SCSI disks, and 259, "Block Extended Major", holds partitions whose
/// numbers do not fit beside their disk's.
const DISK_MAJOR: u32 = 8;
const PARTITION_MAJOR: u32 = 259;

/// A disk, or partition `part` (from 1) of it. `part` 0 is the whole disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    pub disk: u8,
    pub part: u8,
}

impl Node {
    pub fn of(device: DeviceType) -> Option<Self> {
        match device {
            DeviceType::Disk(disk) => Some(Self { disk, part: 0 }),
            DeviceType::Partition(disk, part) => Some(Self { disk, part }),
            _ => None,
        }
    }

    pub fn device_type(self) -> DeviceType {
        match self.part {
            0 => DeviceType::Disk(self.disk),
            part => DeviceType::Partition(self.disk, part),
        }
    }

    pub fn name(self) -> NodeName {
        match self.part {
            0 => NodeName::disk(self.disk),
            part => NodeName::partition(self.disk, part),
        }
    }

    /// The node a name gives, when the name is exactly that node's.
    pub fn named(name: &str) -> Option<Self> {
        let numbers = name.strip_prefix("disk")?;
        let (disk, part) = match numbers.split_once('p') {
            Some((disk, part)) => (disk.parse().ok()?, part.parse().ok()?),
            None => (numbers.parse().ok()?, 0),
        };
        let node = Self { disk, part };
        (node.name() == name).then_some(node)
    }

    pub fn numbers(self) -> (u32, u32) {
        match self.part {
            0 => (DISK_MAJOR, u32::from(self.disk)),
            part => (PARTITION_MAJOR, u32::from(self.disk) << 8 | u32::from(part)),
        }
    }

    pub fn numbered(rdev_number: u64) -> Option<Self> {
        let minor = (rdev_number & 0xff) | (rdev_number >> 12 & 0xf_ff00);
        let node = match (rdev_number >> 8 & 0xfff) as u32 {
            DISK_MAJOR => Self { disk: u8::try_from(minor).ok()?, part: 0 },
            PARTITION_MAJOR => Self { disk: u8::try_from(minor >> 8).ok()?, part: minor as u8 },
            _ => return None,
        };
        let (major, minor) = node.numbers();
        (rdev(major, minor) == rdev_number).then_some(node)
    }
}

/// The device number stat(2) reports. The minor's low 8 bits and the rest of it
/// sit either side of the major, as proc_pid_stat(5) gives for tty_nr.
pub fn rdev(major: u32, minor: u32) -> u64 {
    u64::from(major) << 8 | u64::from(minor & 0xff) | u64::from(minor & !0xff) << 12
}

pub fn attrs() -> InodeAttrs {
    InodeAttrs::new(0o060600, 0, 0)
}

// The numbers and names above are also compiled directly by the host check.
#[cfg(not(test))]
mod hardware {
    use super::{Node, DISK_INODES, PARTITION_INODES};
    use crate::block::{claims::{self, Claim, Extent, Refused}, partition::Partition, read_only, stats, table, BlockDevice};
    use crate::fs::devfs::DeviceNode;
    use crate::sync::SpinLock;
    use crate::syscall::errno::{EBUSY, EIO, ENOMEM, ENXIO};
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    #[cfg(target_arch = "x86_64")]
    fn devices() -> Vec<Box<dyn BlockDevice>> {
        crate::block::devices()
    }

    #[cfg(target_arch = "aarch64")]
    fn devices() -> Vec<Box<dyn BlockDevice>> {
        let mut devices: Vec<Box<dyn BlockDevice>> = Vec::new();
        for index in 0..crate::drivers::virtio::block_mmio::MAX_BLOCK_DEVICES {
            if let Some(device) = crate::block::virtio::VirtioBlockWrapper::new(index) {
                devices.push(Box::new(device));
            }
        }
        for index in 0..crate::drivers::ahci::sata_device_count() {
            if let Some(device) = crate::drivers::ahci::get_block_device_by_index(index) {
                devices.push(Box::new(device));
            }
        }
        devices
    }

    /// The nodes BLKROSET made read-only, by extent.
    static READ_ONLY: SpinLock<Vec<Extent>> = SpinLock::new(Vec::new());

    /// BLKROSET on a disk covers its partitions too.
    fn set_read_only(extent: Extent) -> bool {
        READ_ONLY.lock().iter().any(|set| {
            *set == extent || (set.first == 0 && set.overlaps(&extent))
        })
    }

    /// BLKROSET. An open node and a mount keep the device they have, so they
    /// are not affected (blockdev(8), --setro).
    pub fn mark_read_only(extent: Extent, read_only: bool) -> Result<(), u64> {
        let mut set = READ_ONLY.lock();
        let at = set.iter().position(|set| *set == extent);
        match (at, read_only) {
            (None, true) => {
                set.try_reserve(1).map_err(|_| ENOMEM as u64)?;
                set.push(extent);
            }
            (Some(at), false) => {
                set.swap_remove(at);
            }
            _ => {}
        }
        Ok(())
    }

    /// A partition slice stands in for a disk in the R240's fixture boots. It
    /// has no table of its own.
    fn is_whole(device: &dyn BlockDevice) -> bool {
        device.extent().disk == device.identity()
    }

    fn partitions(disk: &dyn BlockDevice) -> Result<alloc::sync::Arc<Vec<table::Entry>>, table::Error> {
        if is_whole(disk) { table::known(disk) } else { Ok(Default::default()) }
    }

    fn cut(disk: Box<dyn BlockDevice>, entry: &table::Entry) -> Option<Box<dyn BlockDevice>> {
        let partition = Partition::new(disk, entry.first, entry.sectors).ok()?;
        Some(Box::try_new(partition).ok()?)
    }

    /// The disk or partition a node names, claimed for mount(2) or for an open
    /// for writing.
    pub fn claimed(node: Node, take: fn(Extent) -> Result<Claim, Refused>) -> Result<(Box<dyn BlockDevice>, Claim), u64> {
        match claims::find_claimed(|| device(node), take) {
            Ok(found) => found.ok_or(ENXIO as u64),
            Err(Refused::Busy) => Err(EBUSY as u64),
            Err(Refused::NoMemory) => Err(ENOMEM as u64),
        }
    }

    /// The disk or partition a node names.
    pub fn device(node: Node) -> Option<Box<dyn BlockDevice>> {
        let disk = devices().into_iter().nth(usize::from(node.disk))?;
        let device = if node.part == 0 {
            disk
        } else {
            let table = partitions(disk.as_ref()).ok()?;
            cut(disk, table.iter().find(|entry| entry.number == node.part)?)?
        };
        if set_read_only(device.extent()) {
            return read_only::try_device(device).ok();
        }
        Some(device)
    }

    /// Whether the disk under `extent` carries the persistent install. That
    /// holds the whole disk: a write to the install's table, its loader, or a
    /// neighbouring partition can lose the install too.
    pub fn holds_install(extent: Extent) -> Result<bool, table::Error> {
        match devices().iter().find(|disk| disk.identity() == extent.disk) {
            Some(disk) => table::holds_install(disk.as_ref()),
            None => Err(table::Error::Unreadable),
        }
    }

    fn node(node: Node) -> DeviceNode {
        let (major, minor) = node.numbers();
        DeviceNode::new(node.device_type(), major, minor)
    }

    /// One disk or partition as `/proc/partitions` and `/proc/diskstats` list it.
    pub struct Listed {
        pub node: DeviceNode,
        pub bytes: u64,
        pub stats: Option<&'static stats::Stats>,
    }

    /// The disks, each followed by its partitions. Found on lookup, as devfs
    /// can initialize before the storage drivers. A disk whose table cannot be
    /// read is listed alone.
    pub fn list() -> Result<Vec<Listed>, u64> {
        let mut listed = Vec::new();
        for (index, disk) in devices().into_iter().take(256).enumerate() {
            let table = match partitions(disk.as_ref()) {
                Ok(table) => table,
                Err(table::Error::NoMemory) => return Err(ENOMEM as u64),
                Err(_) => Default::default(),
            };
            let Extent { disk: identity, first, .. } = disk.extent();
            let block = disk.block_size() as u64;
            listed.try_reserve(1 + table.len()).map_err(|_| ENOMEM as u64)?;
            let mut add = |part, first, sectors: u64| listed.push(Listed {
                node: node(Node { disk: index as u8, part }),
                bytes: sectors * block,
                stats: stats::of(identity, first),
            });
            add(0, first, disk.num_blocks());
            for entry in table.iter() {
                add(entry.number, entry.first, entry.sectors);
            }
        }
        Ok(listed)
    }

    fn find(wanted: Node) -> Option<DeviceNode> {
        device(wanted)?;
        Some(node(wanted))
    }

    pub fn lookup(path: &str) -> Option<DeviceNode> {
        find(Node::named(path)?)
    }

    pub fn lookup_by_inode(inode: u64) -> Option<DeviceNode> {
        let wanted = match inode.checked_sub(PARTITION_INODES) {
            Some(number) => Node { disk: u8::try_from(number >> 8).ok()?, part: number as u8 },
            None => Node { disk: u8::try_from(inode.checked_sub(DISK_INODES)?).ok()?, part: 0 },
        };
        find(wanted)
    }

    pub fn lookup_by_rdev(rdev: u64) -> Option<DeviceNode> {
        find(Node::numbered(rdev)?)
    }

    /// BLKRRPART on the whole disk `disk`.
    pub fn read_table_again(disk: &dyn BlockDevice) -> Result<(), u64> {
        table::read_again(disk).map_err(table_errno)
    }

    pub fn table_errno(error: table::Error) -> u64 {
        match error {
            table::Error::NoMemory => ENOMEM as u64,
            table::Error::Unreadable => EIO as u64,
            table::Error::Busy => EBUSY as u64,
        }
    }
}

#[cfg(not(test))]
pub use hardware::{claimed, device, holds_install, list, lookup, lookup_by_inode, lookup_by_rdev, mark_read_only, read_table_again, table_errno};
