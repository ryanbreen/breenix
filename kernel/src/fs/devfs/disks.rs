//! The disks and their partitions as root-owned block nodes: `/dev/disk<N>` and
//! `/dev/disk<N>p<M>`, and the loop devices, `/dev/loop<N>` (`block::loops`), and
//! their partitions, `/dev/loop<N>p<M>`.
//! `disk_file` is an open one.

use super::entries::NodeName;
use super::DeviceType;
use crate::fs::attrs::InodeAttrs;

// Separate from the character devices and the shm/mqueue directory inodes.
pub(super) const DISK_INODES: u64 = 0x2000;
pub(super) const LOOP_INODES: u64 = 0x3000;
pub(super) const PARTITION_INODES: u64 = 0x2_0000;
pub(super) const LOOP_PARTITION_INODES: u64 = 0x3_0000;

/// The major numbers, from the kernel's published device list (devices.txt):
/// 7 is loop devices, 8 is SCSI disks, and 259, "Block Extended Major", holds partitions whose
/// numbers do not fit beside their disk's.
const LOOP_MAJOR: u32 = 7;
const DISK_MAJOR: u32 = 8;
const PARTITION_MAJOR: u32 = 259;
/// The minor numbers of the loop devices' partitions follow those of the disks'.
const LOOP_PARTITIONS: u32 = 1 << 16;

/// The bytes that the files of `disk` (`Extent::disk`) are read ahead by at most
/// (`memory::readahead`): BLKRAGET and `queue/read_ahead_kb`.
#[cfg(not(test))]
pub fn read_ahead(disk: usize) -> u64 {
    use crate::memory::readahead::{chosen, CAP_PAGES};
    u64::from(chosen(disk).unwrap_or(CAP_PAGES)) * 4096
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    /// A disk, or partition `part` (from 1) of it. `part` 0 is the whole disk.
    Disk { disk: u8, part: u8 },
    Loop(u8),
    /// Partition `part`, from 1, of loop device `number`.
    LoopPart { number: u8, part: u8 },
}

impl Node {
    pub fn of(device: DeviceType) -> Option<Self> {
        match device {
            DeviceType::Disk(disk) => Some(Self::Disk { disk, part: 0 }),
            DeviceType::Partition(disk, part) => Some(Self::Disk { disk, part }),
            DeviceType::Loop(number) => Some(Self::Loop(number)),
            DeviceType::LoopPartition(number, part) => Some(Self::LoopPart { number, part }),
            _ => None,
        }
    }

    /// The number of a partition; `None` for a whole disk.
    pub fn part(self) -> Option<u8> {
        match self {
            Self::Disk { part, .. } => Some(part).filter(|part| *part != 0),
            Self::Loop(_) => None,
            Self::LoopPart { part, .. } => Some(part),
        }
    }

    /// The loop device whose file this is on.
    pub fn loop_device(self) -> Option<u8> {
        match self {
            Self::Disk { .. } => None,
            Self::Loop(number) | Self::LoopPart { number, .. } => Some(number),
        }
    }

    pub fn device_type(self) -> DeviceType {
        match self {
            Self::Disk { disk, part: 0 } => DeviceType::Disk(disk),
            Self::Disk { disk, part } => DeviceType::Partition(disk, part),
            Self::Loop(number) => DeviceType::Loop(number),
            Self::LoopPart { number, part } => DeviceType::LoopPartition(number, part),
        }
    }

    pub fn name(self) -> NodeName {
        match self {
            Self::Disk { disk, part: 0 } => NodeName::disk(disk),
            Self::Disk { disk, part } => NodeName::partition(disk, part),
            Self::Loop(number) => NodeName::loop_device(number),
            Self::LoopPart { number, part } => NodeName::loop_partition(number, part),
        }
    }

    /// The node a name gives, when the name is exactly that node's.
    pub fn named(name: &str) -> Option<Self> {
        let node = if let Some(numbers) = name.strip_prefix("loop") {
            match numbers.split_once('p') {
                Some((number, part)) => {
                    let part = part.parse().ok().filter(|part| *part != 0)?;
                    Self::LoopPart { number: number.parse().ok()?, part }
                }
                None => Self::Loop(numbers.parse().ok()?),
            }
        } else {
            let numbers = name.strip_prefix("disk")?;
            let (disk, part) = match numbers.split_once('p') {
                Some((disk, part)) => (disk.parse().ok()?, part.parse().ok()?),
                None => (numbers.parse().ok()?, 0),
            };
            Self::Disk { disk, part }
        };
        (node.name() == name).then_some(node)
    }

    pub fn numbers(self) -> (u32, u32) {
        match self {
            Self::Disk { disk, part: 0 } => (DISK_MAJOR, u32::from(disk)),
            Self::Disk { disk, part } => (PARTITION_MAJOR, u32::from(disk) << 8 | u32::from(part)),
            Self::Loop(number) => (LOOP_MAJOR, u32::from(number)),
            Self::LoopPart { number, part } => {
                (PARTITION_MAJOR, LOOP_PARTITIONS | u32::from(number) << 8 | u32::from(part))
            }
        }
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

/// The partition of `table`, each with its number, first sector, and sectors,
/// that `extent` is in, or 0 for the whole `disk`. An installed root image can
/// fill the start of its partition alone.
pub(crate) fn part_with(extent: (u64, u64), disk: (u64, u64), table: impl Iterator<Item = (u8, u64, u64)>) -> Option<u8> {
    if extent == disk {
        return Some(0);
    }
    let (first, end) = (extent.0, extent.0.checked_add(extent.1)?);
    table
        .filter(|&(_, start, sectors)| start <= first && end <= start.saturating_add(sectors))
        .min_by_key(|&(_, _, sectors)| sectors)
        .map(|(number, ..)| number)
}

// The numbers and names above are also compiled directly by the host check.
#[cfg(not(test))]
mod hardware {
    use super::{part_with, read_ahead, Node, DISK_INODES, LOOP_INODES, LOOP_PARTITION_INODES, PARTITION_INODES};
    use crate::block::topology::{About, Topology};
    use crate::block::{claims::{self, Claim, Extent, Refused}, loops, partition::Partition, read_only, stats, table, BlockDevice};
    use crate::fs::devfs::DeviceNode;
    use crate::sync::SpinLock;
    use crate::syscall::errno::{EBUSY, EINVAL, EIO, ENOMEM, ENXIO};
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    #[cfg(target_arch = "x86_64")]
    fn devices() -> Vec<Box<dyn BlockDevice>> {
        crate::block::devices()
    }

    /// The disks as an open for writing has them (`block::devices_to_write`).
    #[cfg(target_arch = "x86_64")]
    fn devices_to_write() -> Vec<Box<dyn BlockDevice>> {
        crate::block::devices_to_write().unwrap_or_default()
    }

    #[cfg(target_arch = "aarch64")]
    fn devices_to_write() -> Vec<Box<dyn BlockDevice>> {
        devices()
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

    /// BLKROSET on a disk covers its partitions too. A loop device's mark is
    /// its file's (`block::loops`).
    pub fn set_read_only(extent: Extent) -> bool {
        if let Some(number) = loops::number_of(extent.disk) {
            return loops::marked_read_only(number);
        }
        READ_ONLY.lock().iter().any(|set| {
            *set == extent || (set.first == 0 && set.overlaps(&extent))
        })
    }

    /// BLKROSET. An open node and a mount keep the device they have, so they
    /// are not affected (blockdev(8), --setro).
    pub fn mark_read_only(extent: Extent, read_only: bool) -> Result<(), u64> {
        if let Some(number) = loops::number_of(extent.disk) {
            return loops::mark_read_only(number, read_only).map_err(|errno| errno as u64);
        }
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
    pub fn is_whole(device: &dyn BlockDevice) -> bool {
        let extent = device.extent();
        match loops::number_of(extent.disk) {
            Some(number) => extent == loops::extent(number),
            None => extent.disk == device.identity(),
        }
    }

    fn partitions(disk: &dyn BlockDevice) -> Result<alloc::sync::Arc<Vec<table::Entry>>, table::Error> {
        if is_whole(disk) { table::known(disk) } else { Ok(Default::default()) }
    }

    fn cut(disk: Box<dyn BlockDevice>, entry: &table::Entry) -> Option<Box<dyn BlockDevice>> {
        let partition = Partition::new(disk, entry.first, entry.sectors).ok()?;
        Some(Box::try_new(partition).ok()?)
    }

    /// The disk or partition a node names, claimed for mount(2) or swapon(2).
    pub fn claimed(node: Node, take: fn(Extent) -> Result<Claim, Refused>) -> Result<(Box<dyn BlockDevice>, Claim), u64> {
        claimed_from(|| device(node), take)
    }

    /// The disk or partition a node names, claimed for an open for writing.
    pub fn claimed_to_write(node: Node, exclusive: bool) -> Result<(Box<dyn BlockDevice>, Claim), u64> {
        let take = match node.part() {
            _ if exclusive => Claim::sole,
            Some(_) => Claim::writer,
            None => Claim::disk,
        };
        claimed_from(|| device_to_write(node), take)
    }

    fn claimed_from(
        find: impl Fn() -> Option<Box<dyn BlockDevice>>,
        take: fn(Extent) -> Result<Claim, Refused>,
    ) -> Result<(Box<dyn BlockDevice>, Claim), u64> {
        match claims::find_claimed(find, take) {
            Ok(found) => found.ok_or(ENXIO as u64),
            Err(Refused::Busy) => Err(EBUSY as u64),
            Err(Refused::NoMemory) => Err(ENOMEM as u64),
        }
    }

    /// The disk or partition a node names.
    ///
    /// Of a loop device this is the file it has now, for a mount: an open of
    /// the node is of its number (`disk_file`).
    pub fn device(node: Node) -> Option<Box<dyn BlockDevice>> {
        device_of(node, devices)
    }

    /// The same as an open for writing has it.
    pub fn device_to_write(node: Node) -> Option<Box<dyn BlockDevice>> {
        device_of(node, devices_to_write)
    }

    fn device_of(node: Node, devices: fn() -> Vec<Box<dyn BlockDevice>>) -> Option<Box<dyn BlockDevice>> {
        let device: Box<dyn BlockDevice> = match node {
            Node::Loop(number) => Box::try_new(loops::attached(number)?).ok()?,
            Node::LoopPart { number, part } => {
                let device: Box<dyn BlockDevice> = Box::try_new(loops::attached(number)?).ok()?;
                let table = partitions(device.as_ref()).ok()?;
                cut(device, table.iter().find(|entry| entry.number == part)?)?
            }
            Node::Disk { disk, part } => {
                let disk = devices().into_iter().nth(usize::from(disk))?;
                if part == 0 {
                    disk
                } else {
                    let table = partitions(disk.as_ref()).ok()?;
                    cut(disk, table.iter().find(|entry| entry.number == part)?)?
                }
            }
        };
        if set_read_only(device.extent()) {
            return read_only::try_device(device).ok();
        }
        Some(device)
    }

    /// Whether any of `extent` is a partition of the persistent install, mounted
    /// or not.
    pub fn holds_install(extent: Extent) -> Result<bool, table::Error> {
        Ok(install(extent)?.iter().any(|part| part.overlaps(&extent)))
    }

    /// The partitions of the persistent install on the disk that `extent` is of.
    pub fn install(extent: Extent) -> Result<Vec<Extent>, table::Error> {
        // A file is not where the install is.
        if loops::number_of(extent.disk).is_some() {
            return Ok(Vec::new());
        }
        match devices().iter().find(|disk| disk.identity() == extent.disk) {
            Some(disk) => table::install(disk.as_ref()),
            None => Err(table::Error::Unreadable),
        }
    }

    /// The disk or partition that these sectors are of.
    pub fn holding(extent: Extent) -> Option<Node> {
        let (index, disk) = devices().into_iter().take(256).enumerate().find(|(_, disk)| disk.identity() == extent.disk)?;
        let (place, whole) = ((extent.first, extent.sectors), disk.extent());
        let table = if place == (whole.first, whole.sectors) { Default::default() } else { partitions(disk.as_ref()).ok()? };
        let entries = table.iter().map(|entry| (entry.number, entry.first, entry.sectors));
        Some(Node::Disk { disk: index as u8, part: part_with(place, (whole.first, whole.sectors), entries)? })
    }

    fn node(node: Node) -> DeviceNode {
        let (major, minor) = node.numbers();
        DeviceNode::new(node.device_type(), major, minor)
    }

    /// One disk or partition as `/proc/partitions`, `/proc/diskstats`, and
    /// sysfs list it.
    pub struct Listed {
        pub node: DeviceNode,
        /// A partition's first sector on its disk, or 0.
        pub first: u64,
        /// The bytes in a sector.
        pub sector: u64,
        pub bytes: u64,
        pub read_only: bool,
        pub stats: Option<&'static stats::Stats>,
        /// What its disk says of itself, and the most bytes of one request.
        pub topology: Topology,
        pub about: Option<About>,
        pub most: usize,
        pub sequence: u64,
        pub read_ahead: u64,
    }

    /// The number of the disk that `node` is or is a part of, in the order in which they
    /// came (BLKGETDISKSEQ, and `diskseq`). A loop device has that of its file, and 0
    /// without one.
    pub fn sequence(node: Node) -> u64 {
        match node {
            Node::Disk { disk, .. } => u64::from(disk) + 1,
            Node::Loop(number) | Node::LoopPart { number, .. } => loops::listing(number).map_or(0, |listed| listed.4),
        }
    }

    /// The disks and the loop devices that have a file, each followed by its
    /// partitions. Found on lookup, as devfs can initialize before the storage
    /// drivers. A disk whose table cannot be read is listed alone.
    pub fn list() -> Result<Vec<Listed>, u64> {
        let mut listed = Vec::new();
        for (index, disk) in devices_to_write().into_iter().take(256).enumerate() {
            let table = match partitions(disk.as_ref()) {
                Ok(table) => table,
                Err(table::Error::NoMemory) => return Err(ENOMEM as u64),
                Err(_) => Default::default(),
            };
            let Extent { disk: identity, first, .. } = disk.extent();
            let block = disk.block_size() as u64;
            listed.try_reserve(1 + table.len()).map_err(|_| ENOMEM as u64)?;
            let protected = disk.is_read_only();
            let (topology, about, most) = (disk.topology(), disk.about(), disk.max_single_write_bytes());
            let mut add = |part, first, sectors: u64| listed.push(Listed {
                node: node(Node::Disk { disk: index as u8, part }),
                first: if part == 0 { 0 } else { first },
                sector: block,
                bytes: sectors * block,
                read_only: protected || set_read_only(Extent { disk: identity, first, sectors }),
                stats: stats::of(identity, first),
                topology,
                about,
                most,
                sequence: sequence(Node::Disk { disk: index as u8, part }),
                read_ahead: read_ahead(identity),
            });
            add(0, first, disk.num_blocks());
            for entry in table.iter() {
                add(entry.number, entry.first, entry.sectors);
            }
        }
        for number in loops::numbers().map_err(|errno| errno as u64)? {
            // The table before the list, so a file that comes or goes between
            // the two has partitions that are not listed, not the reverse.
            let table = loop_partitions(number)?;
            if let Some((bytes, sector, read_only, stats, sequence)) = loops::listing(number) {
                listed.try_reserve(1 + table.len()).map_err(|_| ENOMEM as u64)?;
                let most = loops::view(number).max_single_write_bytes();
                let device = |part, first, bytes, stats| Listed {
                    node: node(part),
                    first,
                    sector,
                    bytes,
                    read_only,
                    stats,
                    topology: Topology::plain(sector as u32),
                    about: None,
                    most,
                    sequence,
                    read_ahead: read_ahead(loops::extent(number).disk),
                };
                listed.push(device(Node::Loop(number), 0, bytes, stats));
                listed.extend(table.iter().map(|entry| {
                    let stats = stats::of(loops::extent(number).disk, entry.first);
                    device(Node::LoopPart { number, part: entry.number }, entry.first, entry.sectors * sector, stats)
                }));
            }
        }
        Ok(listed)
    }

    /// The partitions of the file loop device `number` has. A view of it is no
    /// user, so this cannot be what keeps the file from being detached.
    fn loop_partitions(number: u8) -> Result<alloc::sync::Arc<Vec<table::Entry>>, u64> {
        let view = loops::view(number);
        if view.num_blocks() == 0 {
            return Ok(Default::default());
        }
        table::known(&view).map_err(table_errno)
    }

    /// Each node in `/dev`: what `list` gives, and the loop devices without a
    /// file.
    pub fn nodes() -> Result<Vec<DeviceNode>, u64> {
        let listed = list()?;
        let loops = loops::numbers().map_err(|errno| errno as u64)?;
        let mut nodes = Vec::new();
        nodes.try_reserve_exact(listed.len() + loops.len()).map_err(|_| ENOMEM as u64)?;
        nodes.extend(listed.into_iter().map(|disk| disk.node)
            .filter(|disk| !matches!(disk.device_type, crate::fs::devfs::DeviceType::Loop(_))));
        nodes.extend(loops.into_iter().map(|number| node(Node::Loop(number))));
        Ok(nodes)
    }

    fn find(wanted: Node) -> Option<DeviceNode> {
        match wanted {
            Node::Disk { .. } => drop(device(wanted)?),
            Node::Loop(number) => loops::exists(number).then_some(())?,
            Node::LoopPart { number, part } => {
                loop_partitions(number).ok()?.iter().any(|entry| entry.number == part).then_some(())?
            }
        }
        Some(node(wanted))
    }

    pub fn lookup(path: &str) -> Option<DeviceNode> {
        find(Node::named(path)?)
    }

    pub fn lookup_by_inode(inode: u64) -> Option<DeviceNode> {
        let wanted = if let Some(number) = inode.checked_sub(LOOP_PARTITION_INODES) {
            Node::LoopPart { number: u8::try_from(number >> 8).ok()?, part: number as u8 }
        } else if let Some(number) = inode.checked_sub(PARTITION_INODES) {
            Node::Disk { disk: u8::try_from(number >> 8).ok()?, part: number as u8 }
        } else if let Some(number) = inode.checked_sub(LOOP_INODES) {
            Node::Loop(u8::try_from(number).ok()?)
        } else {
            Node::Disk { disk: u8::try_from(inode.checked_sub(DISK_INODES)?).ok()?, part: 0 }
        };
        find(wanted)
    }

    /// BLKRRPART on the whole disk `disk`.
    pub fn read_table_again(disk: &dyn BlockDevice) -> Result<(), u64> {
        table::read_again(disk).map_err(table_errno)
    }

    /// The block device a pathname names, for mount(2), swapon(2), and
    /// swapoff(2); `None` for a file of another kind.
    pub fn at_path(path: &[u8]) -> Result<Option<Node>, u64> {
        use crate::fs::namei::{self, Target};
        use crate::syscall::errno::ENOENT;
        let found = namei::resolve_bytes(path, true)?;
        match found.target {
            Target::Absent { .. } => Err(ENOENT as u64),
            Target::Virtual => {
                let Some(name) = found.path.strip_prefix(b"/dev/") else { return Ok(None) };
                let device = core::str::from_utf8(name).ok().and_then(crate::fs::devfs::lookup).ok_or(ENOENT as u64)?;
                Ok(Node::of(device.device_type))
            }
            _ => Ok(None),
        }
    }

    /// BLKPG on the whole disk `disk`.
    pub fn change_table(disk: &dyn BlockDevice, change: table::Change) -> Result<(), u64> {
        table::change(disk, change).map_err(table_errno)
    }

    pub fn table_errno(error: table::Error) -> u64 {
        match error {
            table::Error::NoMemory => ENOMEM as u64,
            table::Error::Unreadable => EIO as u64,
            table::Error::Busy => EBUSY as u64,
            table::Error::Missing => ENXIO as u64,
            table::Error::Invalid => EINVAL as u64,
        }
    }
}

#[cfg(not(test))]
pub use hardware::{
    at_path, change_table, claimed, claimed_to_write, device, device_to_write, holding, holds_install, install, is_whole, list, lookup,
    lookup_by_inode, mark_read_only, nodes, read_table_again, sequence, set_read_only, table_errno,
};
