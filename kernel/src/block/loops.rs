//! Loop devices (loop(4), docs/devices/loop-devices.md): a file as a disk.
//!
//! A device is a number from 0 to 255, and has a file while it is attached.
//! Each attachment has a worker thread that owns the file and does its
//! I/O (`loop_channel`).
//!
//! Users are the opens of the node and the handles a mount holds. A mount
//! pins its attachment: while there is one, the claim it holds
//! (`block::claims`) refuses a detach and any change that moves a block, and
//! while one of those runs, its own claim refuses a mount. An open is of the
//! number, so it survives a detach and sees the next attachment.
//!
//! Lock order: CONTROL, then a slot's state. A close can hold PROCESS_MANAGER,
//! so it takes only the slot's state, and the worker detaches the device.
//! tools/loop-host-tests compiles this file.

use super::claims::{Claim, Extent, Refused};
use super::loop_abi::{block_size, Info64, Settings};
use super::loop_channel::{Backing, Channel};
use super::stats::{self, Kind, Request, Stats};
use super::{BlockDevice, BlockError};
use crate::sync::{IrqSpinLock, SleepLock, SpinLock};
use crate::syscall::errno::{EBUSY, EEXIST, EINVAL, EIO, ENODEV, ENOMEM, ENOSPC, ENXIO};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The numbers a device can have: a node's number is one byte, as a disk's is.
const DEVICES: usize = 256;
/// `Extent::disk` of device 0. One number keeps its extent across
/// attachments, so a claim on it covers whichever is there. No other
/// identity is near these: hardware identities are addresses, and the RAM
/// disk's start at 0x4d52 << 48.
const DISKS: usize = 0x4c4f_0000_0000_0000;
/// The identity of a device without a file.
const NO_FILE: usize = DISKS + DEVICES;
/// Each attachment, and each change that moves its blocks, has an identity of
/// its own, since the buffer cache is keyed by it.
static NEXT_IDENTITY: AtomicUsize = AtomicUsize::new(NO_FILE + 1);

/// The attached file, as LOOP_GET_STATUS64 names it.
#[derive(Clone, Copy, Debug)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

/// Where the device's blocks are in the file.
#[derive(Clone, Copy)]
struct Geometry {
    identity: usize,
    offset: u64,
    block: u32,
    sectors: u64,
    read_only: bool,
}

pub struct Attachment {
    number: u8,
    file: FileId,
    channel: Channel,
    geometry: SpinLock<Geometry>,
    /// Changed only under CONTROL. Autoclear is `State::autoclear`.
    settings: SpinLock<Settings>,
    stats: Option<&'static Stats>,
}

struct State {
    /// The number exists: `/dev/loop<N>` is listed.
    present: bool,
    users: u32,
    /// Detach the file when the last user goes.
    autoclear: bool,
    attached: Option<Arc<Attachment>>,
}

static SLOTS: [IrqSpinLock<State>; DEVICES] =
    [const { IrqSpinLock::new(State { present: false, users: 0, autoclear: false, attached: None }) }; DEVICES];

/// Held across each change of a device's file, settings, or existence.
fn control() -> &'static SleepLock<()> {
    static CONTROL: spin::Once<SleepLock<()>> = spin::Once::new();
    CONTROL.call_once(|| SleepLock::new(()))
}

fn slot(number: u8) -> &'static IrqSpinLock<State> {
    &SLOTS[usize::from(number)]
}

/// The number is the whole claim, so its extent has no length of its own.
pub fn extent(number: u8) -> Extent {
    Extent { disk: DISKS + usize::from(number), first: 0, sectors: u64::MAX }
}

/// Whether `Extent::disk` is a loop device's.
pub fn is_loop(disk: usize) -> bool {
    (DISKS..DISKS + DEVICES).contains(&disk)
}

// ------------------------------------------------------------------- devices

/// A user of device `number`.
pub struct Handle {
    number: u8,
    /// A mount's: this attachment, whatever the number has later.
    pinned: Option<Arc<Attachment>>,
}

/// An open of device `number`, if there is such a device.
pub fn open(number: u8) -> Option<Handle> {
    let mut state = slot(number).lock();
    if !state.present {
        return None;
    }
    state.users += 1;
    Some(Handle { number, pinned: None })
}

/// Whether there is a device `number`. Unlike `open` this makes no user, so
/// a lookup cannot be what keeps a device from detaching.
pub fn exists(number: u8) -> bool {
    slot(number).lock().present
}

/// A mount's handle on the file device `number` has now.
pub fn attached(number: u8) -> Option<Handle> {
    let mut state = slot(number).lock();
    let pinned = state.attached.clone()?;
    state.users += 1;
    Some(Handle { number, pinned: Some(pinned) })
}

impl Drop for Handle {
    fn drop(&mut self) {
        let last = {
            let mut state = slot(self.number).lock();
            state.users -= 1;
            (state.users == 0 && state.autoclear).then(|| state.attached.clone()).flatten()
        };
        // Its worker looks again and detaches it.
        if let Some(last) = last {
            last.channel.nudge();
        }
    }
}

impl Handle {
    fn target(&self) -> Option<Arc<Attachment>> {
        self.pinned.clone().or_else(|| slot(self.number).lock().attached.clone())
    }

    fn geometry(&self) -> Option<Geometry> {
        self.target().map(|target| *target.geometry.lock())
    }

    /// The attachment, and the file offset of `count` blocks from `start`,
    /// whose bytes a buffer of `len` holds.
    fn locate(&self, start: u64, count: usize, len: usize) -> Result<(Arc<Attachment>, Geometry, u64, usize), BlockError> {
        let target = self.target().ok_or(BlockError::OutOfBounds)?;
        let geometry = *target.geometry.lock();
        let end = start.checked_add(count as u64).filter(|end| *end <= geometry.sectors);
        end.ok_or(BlockError::OutOfBounds)?;
        let block = geometry.block as usize;
        let bytes = count.checked_mul(block).filter(|bytes| *bytes <= len).ok_or(BlockError::IoError)?;
        Ok((target, geometry, geometry.offset + start * block as u64, bytes))
    }
}

impl BlockDevice for Handle {
    fn is_read_only(&self) -> bool {
        self.geometry().is_some_and(|geometry| geometry.read_only)
    }
    fn stacked(&self) -> bool {
        true
    }
    fn identity(&self) -> usize {
        self.geometry().map_or(NO_FILE, |geometry| geometry.identity)
    }
    fn extent(&self) -> Extent {
        extent(self.number)
    }
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(block, 1, buf)
    }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        let (target, _, offset, bytes) = self.locate(start, count, buf.len())?;
        let request = Request::begin(target.stats, Kind::Read);
        target.channel.read(offset, &mut buf[..bytes])?;
        request.completed(bytes);
        Ok(())
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block, 1, buf)
    }
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let (target, geometry, offset, bytes) = self.locate(start, count, buf.len())?;
        if geometry.read_only {
            return Err(BlockError::IoError);
        }
        let request = Request::begin(target.stats, Kind::Write);
        target.channel.write(offset, &buf[..bytes])?;
        request.completed(bytes);
        Ok(())
    }
    /// One request to the worker carries any length.
    fn max_single_write_bytes(&self) -> usize {
        64 * 1024
    }
    fn block_size(&self) -> usize {
        self.geometry().map_or(Settings::NEW.block_size, |geometry| geometry.block) as usize
    }
    fn num_blocks(&self) -> u64 {
        self.geometry().map_or(0, |geometry| geometry.sectors)
    }
    fn flush(&self) -> Result<(), BlockError> {
        let Some(target) = self.target() else { return Ok(()) };
        let request = Request::begin(target.stats, Kind::Flush);
        target.channel.sync()?;
        request.completed(0);
        Ok(())
    }
}

// ------------------------------------------------------------------- control

/// Exclude a mount of device `number` until this drops. The caller's own open
/// for writing does not stand in the way.
fn unmounted(number: u8) -> Result<Claim, i32> {
    Claim::writer(extent(number)).map_err(|refused| match refused {
        Refused::Busy => EBUSY,
        Refused::NoMemory => ENOMEM,
    })
}

fn errno(error: BlockError) -> i32 {
    match error {
        BlockError::OutOfMemory => ENOMEM,
        _ => EIO,
    }
}

fn current(number: u8) -> Result<Arc<Attachment>, i32> {
    slot(number).lock().attached.clone().ok_or(ENXIO)
}

/// LOOP_SET_FD and LOOP_CONFIGURE: give device `number` the file.
pub fn attach(number: u8, file: impl Backing + 'static, id: FileId, settings: Settings) -> Result<(), i32> {
    let _control = control().lock();
    if slot(number).lock().attached.is_some() {
        return Err(EBUSY);
    }
    let geometry = Geometry {
        identity: NEXT_IDENTITY.fetch_add(1, Ordering::Relaxed),
        offset: settings.offset,
        block: settings.block_size,
        sectors: 0,
        read_only: settings.read_only,
    };
    let attachment = Arc::try_new(Attachment {
        number,
        file: id,
        channel: Channel::new(),
        geometry: SpinLock::new(geometry),
        settings: SpinLock::new(settings),
        stats: stats::of(extent(number).disk, 0),
    }).map_err(|_| ENOMEM)?;
    let worker = attachment.clone();
    start(move || {
        worker.channel.serve(file, thread_token(), || release_if_idle(&worker));
        forget(worker.geometry.lock().identity);
    })?;
    match attachment.channel.size() {
        Ok(size) => attachment.geometry.lock().sectors = settings.sectors(size),
        Err(error) => {
            attachment.channel.stop();
            return Err(errno(error));
        }
    }
    let mut state = slot(number).lock();
    state.autoclear = settings.autoclear;
    state.attached = Some(attachment);
    Ok(())
}

/// The worker's question: take the device's file off it if autoclear is due.
fn release_if_idle(worker: &Arc<Attachment>) -> bool {
    let taken = {
        let mut state = slot(worker.number).lock();
        let ours = state.attached.as_ref().is_some_and(|attached| Arc::ptr_eq(attached, worker));
        if ours && state.autoclear && state.users == 0 {
            state.autoclear = false;
            state.attached.take()
        } else {
            None
        }
    };
    taken.is_some()
}

/// LOOP_CLR_FD, through an open of the device. EBUSY while a filesystem is
/// mounted from it. With other opens it detaches at the last close
/// (losetup(8), --detach); otherwise the file is synced and closed when this
/// returns.
pub fn detach(number: u8) -> Result<(), i32> {
    let _control = control().lock();
    let attachment = current(number)?;
    let _unmounted = unmounted(number)?;
    {
        let mut state = slot(number).lock();
        if state.users > 1 {
            state.autoclear = true;
            return Ok(());
        }
        state.autoclear = false;
        state.attached = None;
    }
    attachment.channel.stop();
    Ok(())
}

/// LOOP_GET_STATUS64.
pub fn status(number: u8) -> Result<Info64, i32> {
    let (attachment, autoclear) = {
        let state = slot(number).lock();
        (state.attached.clone().ok_or(ENXIO)?, state.autoclear)
    };
    let settings = Settings { autoclear, ..*attachment.settings.lock() };
    Ok(settings.info(number, attachment.file.device, attachment.file.inode))
}

/// LOOP_SET_STATUS64. A new offset or limit moves the device's blocks, which
/// is refused with EBUSY while it is mounted.
pub fn set_status(number: u8, info: &Info64) -> Result<(), i32> {
    let _control = control().lock();
    let attachment = current(number)?;
    let settings = attachment.settings.lock().changed(info)?;
    attachment.apply(settings)?;
    slot(number).lock().autoclear = settings.autoclear;
    Ok(())
}

/// LOOP_SET_BLOCK_SIZE.
pub fn set_block_size(number: u8, size: u64) -> Result<(), i32> {
    let block_size = block_size(size)?;
    let _control = control().lock();
    let attachment = current(number)?;
    let settings = Settings { block_size, ..*attachment.settings.lock() };
    attachment.apply(settings)
}

/// LOOP_SET_CAPACITY: read the file's length again. A mounted device can grow
/// but not lose blocks.
pub fn set_capacity(number: u8) -> Result<(), i32> {
    let _control = control().lock();
    let attachment = current(number)?;
    let size = attachment.channel.size().map_err(errno)?;
    let sectors = attachment.settings.lock().sectors(size);
    let was = attachment.geometry.lock().sectors;
    if sectors < was {
        let settings = *attachment.settings.lock();
        return attachment.relocate(settings, sectors);
    }
    attachment.geometry.lock().sectors = sectors;
    Ok(())
}

impl Attachment {
    fn apply(&self, settings: Settings) -> Result<(), i32> {
        let was = *self.settings.lock();
        let place = |settings: &Settings| (settings.offset, settings.size_limit, settings.block_size);
        if place(&settings) != place(&was) {
            let size = self.channel.size().map_err(errno)?;
            self.relocate(settings, settings.sectors(size))?;
        }
        *self.settings.lock() = settings;
        Ok(())
    }

    /// Block numbers now name other bytes, so what is cached is another
    /// device's.
    fn relocate(&self, settings: Settings, sectors: u64) -> Result<(), i32> {
        let _unmounted = unmounted(self.number)?;
        let old = {
            let mut geometry = self.geometry.lock();
            let old = geometry.identity;
            *geometry = Geometry {
                identity: NEXT_IDENTITY.fetch_add(1, Ordering::Relaxed),
                offset: settings.offset,
                block: settings.block_size,
                sectors,
                read_only: geometry.read_only,
            };
            old
        };
        forget(old);
        Ok(())
    }
}

/// LOOP_CTL_ADD.
pub fn add(number: i64) -> Result<u8, i32> {
    let number = u8::try_from(number).map_err(|_| EINVAL)?;
    let mut state = slot(number).lock();
    if state.present {
        return Err(EEXIST);
    }
    state.present = true;
    Ok(number)
}

/// LOOP_CTL_REMOVE: EBUSY for a device that is open or has a file.
pub fn remove(number: i64) -> Result<u8, i32> {
    let number = u8::try_from(number).map_err(|_| EINVAL)?;
    let mut state = slot(number).lock();
    if !state.present {
        return Err(ENODEV);
    }
    if state.users != 0 || state.attached.is_some() {
        return Err(EBUSY);
    }
    state.present = false;
    Ok(number)
}

/// LOOP_CTL_GET_FREE: the first device without a file, or a new one.
pub fn get_free() -> Result<u8, i32> {
    let numbers = || 0..=u8::MAX;
    let free = |number: &u8| {
        let state = slot(*number).lock();
        state.present && state.attached.is_none()
    };
    // `add` can lose the number to another caller, which then has the device.
    numbers().find(free).or_else(|| numbers().find(|number| add(i64::from(*number)).is_ok())).ok_or(ENOSPC)
}

/// The devices there are.
pub fn numbers() -> Result<Vec<u8>, i32> {
    let mut found = Vec::new();
    for number in 0..=u8::MAX {
        if slot(number).lock().present {
            found.try_reserve(1).map_err(|_| ENOMEM)?;
            found.push(number);
        }
    }
    Ok(found)
}

/// The size in bytes and the counters of device `number` while it has a file.
pub fn listing(number: u8) -> Option<(u64, Option<&'static Stats>)> {
    let attachment = slot(number).lock().attached.clone()?;
    let geometry = *attachment.geometry.lock();
    Some((geometry.sectors * u64::from(geometry.block), attachment.stats))
}

// -------------------------------------------------------- threads and caches

/// The running thread, for `stacked`.
#[cfg(not(test))]
pub fn thread_token() -> usize {
    crate::fs::breenfs::node_cache::thread_token()
}

#[cfg(not(test))]
fn start(worker: impl FnOnce() + Send + 'static) -> Result<(), i32> {
    crate::task::kthread::kthread_run(worker, "loop").map(drop).map_err(|_| ENOMEM)
}

/// Give back what the buffer cache keeps for an identity no device has now.
#[cfg(not(test))]
fn forget(identity: usize) {
    super::cache_kernel::system_cache().forget_device(identity);
}

#[cfg(test)]
pub fn thread_token() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    std::thread_local! {
        static TOKEN: usize = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    TOKEN.with(|token| *token)
}

#[cfg(test)]
fn start(worker: impl FnOnce() + Send + 'static) -> Result<(), i32> {
    std::thread::Builder::new().spawn(worker).map(drop).map_err(|_| ENOMEM)
}

#[cfg(test)]
fn forget(_identity: usize) {}
