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
//! number, so it survives a detach and sees the next attachment. A partition is
//! a part of the blocks as they were when it was opened: while one is open for
//! writing no block moves, and one open for reading ends when they do.
//!
//! Two devices can have one file. Each mounted filesystem believes that it is
//! the only writer of its blocks, and a swap area is one too, so either is
//! refused when another device with a common part of the file is mounted or
//! swap (`sole_mount`). No other device has any of a swap area's bytes at all
//! (`sole_swap`).
//!
//! CONTROL is one lock for each device, so it is not held during I/O that the
//! file's filesystem can hold back, as a frozen one does.
//!
//! Lock order: CONTROL, then a slot's state. A close can hold PROCESS_MANAGER,
//! so it takes only the slot's state, and the worker closes the file.
//! tools/loop-host-tests compiles this file.

use super::claims::{self, Claim, Extent, Refused};
use super::loop_abi::{block_size, Info64, Settings};
use super::loop_channel::{Backing, Channel};
use super::stats::{self, Kind, Request, Stats};
use super::{BlockDevice, BlockError};
use crate::fs::vfs::held_names::HeldName;
use crate::sync::{IrqSpinLock, SleepLock, SpinLock};
use crate::syscall::errno::{EACCES, EBUSY, EEXIST, EINVAL, EIO, ENODEV, ENOMEM, ENOSPC, ENXIO};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

/// The attached file.
#[derive(Clone, Copy, Debug)]
pub struct FileId {
    /// The mount its node belongs to, whichever bind of it the file was opened through.
    pub mount: usize,
    /// st_dev, and with `inode` what LOOP_GET_STATUS64 gives.
    pub device: u64,
    pub inode: u64,
    /// The loop device that this mount is itself on.
    pub on: Option<u8>,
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

impl Geometry {
    /// The bytes of the file that are the device's.
    fn bytes(&self) -> Range<u64> {
        self.offset..self.offset + self.sectors * u64::from(self.block)
    }
}

pub struct Attachment {
    number: u8,
    file: FileId,
    name: Option<Arc<HeldName>>,
    channel: Channel,
    geometry: SpinLock<Geometry>,
    /// Changed only under CONTROL. Autoclear is `State::autoclear`.
    settings: SpinLock<Settings>,
    /// BLKROSET's mark, for the opens and mounts after it. It goes with the file.
    marked_read_only: AtomicBool,
    /// The last close took the file off its device: the worker closes it.
    released: AtomicBool,
    stats: Option<&'static Stats>,
}

struct State {
    /// The number exists: `/dev/loop<N>` is listed.
    present: bool,
    users: u32,
    /// Detach the file when the last user goes.
    autoclear: bool,
    attached: Option<Arc<Attachment>>,
    /// The file taken off the device, until its worker has synced and closed it.
    closing: Option<Arc<Attachment>>,
}

static SLOTS: [IrqSpinLock<State>; DEVICES] =
    [const { IrqSpinLock::new(State { present: false, users: 0, autoclear: false, attached: None, closing: None }) }; DEVICES];

impl State {
    fn close(&mut self) {
        self.autoclear = false;
        self.closing = self.attached.take();
    }
}

/// Held across each change of a device's file, settings, or existence. In it,
/// the mounts that take no new device's file (`without_files`).
fn control() -> &'static SleepLock<Vec<usize>> {
    static CONTROL: spin::Once<SleepLock<Vec<usize>>> = spin::Once::new();
    CONTROL.call_once(|| SleepLock::new(Vec::new()))
}

fn slot(number: u8) -> &'static IrqSpinLock<State> {
    &SLOTS[usize::from(number)]
}

/// The number is the whole claim, so its extent has no length of its own.
pub fn extent(number: u8) -> Extent {
    Extent { disk: DISKS + usize::from(number), first: 0, sectors: u64::MAX }
}

/// The loop device whose `Extent::disk` this is.
pub fn number_of(disk: usize) -> Option<u8> {
    disk.checked_sub(DISKS).and_then(|number| u8::try_from(number).ok())
}

// ------------------------------------------------------------------- devices

/// A user of device `number`.
pub struct Handle {
    number: u8,
    /// A mount's or a partition's: this attachment, whatever the number has
    /// later, as long as its blocks have this identity.
    pinned: Option<(Arc<Attachment>, usize)>,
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

/// A mount's or a partition's handle on the file device `number` has now.
pub fn attached(number: u8) -> Option<Handle> {
    let mut state = slot(number).lock();
    let pinned = state.attached.clone()?;
    state.users += 1;
    drop(state);
    let identity = pinned.geometry.lock().identity;
    Some(Handle { number, pinned: Some((pinned, identity)) })
}

impl Drop for Handle {
    fn drop(&mut self) {
        // Off the device before the lock is, so the next open cannot find it.
        let last = {
            let mut state = slot(self.number).lock();
            state.users -= 1;
            if state.users != 0 || !state.autoclear || state.attached.is_none() {
                return;
            }
            state.close();
            state.closing.clone()
        };
        if let Some(last) = last {
            last.released.store(true, Ordering::Release);
            last.channel.nudge();
        }
    }
}

/// A device as it is at one moment: its file and where its blocks are in it. A
/// transfer that goes by sizes it read earlier keeps one view throughout, so a
/// detach or a new offset or block size meanwhile cannot make its block numbers
/// name other bytes. A view is not a user, and I/O through one fails once the
/// file is detached.
pub struct View {
    number: u8,
    at: Option<(Arc<Attachment>, Geometry)>,
}

impl View {
    /// A number for the file, the same for each device that has it.
    pub fn file(&self) -> u64 {
        self.at.as_ref().map_or(0, |(attached, _)| attached.file.inode.wrapping_add(attached.file.mount as u64))
    }

    fn new(number: u8, attached: Option<Arc<Attachment>>) -> Self {
        let at = attached.map(|attached| {
            let geometry = *attached.geometry.lock();
            (attached, geometry)
        });
        Self { number, at }
    }

    /// Whether the worker waits for memory. Swap makes a request again itself:
    /// `swapd` needs its turn, as others wait for the memory it frees.
    fn patient(&self) -> bool {
        !claims::swap_on(extent(self.number))
    }

    fn geometry(&self) -> Option<&Geometry> {
        self.at.as_ref().map(|(_, geometry)| geometry)
    }

    /// The attachment, and the file offset of `count` blocks from `start`,
    /// whose bytes a buffer of `len` holds.
    fn locate(&self, start: u64, count: usize, len: usize) -> Result<(&Attachment, u64, usize), BlockError> {
        let (target, geometry) = self.at.as_ref().ok_or(BlockError::OutOfBounds)?;
        let end = start.checked_add(count as u64).filter(|end| *end <= geometry.sectors);
        end.ok_or(BlockError::OutOfBounds)?;
        let block = geometry.block as usize;
        let bytes = count.checked_mul(block).filter(|bytes| *bytes <= len).ok_or(BlockError::IoError)?;
        Ok((target, geometry.offset + start * block as u64, bytes))
    }
}

/// Device `number` as it is now.
pub fn view(number: u8) -> View {
    let attached = slot(number).lock().attached.clone();
    View::new(number, attached)
}

impl Handle {
    fn view(&self) -> View {
        match &self.pinned {
            Some((pinned, identity)) => {
                let mut view = View::new(self.number, Some(pinned.clone()));
                view.at.take_if(|(_, geometry)| geometry.identity != *identity);
                view
            }
            None => view(self.number),
        }
    }
}

/// Each call is of the device as it is then.
impl BlockDevice for Handle {
    fn is_read_only(&self) -> bool {
        self.view().is_read_only()
    }
    fn stacked(&self) -> bool {
        true
    }
    fn identity(&self) -> usize {
        self.view().identity()
    }
    fn extent(&self) -> Extent {
        extent(self.number)
    }
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.view().read_block(block, buf)
    }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        self.view().read_blocks(start, count, buf)
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.view().write_block(block, buf)
    }
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        self.view().write_blocks(start, count, buf)
    }
    fn max_single_write_bytes(&self) -> usize {
        MOST_IN_ONE_WRITE
    }
    fn block_size(&self) -> usize {
        self.view().block_size()
    }
    fn num_blocks(&self) -> u64 {
        self.view().num_blocks()
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.view().flush()
    }
}

/// One request to the worker carries any length.
const MOST_IN_ONE_WRITE: usize = 64 * 1024;

impl BlockDevice for View {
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
        let (target, offset, bytes) = self.locate(start, count, buf.len())?;
        let request = Request::begin(target.stats, Kind::Read);
        target.channel.read(offset, &mut buf[..bytes], self.patient())?;
        request.completed(bytes);
        Ok(())
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block, 1, buf)
    }
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let (target, offset, bytes) = self.locate(start, count, buf.len())?;
        if self.is_read_only() {
            return Err(BlockError::IoError);
        }
        let request = Request::begin(target.stats, Kind::Write);
        target.channel.write(offset, &buf[..bytes], self.patient())?;
        request.completed(bytes);
        Ok(())
    }
    fn max_single_write_bytes(&self) -> usize {
        MOST_IN_ONE_WRITE
    }
    fn block_size(&self) -> usize {
        self.geometry().map_or(Settings::NEW.block_size, |geometry| geometry.block) as usize
    }
    fn num_blocks(&self) -> u64 {
        self.geometry().map_or(0, |geometry| geometry.sectors)
    }
    fn flush(&self) -> Result<(), BlockError> {
        let Some((target, _)) = &self.at else { return Ok(()) };
        let request = Request::begin(target.stats, Kind::Flush);
        target.channel.sync(self.patient())?;
        request.completed(0);
        Ok(())
    }
}

// ------------------------------------------------------------------- control

/// Exclude a mount of device `number` until this drops. The caller's own open
/// for writing does not stand in the way.
fn unmounted(number: u8) -> Result<Claim, i32> {
    Claim::writer(extent(number)).map_err(claim_errno)
}

fn claim_errno(refused: Refused) -> i32 {
    match refused {
        Refused::Busy => EBUSY,
        Refused::NoMemory => ENOMEM,
    }
}

fn errno(error: BlockError) -> i32 {
    match error {
        BlockError::OutOfMemory => ENOMEM,
        // Its worker has stopped: it was detached meanwhile.
        BlockError::DeviceNotReady => ENXIO,
        _ => EIO,
    }
}

fn current(number: u8) -> Result<Arc<Attachment>, i32> {
    slot(number).lock().attached.clone().ok_or(ENXIO)
}

/// The attachment of device `number`, and the size of its file. Asked for
/// before CONTROL, as the worker can be waiting on a frozen filesystem.
fn measured(number: u8) -> Result<(Arc<Attachment>, u64), i32> {
    let attachment = current(number)?;
    let size = attachment.channel.size().map_err(errno)?;
    Ok((attachment, size))
}

/// Under CONTROL: whether `measured` answered about the file there is now.
fn unchanged(number: u8, measured: &Arc<Attachment>) -> Result<(), i32> {
    if Arc::ptr_eq(&current(number)?, measured) { Ok(()) } else { Err(ENXIO) }
}

/// LOOP_SET_FD and LOOP_CONFIGURE: give device `number` the file. EBUSY while
/// it has one, or the last one is still being closed, and while the file's
/// filesystem is being unmounted. The file is ready before the device is asked,
/// since its filesystem can take its time.
pub fn attach(number: u8, file: impl Backing + 'static, id: FileId, settings: Settings) -> Result<(), i32> {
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
        name: file.name(),
        channel: Channel::new(),
        geometry: SpinLock::new(geometry),
        settings: SpinLock::new(settings),
        marked_read_only: AtomicBool::new(false),
        released: AtomicBool::new(false),
        stats: stats::of(extent(number).disk, 0),
    }).map_err(|_| ENOMEM)?;
    let worker = attachment.clone();
    start(move || {
        worker.channel.serve(file, thread_token(), || worker.released.load(Ordering::Acquire));
        closed(&worker);
        forget(worker.geometry.lock().identity);
    })?;
    let given = attachment.channel.size().map_err(errno).and_then(|size| {
        attachment.geometry.lock().sectors = settings.sectors(size);
        give(&attachment, settings.autoclear)
    });
    if given.is_err() {
        // It has had no write, so there is no loss to report.
        let _ = attachment.channel.stop();
    }
    given
}

/// Make `attachment` its device's, if the device is free.
fn give(attachment: &Arc<Attachment>, autoclear: bool) -> Result<(), i32> {
    let leaving = control().lock();
    // A forced unmount can have ended since the file was opened.
    let mount = attachment.file.mount;
    let going = leaving.contains(&mount) || !still_mounted(mount);
    let geometry = *attachment.geometry.lock();
    let swap = swap_elsewhere(attachment, &geometry);
    let mut state = slot(attachment.number).lock();
    if going || swap || state.attached.is_some() || state.closing.is_some() {
        return Err(EBUSY);
    }
    state.autoclear = autoclear;
    state.attached = Some(attachment.clone());
    Ok(())
}

/// The file of `attachment` is closed.
fn closed(attachment: &Arc<Attachment>) {
    let mut state = slot(attachment.number).lock();
    let last = state.closing.take_if(|closing| Arc::ptr_eq(closing, attachment));
    drop(state);
    drop(last);
}

/// LOOP_CLR_FD, through an open of the device. EBUSY while a filesystem is
/// mounted from it. With other opens it detaches at the last close
/// (losetup(8), --detach); otherwise the file is synced and closed when this
/// returns. EIO, as from close(2), says that data was lost: the file is
/// detached even so.
pub fn detach(number: u8) -> Result<(), i32> {
    let attachment = {
        let _control = control().lock();
        let attachment = current(number)?;
        let _unmounted = unmounted(number)?;
        let mut state = slot(number).lock();
        if state.users > 1 {
            state.autoclear = true;
            return Ok(());
        }
        state.close();
        attachment
    };
    let synced = attachment.channel.stop();
    closed(&attachment);
    synced.map_err(|_| EIO)
}

/// Wait until the file that the last close took off device `number` is closed,
/// for a system call that gave the device up. The file's filesystem can be
/// unmounted then. `stop` ends the wait, which a frozen filesystem can draw out.
pub fn wait_closed(number: u8, stop: impl Fn() -> bool) {
    while slot(number).lock().closing.is_some() && !stop() {
        pause();
    }
}

/// LOOP_GET_STATUS64.
pub fn status(number: u8) -> Result<Info64, i32> {
    let _control = control().lock();
    let (attachment, autoclear) = {
        let state = slot(number).lock();
        (state.attached.clone().ok_or(ENXIO)?, state.autoclear)
    };
    let settings = Settings { autoclear, ..*attachment.settings.lock() };
    Ok(settings.info(number, attachment.file.device, attachment.file.inode))
}

/// LOOP_SET_STATUS64. A new offset or limit moves the device's blocks, which
/// is refused with EBUSY while it or a partition of it is mounted, swap, or
/// written by another open. `own`: the caller's open has written to it.
pub fn set_status(number: u8, info: &Info64, own: bool) -> Result<(), i32> {
    let (attachment, size) = measured(number)?;
    let _control = control().lock();
    unchanged(number, &attachment)?;
    let settings = attachment.settings.lock().changed(info)?;
    attachment.apply(settings, size, own)?;
    slot(number).lock().autoclear = settings.autoclear;
    Ok(())
}

/// LOOP_SET_BLOCK_SIZE. Another size than it has moves the device's blocks.
pub fn set_block_size(number: u8, size: u64, own: bool) -> Result<(), i32> {
    let (attachment, file) = measured(number)?;
    let block_size = block_size(size)?;
    let _control = control().lock();
    unchanged(number, &attachment)?;
    let settings = Settings { block_size, ..*attachment.settings.lock() };
    attachment.apply(settings, file, own)
}

/// LOOP_SET_CAPACITY: read the file's length again. A mounted device can grow
/// but not lose blocks, nor grow into another's (`sole_mount`).
pub fn set_capacity(number: u8, own: bool) -> Result<(), i32> {
    let (attachment, size) = measured(number)?;
    let _control = control().lock();
    unchanged(number, &attachment)?;
    let sectors = attachment.settings.lock().sectors(size);
    let was = *attachment.geometry.lock();
    if sectors < was.sectors {
        let settings = *attachment.settings.lock();
        return attachment.relocate(settings, sectors, own);
    }
    let grown = Geometry { sectors, ..was };
    if swap_elsewhere(&attachment, &grown) || mounted(number) && mounted_elsewhere(&attachment, &grown) {
        return Err(EBUSY);
    }
    *attachment.geometry.lock() = grown;
    Ok(())
}

/// Whether a filesystem or a swap area has device `number`.
fn mounted(number: u8) -> bool {
    claims::mounted(extent(number)) || claims::swap_on(extent(number))
}

/// Whether pages go to swap through a file of `mount` (`FileId::mount`): the one
/// behind a swap area, or one that holds the filesystem of such a file, and so on
/// down. Neither a detach nor an unmount can change that while the area is on.
/// `is_area` says whether a device is an area that is on. A claim does not say it:
/// a swapon has one before it has looked at the device, and can still fail.
pub fn serves_swap(mount: usize, is_area: impl Fn(u8) -> bool) -> bool {
    let file = |number: u8| slot(number).lock().attached.as_ref().map(|attached| attached.file);
    (0..=u8::MAX).any(|number| {
        let mut files = core::iter::successors(file(number), |file_there| file_there.on.and_then(file));
        files.any(|file| file.mount == mount) && is_area(number)
    })
}

/// Whether `matters` holds of another device that has some of the same bytes of
/// `attachment`'s file. Under CONTROL, so no window moves.
fn shared(attachment: &Attachment, geometry: &Geometry, matters: impl Fn(u8, &Geometry) -> bool) -> bool {
    let file = |id: &FileId| (id.mount, id.inode);
    (0..=u8::MAX).filter(|number| *number != attachment.number).any(|number| {
        // One that is closing its file can have a write on its way to it.
        let others = {
            let state = slot(number).lock();
            [state.attached.clone(), state.closing.clone()]
        };
        others.iter().flatten().any(|other| {
            let at = *other.geometry.lock();
            file(&other.file) == file(&attachment.file)
                && at.bytes().start < geometry.bytes().end
                && geometry.bytes().start < at.bytes().end
                && matters(number, &at)
        })
    })
}

/// Whether some of the same bytes are `mounted` through another device. Two that
/// cannot be written do not matter to each other. Under CONTROL.
fn mounted_elsewhere(attachment: &Attachment, geometry: &Geometry) -> bool {
    shared(attachment, geometry, |number, at| !(at.read_only && geometry.read_only) && mounted(number))
}

/// Whether some of the same bytes are swap through another device. Under
/// CONTROL.
fn swap_elsewhere(attachment: &Attachment, geometry: &Geometry) -> bool {
    shared(attachment, geometry, |number, _| claims::swap_on(extent(number)))
}

/// A swapon of device `number` asks once it holds its claim. EACCES when the
/// file is not root's alone, since whoever can read it can read each page that
/// goes to swap. EBUSY while a descriptor opened before that can write the file,
/// or another device has some of the same bytes: a write through either would
/// change a page in swap. No device gets them while the area is on (`give`,
/// `relocate`, `set_capacity`), and only root can open the file.
pub fn sole_swap(number: u8) -> Result<(), i32> {
    let attachment = current(number)?;
    if !attachment.channel.private().map_err(errno)? {
        return Err(EACCES);
    }
    if attachment.channel.written_elsewhere().map_err(errno)? {
        return Err(EBUSY);
    }
    let _control = control().lock();
    unchanged(number, &attachment)?;
    let geometry = *attachment.geometry.lock();
    if shared(&attachment, &geometry, |_, _| true) { Err(EBUSY) } else { Ok(()) }
}

/// A mount of device `number` asks once it holds its claim:
/// EBUSY while the same bytes are mounted or swap through another device. Of two
/// mounts that ask at once, both can be refused, but one at most goes on.
pub fn sole_mount(number: u8) -> Result<(), i32> {
    let _control = control().lock();
    let attachment = current(number)?;
    let geometry = *attachment.geometry.lock();
    if mounted_elsewhere(&attachment, &geometry) { Err(EBUSY) } else { Ok(()) }
}

/// Do `unmount`, which stops the writes of `mount` (`FileId::mount`): EBUSY
/// while a device has a file on it or another unmount of it goes on, and no
/// device gets one there meanwhile. The mount's own count of open files refuses
/// the unmount too, but only after the writes were stopped, and a mount on the
/// device does not survive a failed write. The unmount can take long, so
/// CONTROL is not held.
pub fn without_files<T>(mount: usize, unmount: impl FnOnce() -> T) -> Result<T, i32> {
    let mut leaving = control().lock();
    let used = (0..=u8::MAX).any(|number| {
        let state = slot(number).lock();
        state.attached.iter().chain(&state.closing).any(|attachment| attachment.file.mount == mount)
    });
    // Of two unmounts, one could be refused after it stopped the writes, and
    // start them again while the other takes the mount for stopped.
    if used || leaving.contains(&mount) {
        return Err(EBUSY);
    }
    leaving.try_reserve(1).map_err(|_| ENOMEM)?;
    leaving.push(mount);
    drop(leaving);
    let done = unmount();
    let mut leaving = control().lock();
    if let Some(at) = leaving.iter().position(|id| *id == mount) {
        leaving.swap_remove(at);
    }
    Ok(done)
}

/// BLKROSET, for the opens and mounts after it. ENXIO without a file.
pub fn mark_read_only(number: u8, read_only: bool) -> Result<(), i32> {
    current(number)?.marked_read_only.store(read_only, Ordering::Release);
    Ok(())
}

pub fn marked_read_only(number: u8) -> bool {
    current(number).is_ok_and(|attached| attached.marked_read_only.load(Ordering::Acquire))
}

impl Attachment {
    /// `size` is the file's.
    fn apply(&self, settings: Settings, size: u64, own: bool) -> Result<(), i32> {
        let was = *self.settings.lock();
        let place = |settings: &Settings| (settings.offset, settings.size_limit, settings.block_size);
        if place(&settings) != place(&was) {
            self.relocate(settings, settings.sectors(size), own)?;
        }
        *self.settings.lock() = settings;
        Ok(())
    }

    /// Block numbers now name other bytes, so what is cached is another
    /// device's.
    fn relocate(&self, settings: Settings, sectors: u64, own: bool) -> Result<(), i32> {
        let _moving = Claim::moving(extent(self.number), usize::from(own)).map_err(claim_errno)?;
        let old = *self.geometry.lock();
        let geometry = Geometry {
            identity: NEXT_IDENTITY.fetch_add(1, Ordering::Relaxed),
            offset: settings.offset,
            block: settings.block_size,
            sectors,
            read_only: old.read_only,
        };
        if swap_elsewhere(self, &geometry) {
            return Err(EBUSY);
        }
        *self.geometry.lock() = geometry;
        forget(old.identity);
        Ok(())
    }
}

/// LOOP_CTL_ADD.
pub fn add(number: i64) -> Result<u8, i32> {
    let number = u8::try_from(number).map_err(|_| EINVAL)?;
    let _control = control().lock();
    let mut state = slot(number).lock();
    if state.present {
        return Err(EEXIST);
    }
    state.present = true;
    Ok(number)
}

/// LOOP_CTL_REMOVE: EBUSY for a device that is open, has a file, or is still
/// closing one.
pub fn remove(number: i64) -> Result<u8, i32> {
    let number = u8::try_from(number).map_err(|_| EINVAL)?;
    let _control = control().lock();
    let mut state = slot(number).lock();
    if !state.present {
        return Err(ENODEV);
    }
    if state.users != 0 || state.attached.is_some() || state.closing.is_some() {
        return Err(EBUSY);
    }
    state.present = false;
    Ok(number)
}

/// LOOP_CTL_GET_FREE: the first device without a file, or a new one. It is not
/// reserved: another caller can attach a file to it first (loop(4)'s example
/// tries again).
pub fn get_free() -> Result<u8, i32> {
    let _control = control().lock();
    let free = |present: bool| {
        (0..=u8::MAX).find(|number| {
            let mut state = slot(*number).lock();
            let free = state.present == present && state.attached.is_none() && state.closing.is_none();
            state.present |= free;
            free
        })
    };
    free(true).or_else(|| free(false)).ok_or(ENOSPC)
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

/// The size in bytes, the sector size, whether it refuses writes, and the
/// counters of device `number` while it has a file.
pub fn listing(number: u8) -> Option<(u64, u64, bool, Option<&'static Stats>)> {
    let attachment = slot(number).lock().attached.clone()?;
    let geometry = *attachment.geometry.lock();
    let block = u64::from(geometry.block);
    let read_only = geometry.read_only || attachment.marked_read_only.load(Ordering::Acquire);
    Some((geometry.sectors * block, block, read_only, attachment.stats))
}

/// What `/sys/block/loop<N>/loop` tells of device `number` while it has a
/// file: the name of the file, and the settings, autoclear as it is now.
pub fn shown(number: u8) -> Option<(Option<Arc<HeldName>>, Settings)> {
    let (attachment, autoclear) = {
        let state = slot(number).lock();
        (state.attached.clone()?, state.autoclear)
    };
    let settings = Settings { autoclear, ..*attachment.settings.lock() };
    Some((attachment.name.clone(), settings))
}

/// The identity of the blocks of device `number`, if its partition table is to
/// be read (LO_FLAGS_PARTSCAN).
pub fn scanned(number: u8) -> Option<usize> {
    let attachment = slot(number).lock().attached.clone()?;
    let scan = attachment.settings.lock().scan;
    let identity = attachment.geometry.lock().identity;
    scan.then_some(identity)
}

pub fn scans(number: u8) -> bool {
    scanned(number).is_some()
}

// -------------------------------------------------------- threads and caches

/// The running thread, for `stacked`.
#[cfg(not(test))]
pub fn thread_token() -> usize {
    crate::fs::breenfs::node_cache::thread_token()
}

#[cfg(not(test))]
fn still_mounted(mount: usize) -> bool {
    crate::fs::vfs::mount::shown(mount)
}

#[cfg(test)]
fn still_mounted(mount: usize) -> bool {
    mount != 0
}

#[cfg(not(test))]
pub(super) fn now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// Let other threads run for a tick or so.
#[cfg(not(test))]
pub(super) fn pause() {
    crate::task::park::retry_pause();
}

#[cfg(not(test))]
fn start(worker: impl FnOnce() + Send + 'static) -> Result<(), i32> {
    crate::task::kthread::kthread_run(worker, "loop").map(drop).map_err(|_| ENOMEM)
}

/// Give back what is kept for an identity no device has now: its blocks, and
/// its partitions.
#[cfg(not(test))]
fn forget(identity: usize) {
    super::cache_kernel::system_cache().forget_device(identity);
    super::table::forget(identity);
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
pub(super) fn now_ns() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

#[cfg(test)]
pub(super) fn pause() {
    std::thread::yield_now();
}

#[cfg(test)]
fn start(worker: impl FnOnce() + Send + 'static) -> Result<(), i32> {
    std::thread::Builder::new().spawn(worker).map(drop).map_err(|_| ENOMEM)
}

#[cfg(test)]
fn forget(_identity: usize) {}
