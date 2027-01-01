//! An open disk, partition, or loop device node. Each open has a position of its own, shared
//! by the descriptors that share its open description.
//!
//! An open of a partition for writing is refused with EBUSY, for root too, while
//! a filesystem is mounted from any of its sectors, or while any of them are a
//! partition of the persistent install. A partition beside those opens. Until it
//! closes, a mount of its sectors is refused (`block::claims`).
//!
//! The whole disk opens for writing while partitions of it are in use, so that
//! its table can be changed. Each write is then refused with EBUSY, before it
//! changes a byte, where it touches a partition that is mounted, swap, or open
//! with O_EXCL, or one that was the install's when the disk was opened
//! (`block::whole`). A filesystem on the disk itself refuses the open. The same
//! goes for a loop device, whose first write also keeps a filesystem on the
//! device itself from being mounted.
//!
//! With O_EXCL the open is refused while anybody else has a filesystem or swap on
//! any of the sectors or writes to them, and nobody else does until it closes.
//! Root may open for reading at any time.
//!
//! On a physical x86 boot the write fence lets writes reach the partition for
//! as long as it is open for writing, and a whole disk only where a write goes
//! while that lasts (`block::write_policy`).
//!
//! An open loop device is of its number: it can have no file yet, and it reads
//! and writes whatever file it has at the time (`block::loops`).

use super::disks::{self, Node};
use super::DeviceType;
use crate::block::claims::{self, Claim, Extent, Refused};
#[cfg(target_arch = "x86_64")]
use crate::block::Opening;
use crate::block::{bytes, loops, whole, BlockDevice};
use crate::ipc::object::{Deliver, IpcFile};
use crate::ipc::sleep_mutex::SleepMutex;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::syscall::errno::*;
use crate::syscall::{synced, userptr};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

/// ioctl_list(2) and blockdev(8). The last is encoded as ioctl(2) describes: a
/// read of 8 bytes, type 0x12, number 114.
const BLKROSET: u64 = 0x125d;
const BLKROGET: u64 = 0x125e;
const BLKRRPART: u64 = 0x125f;
const BLKSSZGET: u64 = 0x1268;
const BLKGETSIZE64: u64 = 0x8008_1272;
/// The read-ahead in units of 512 bytes, as a `long`, and the size of the
/// blocks the node is read and written in, as an `int`: blockdev(8) --getra
/// and --getbsz. The second is a read of a `size_t`, type 0x12, number 112.
const BLKRAGET: u64 = 0x1263;
const BLKBSZGET: u64 = 0x8008_1270;
/// What sets them (blockdev(8) --setra and --setbsz), and --getfra and --setfra, which
/// are the same read-ahead by another name. The first takes its `long` by value.
const BLKRASET: u64 = 0x1262;
const BLKFRASET: u64 = 0x1264;
const BLKFRAGET: u64 = 0x1265;
const BLKBSZSET: u64 = 0x4008_1271;
/// blockdev(8) --getsize: the units of 512 bytes, as an `unsigned long`.
const BLKGETSIZE: u64 = 0x1260;
/// --getdiscardzeroes, --getdiskseq, and --getzonesz: an `unsigned int`, a `uint64_t`,
/// and a `uint32_t`, `_IO(0x12, 124)`, `_IOR(0x12, 128, 8)`, and `_IOR(0x12, 132, 4)`.
/// The number of zones comes after the last.
const BLKDISCARDZEROES: u64 = 0x127c;
const BLKGETDISKSEQ: u64 = 0x8008_1280;
const BLKGETZONESZ: u64 = 0x8004_1284;
const BLKGETNRZONES: u64 = 0x8004_1285;
/// blockdev(8) --flushbufs and --getmaxsect, and ioctl_list(2): the second gives an
/// `unsigned short` of units of 512 bytes.
const BLKFLSBUF: u64 = 0x1261;
const BLKSECTGET: u64 = 0x1267;
/// blockdev(8) --getiomin, --getioopt, --getalignoff, and --getpbsz, as `_IO(0x12, 120)` to
/// `_IO(0x12, 123)`. Each gives an `int`.
const BLKIOMIN: u64 = 0x1278;
const BLKIOOPT: u64 = 0x1279;
const BLKALIGNOFF: u64 = 0x127a;
const BLKPBSZGET: u64 = 0x127b;
/// ioctl_list(2): `BLKPG`, with a `struct blkpg_ioctl_arg *`.
const BLKPG: u64 = 0x1269;
/// blkdiscard(8)'s request: `_IO(0x12, 119)` as ioctl(2) encodes it, with a
/// `uint64_t[2]` of the byte offset and length.
const BLKDISCARD: u64 = 0x1277;

/// BLKPG's operations, in `struct blkpg_ioctl_arg`'s `op`, from the published
/// ABI header `linux/blkpg.h` (partx(8) and addpart(8) use them).
const BLKPG_ADD_PARTITION: i32 = 1;
const BLKPG_DEL_PARTITION: i32 = 2;
const BLKPG_RESIZE_PARTITION: i32 = 3;

/// `struct blkpg_ioctl_arg` (linux/blkpg.h): `int op, flags, datalen; void *data`.
#[repr(C)]
#[derive(Clone, Copy)]
struct BlkpgArg {
    op: i32,
    _flags: i32,
    datalen: i32,
    data: u64,
}

/// `struct blkpg_partition` (linux/blkpg.h): the start and length in bytes,
/// the partition number, and two names the request does not use here.
#[repr(C)]
#[derive(Clone, Copy)]
struct BlkpgPartition {
    start: i64,
    length: i64,
    pno: i32,
    _devname: [u8; 64],
    _volname: [u8; 64],
}

pub struct DiskFile {
    node: Node,
    device: Box<dyn BlockDevice>,
    position: SleepMutex<u64>,
    /// Lets the writes through the fence. Dropped before `claim`, so the range
    /// is closed again before the sectors can be mounted.
    #[cfg(target_arch = "x86_64")]
    _opening: Option<Opening>,
    writes: bool,
    /// Nobody else has any of the sectors: it writes, with O_EXCL.
    alone: bool,
    /// Of a whole disk that others can have parts of, the partitions that the
    /// persistent install had at the open. So it cannot be written here after
    /// its place in the table was.
    install: Vec<Extent>,
    /// Held while a loop device is open for writing: it is not made swap, and
    /// its blocks stay where they are.
    open: Option<Claim>,
    /// Held while the node is open for writing. A loop device's is taken with
    /// the first write: mount(8) and losetup(8) open one for writing to give it
    /// a file, and hold it while they mount it.
    claim: IrqSafeMutex<Option<Claim>>,
    /// What BLKBSZSET made the block size of this open, or 0. The node has no cache of
    /// blocks, so the number is all that there is of it.
    block_size: AtomicU32,
}

/// A node's device for one transfer or question. A loop device's size, block
/// size, and offset can change between two calls, so each use has one view.
enum Current<'a> {
    Disk(&'a (dyn BlockDevice + 'static)),
    Loop(loops::View),
    /// A partition of a loop device, with its file's number (`View::file`).
    LoopPart(&'a (dyn BlockDevice + 'static), u64),
}

impl Current<'_> {
    fn writing(&self) -> &'static SleepMutex<()> {
        match self {
            Self::Disk(_) => &WRITING,
            Self::Loop(view) => &FILE_WRITING[(view.file() % 256) as usize],
            Self::LoopPart(_, file) => &FILE_WRITING[(file % 256) as usize],
        }
    }
}

impl core::ops::Deref for Current<'_> {
    type Target = dyn BlockDevice;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Disk(device) => *device,
            Self::Loop(view) => view,
            Self::LoopPart(device, _) => *device,
        }
    }
}

/// One writer at a time, across the disks: two writes to different parts of one
/// sector each read it, change it, and write it back.
static WRITING: SleepMutex<()> = SleepMutex::new(());

/// The same for the loop devices, by their files, since two devices can have
/// the same one: a write waits as long as the filesystem with the file is
/// frozen, and the other disks do not wait with it. Two files can share a lock,
/// which costs time alone.
static FILE_WRITING: [SleepMutex<()>; 256] = [const { SleepMutex::new(()) }; 256];

fn refusal(refused: Refused) -> u64 {
    match refused {
        Refused::Busy => EBUSY as u64,
        Refused::NoMemory => ENOMEM as u64,
    }
}

impl DiskFile {
    /// `exclusive` is O_EXCL, which open(2) gives a meaning without O_CREAT
    /// only for a block device: EBUSY when the system is using it. An open for
    /// writing with it keeps every other use away (`Claim::sole`).
    pub fn open(device_type: DeviceType, writes: bool, exclusive: bool) -> Result<Arc<Self>, u64> {
        let node = Node::of(device_type).ok_or(ENXIO as u64)?;
        let mut open = None;
        let alone = writes && exclusive;
        // Claimed before the install is looked for, so no mount comes between.
        let (device, claim) = match (node, writes) {
            (Node::Loop(number), _) => {
                let device: Box<dyn BlockDevice> =
                    Box::try_new(loops::open(number).ok_or(ENXIO as u64)?).map_err(|_| ENOMEM as u64)?;
                if writes {
                    open = Some(Claim::open(device.extent()).map_err(refusal)?);
                }
                let claim = alone.then(|| Claim::sole(device.extent()).map_err(refusal)).transpose()?;
                (device, claim)
            }
            (_, true) => {
                let (device, claim) = disks::claimed_to_write(node, exclusive)?;
                (device, Some(claim))
            }
            (_, false) => (disks::device(node).ok_or(ENXIO as u64)?, None),
        };
        let extent = device.extent();
        let parted = writes && !exclusive && node.part().is_none();
        let install = if parted { disks::install(extent).map_err(disks::table_errno)? } else { Vec::new() };
        let busy = if parted {
            claims::filled(extent) || install.iter().any(|part| !part.is_part_of(&extent))
        } else {
            (writes || exclusive) && in_use(extent)? || exclusive && !writes && claims::sole(extent)
        };
        if busy {
            return Err(EBUSY as u64);
        }
        if writes && (device.is_read_only() || disks::set_read_only(device.extent())) {
            return Err(EROFS as u64);
        }
        #[cfg(target_arch = "x86_64")]
        let _opening = match device.hardware_disk() {
            Some(disk) if writes && !parted => {
                let Extent { first, sectors, .. } = extent;
                Some(Opening::of(disk, first, sectors).ok_or(ENOMEM as u64)?)
            }
            _ => None,
        };
        Arc::try_new(Self {
            node,
            device,
            position: SleepMutex::new(0),
            #[cfg(target_arch = "x86_64")]
            _opening,
            writes,
            alone,
            install,
            open,
            claim: IrqSafeMutex::new(claim),
            block_size: AtomicU32::new(0),
        })
        .map_err(|_| ENOMEM as u64)
    }

    pub fn device_type(&self) -> DeviceType {
        self.node.device_type()
    }

    /// Keep mounts of it away from now on, or EBUSY if there is one. The extent of a
    /// loop device does not change with its file, so it needs no second look
    /// (`find_claimed`).
    fn claim(&self) -> Result<(), u64> {
        if self.claim.lock().is_some() {
            return Ok(());
        }
        let claim = Claim::disk(self.device.extent()).map_err(refusal)?;
        // Another writer of this description can have been first.
        let _second = self.claim.lock().replace(claim);
        Ok(())
    }

    /// Let a write of `length` bytes at `offset` go to `device`, for as long as
    /// the result is there. A partition, and what is open here alone, has no other
    /// user since it was opened.
    fn admit(&self, device: &dyn BlockDevice, offset: u64, length: u64) -> Result<Option<whole::Admitted>, u64> {
        if self.alone || self.node.part().is_some() {
            return Ok(None);
        }
        whole::admit(device, &self.install, offset, length).map_err(disks::table_errno)
    }

    fn current(&self) -> Current<'_> {
        match self.node {
            Node::Loop(number) => Current::Loop(loops::view(number)),
            Node::LoopPart { number, .. } => Current::LoopPart(self.device.as_ref(), loops::view(number).file()),
            Node::Disk { .. } => Current::Disk(self.device.as_ref()),
        }
    }

    pub fn ioctl(&self, request: u64, arg: u64) -> Result<u64, u64> {
        if let Node::Loop(number) = self.node {
            let own = usize::from(self.open.is_some()) + usize::from(self.claim.lock().is_some());
            if let Some(result) = super::loop_ioctl::device(number, request, arg, own) {
                return result;
            }
        }
        match request {
            BLKGETSIZE64 => userptr::copy_to_user(arg as *mut u64, &bytes::size(&*self.current()))?,
            BLKSSZGET => userptr::copy_to_user(arg as *mut i32, &(self.device.block_size() as i32))?,
            BLKGETSIZE => userptr::copy_to_user(arg as *mut u64, &(bytes::size(&*self.current()) / 512))?,
            BLKRAGET | BLKFRAGET if arg == 0 => return Err(EINVAL as u64),
            BLKRAGET | BLKFRAGET => {
                let ahead = disks::read_ahead(self.device.extent().disk) / 512;
                userptr::copy_to_user(arg as *mut i64, &(ahead as i64))?
            }
            // Of the whole disk, as on Linux, and in whole pages.
            BLKRASET | BLKFRASET => {
                administer()?;
                let pages = u32::try_from(arg / 8).unwrap_or(u32::MAX);
                if !crate::memory::readahead::choose(self.device.extent().disk, pages) {
                    return Err(ENOMEM as u64);
                }
            }
            // The node has no cache of its own, so its blocks are its sectors.
            BLKBSZGET => {
                let chosen = self.block_size.load(Ordering::Relaxed);
                let size = if chosen == 0 { self.device.block_size() as u32 } else { chosen };
                userptr::copy_to_user(arg as *mut u32, &size)?
            }
            BLKBSZSET => {
                administer()?;
                let size = userptr::copy_from_user(arg as *const u32)?;
                if !size.is_power_of_two() || !(self.device.block_size() as u32..=4096).contains(&size) {
                    return Err(EINVAL as u64);
                }
                self.block_size.store(size, Ordering::Relaxed);
            }
            // Whether discarded blocks read as zeros: nobody may count on it.
            BLKDISCARDZEROES => userptr::copy_to_user(arg as *mut u32, &0)?,
            BLKGETDISKSEQ => userptr::copy_to_user(arg as *mut u64, &disks::sequence(self.node))?,
            // No disk here has zones.
            BLKGETZONESZ | BLKGETNRZONES => userptr::copy_to_user(arg as *mut u32, &0)?,
            BLKPBSZGET => userptr::copy_to_user(arg as *mut u32, &self.current().topology().physical)?,
            BLKIOMIN => userptr::copy_to_user(arg as *mut u32, &self.current().topology().least)?,
            BLKIOOPT => userptr::copy_to_user(arg as *mut u32, &self.current().topology().best)?,
            BLKALIGNOFF => {
                let device = self.current();
                let start = device.extent().first.saturating_mul(device.block_size() as u64);
                userptr::copy_to_user(arg as *mut i32, &(device.topology().misalignment(start) as i32))?
            }
            BLKSECTGET => {
                let most = self.current().max_single_write_bytes() / 512;
                userptr::copy_to_user(arg as *mut u16, &u16::try_from(most).unwrap_or(u16::MAX))?
            }
            // The node has no cache to empty, so this is all that is left to do.
            BLKFLSBUF => {
                require_root()?;
                self.sync()?;
            }
            // As an open would find the node now, not as this one found it.
            BLKROGET => {
                let device = disks::device_to_write(self.node).ok_or(ENXIO as u64)?;
                userptr::copy_to_user(arg as *mut i32, &i32::from(device.is_read_only()))?
            }
            BLKROSET => {
                require_root()?;
                let read_only = userptr::copy_from_user(arg as *const i32)? != 0;
                disks::mark_read_only(self.device.extent(), read_only)?;
            }
            BLKRRPART => {
                require_root()?;
                let extent = self.device.extent();
                // Only a whole disk has a table, and one of a loop device is
                // read only when that was asked for.
                if !disks::is_whole(self.device.as_ref()) || self.node.loop_device().is_some_and(|number| !loops::scans(number)) {
                    return Err(EINVAL as u64);
                }
                if in_use(extent)? {
                    return Err(EBUSY as u64);
                }
                disks::read_table_again(self.device.as_ref())?;
            }
            BLKPG => self.change_partition(arg)?,
            BLKDISCARD => {
                let [offset, length] = userptr::copy_from_user(arg as *const [u64; 2])?;
                // A discard loses data, so it takes a node open for writing.
                if !self.writes {
                    return Err(EBADF as u64);
                }
                self.claim()?;
                let device = self.current();
                let (first, count) = bytes::sectors(&*device, offset, length).ok_or(EINVAL as u64)?;
                let _writing = device.writing().enter()?;
                let _admitted = self.admit(&*device, offset, length)?;
                device.discard(first, count).map_err(|error| match error {
                    crate::block::BlockError::Unsupported => EOPNOTSUPP as u64,
                    crate::block::BlockError::OutOfBounds => EINVAL as u64,
                    _ => EIO as u64,
                })?;
            }
            _ => return Err(ENOTTY as u64),
        }
        Ok(0)
    }

    /// BLKPG: add, delete or resize a partition in the kernel's copy of the
    /// whole disk's table. The disk is not written; partx(8), addpart(8),
    /// delpart(8) and resizepart(8) pair it with a table already on the disk.
    /// Like BLKRRPART it is root's alone (capabilities(7), CAP_SYS_ADMIN).
    fn change_partition(&self, arg: u64) -> Result<(), u64> {
        use crate::block::table::{Change, Entry};
        require_root()?;
        let request: BlkpgArg = userptr::copy_from_user(arg as *const BlkpgArg)?;
        if !disks::is_whole(self.device.as_ref()) {
            return Err(EINVAL as u64);
        }
        if usize::try_from(request.datalen).map_or(true, |len| len < core::mem::size_of::<BlkpgPartition>()) {
            return Err(EINVAL as u64);
        }
        let partition: BlkpgPartition = userptr::copy_from_user(request.data as *const BlkpgPartition)?;
        let number = u8::try_from(partition.pno).ok().filter(|number| *number != 0).ok_or(EINVAL as u64)?;
        let entry = || -> Result<Entry, u64> {
            let (start, length) = (u64::try_from(partition.start), u64::try_from(partition.length));
            let (Ok(start), Ok(length)) = (start, length) else { return Err(EINVAL as u64) };
            let (first, sectors) = bytes::sectors(self.device.as_ref(), start, length).ok_or(EINVAL as u64)?;
            Ok(Entry { number, first, sectors })
        };
        let change = match request.op {
            BLKPG_ADD_PARTITION => Change::Add(entry()?),
            BLKPG_DEL_PARTITION => Change::Delete(number),
            BLKPG_RESIZE_PARTITION => Change::Resize(entry()?),
            _ => return Err(EINVAL as u64),
        };
        disks::change_table(self.device.as_ref(), change)
    }

    /// readv(2): one transfer, with the position held until its bytes are
    /// delivered, so no other use of the description comes between two vectors.
    pub fn read_vectors(&self, count: usize, deliver: &mut Deliver) -> Result<u64, u64> {
        let mut position = self.position.enter()?;
        let read = self.read_at(count, *position, false, deliver)?;
        *position += read;
        Ok(read)
    }

    /// One write(2) or writev(2) by a description with the status flags `status`.
    pub(crate) fn write_synced(&self, data: &[u8], status: u32) -> Result<u64, u64> {
        let append = status & crate::ipc::fd::status_flags::O_APPEND != 0;
        let mut position = self.position.enter()?;
        synced::whole(
            &mut position,
            |position| self.write_entered(position, data, append),
            |_, bytes| synced::flushed(status, bytes, |_| self.sync()),
        )
    }

    /// With O_APPEND the position moves to the end first (open(2)), where a
    /// device has no room.
    fn write_entered(&self, position: &mut u64, data: &[u8], append: bool) -> Result<u64, u64> {
        let written = self.write_to(data, |size| {
            if append {
                *position = size;
            }
            *position
        })?;
        *position += written;
        Ok(written)
    }

    /// Write where `at` says, given the device's size.
    fn write_to(&self, data: &[u8], at: impl FnOnce(u64) -> u64) -> Result<u64, u64> {
        self.claim()?;
        let device = self.current();
        let _writing = device.writing().enter()?;
        let offset = at(bytes::size(&*device));
        let _admitted = self.admit(&*device, offset, data.len().min(bytes::MOST) as u64)?;
        bytes::write(&*device, offset, data).map(|count| count as u64).map_err(errno)
    }
}


/// Whether any of these sectors are mounted, swap, or a partition of the
/// persistent install. A disk whose table cannot be read might have it there,
/// so it is refused with EIO, as it is in `open`.
fn in_use(extent: Extent) -> Result<bool, u64> {
    Ok(claims::mounted(extent)
        || claims::swap_on(extent)
        || disks::holds_install(extent).map_err(disks::table_errno)?)
}

/// capabilities(7) puts the block-device ioctls that change a disk for everyone
/// under CAP_SYS_ADMIN.
fn require_root() -> Result<(), u64> {
    use crate::process::privilege::{require, Operation};
    require(Operation::Administer)
}

/// The same for the settings of blockdev(8), which say EACCES to who may not.
fn administer() -> Result<(), u64> {
    require_root().map_err(|_| EACCES as u64)
}

fn errno(error: bytes::Error) -> u64 {
    match error {
        bytes::Error::Device => EIO as u64,
        bytes::Error::NoSpace => ENOSPC as u64,
        bytes::Error::NoMemory => ENOMEM as u64,
    }
}

/// What ended a read: the device, or the caller's memory.
struct ReadFailure(u64);

impl From<bytes::Error> for ReadFailure {
    fn from(error: bytes::Error) -> Self {
        Self(errno(error))
    }
}

impl core::fmt::Debug for DiskFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "DiskFile({})", self.node.name())
    }
}

impl IpcFile for DiskFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let (major, minor) = self.node.numbers();
        crate::syscall::fs::fill_device_stat(st, self.device_type(), disks::rdev(major, minor));
        st.st_blksize = 4096;
    }

    /// DEVFS's own, as fstatfs(2) gives for the other device nodes.
    fn statfs_magic(&self) -> u64 {
        crate::syscall::fs::DEVFS_MAGIC
    }

    /// poll(2): a block device is ready, as a regular file is.
    fn poll_events(&self) -> i16 {
        crate::ipc::poll::events::POLLIN | crate::ipc::poll::events::POLLOUT
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some((0, 0))
    }

    fn takes_offset(&self) -> bool {
        true
    }

    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        let mut position = self.position.enter()?;
        let device = self.current();
        let mut done = 0;
        while done < count {
            let read = bytes::read(&*device, *position, count - done, |data| {
                userptr::write_user_bytes(buf + done as u64, data.as_ptr(), data.len()).map_err(ReadFailure)
            });
            match read {
                Ok(0) => break,
                Ok(read) => {
                    done += read;
                    *position += read as u64;
                }
                Err(_) if done != 0 => break,
                Err(ReadFailure(error)) => return Err(error),
            }
        }
        Ok(done as u64)
    }

    fn read_at(&self, count: usize, offset: u64, _nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        bytes::read(&*self.current(), offset, count, |data| deliver(data).map_err(ReadFailure))
            .map(|read| read as u64)
            .map_err(|ReadFailure(error)| error)
    }

    fn write_buffer_size(&self, requested: usize) -> usize {
        requested.min(bytes::MOST)
    }

    fn write(&self, data: &[u8], append: bool) -> Result<u64, u64> {
        self.write_entered(&mut *self.position.enter()?, data, append)
    }

    fn write_at(&self, offset: u64, data: &[u8]) -> Result<u64, u64> {
        self.write_to(data, |_| offset)
    }

    /// lseek(2): EINVAL for an offset "beyond the end of a seekable device".
    fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        let size = bytes::size(&*self.current());
        let mut position = self.position.enter()?;
        let base = match whence {
            0 => 0,         // SEEK_SET
            1 => *position, // SEEK_CUR
            2 => size,      // SEEK_END
            _ => return Err(EINVAL as u64),
        };
        *position = base.checked_add_signed(offset).filter(|target| *target <= size).ok_or(EINVAL as u64)?;
        Ok(*position)
    }

    fn sync(&self) -> Result<(), u64> {
        self.device.flush().map_err(|error| errno(error.into()))
    }
}

crate::syscall::plain_data::plain_data! {
    BlkpgArg { op, _flags, datalen, data }
    BlkpgPartition { start, length, pno, _devname, _volname }
}
