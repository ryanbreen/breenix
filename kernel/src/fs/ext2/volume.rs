//! An ext2 filesystem as mount(2) and umount(2) handle it, beside the ones the
//! boot mounts: any number of them, each left in the state it was found in.
//!
//! The boot's own filesystems keep their slots until the machine stops. One of
//! these gives its slot, its claim, and its device back with its last mount, or,
//! when that was taken away under open files, with the last of these.

use super::{adapter::Ext2Adapter, errno::errno, fs_write_raw, live_inode::MountPin, mount_slots,
    read_mount, shutdown_mount, slot_for, take_slot, writeback, Access, Ext2Fs, MountSlot, EXT2_ERROR_FS};
use crate::block::{claims::Claim, BlockDevice};
use crate::fs::{errno::Errno, vfs::{mount as registry, mount_request::DiskWords, FileSystem}};
use crate::syscall::errno::{EINVAL, EIO, EROFS};
use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicUsize, Ordering};

pub(super) struct Volume {
    /// `s_state` before this mount.
    state: u16,
    /// mount(8) noatime.
    noatime: bool,
    /// `FileSystem::sync_flags`.
    sync: u32,
}

/// Mounts that are gone and whose filesystem is not.
static RETIRED: AtomicUsize = AtomicUsize::new(0);

/// Tries, and nanoseconds between two, for a program that has ended to give up
/// what it held: a second.
const TRIES: u32 = 100;
const PAUSE_NS: u64 = 10_000_000;

/// Mount `device` as mount `id`. `publish` puts it into the mount table, with
/// the filesystem, its root directory, and whether it takes no writes.
pub fn mount_volume(
    device: Box<dyn BlockDevice>,
    claim: Claim,
    id: usize,
    options: DiskWords,
    publish: &mut dyn FnMut(Arc<dyn FileSystem>, u64, bool) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut fs = Ext2Fs::mount_claimed(device, claim, id, true, options.noload).map_err(errno)?;
    if options.read_only {
        fs.device.set_read_only(true);
    } else if fs.superblock.access() == Access::Read {
        log::warn!("ext4: mounted read-only: this kernel does not write a filesystem with features {:#x} and {:#x}",
            { fs.superblock.s_feature_incompat }, { fs.superblock.s_feature_ro_compat });
    }
    if fs.superblock.s_state & 1 == 0 && !fs.is_read_only() {
        log::warn!("ext2: this filesystem was not unmounted; check it with e2fsck");
    }
    fs.volume = Some(Volume { state: fs.superblock.s_state, noatime: options.noatime, sync: options.sync });
    fs.count_mount();
    let backend = Arc::try_new(Ext2Adapter::new(fs.mount_pin)).map_err(|_| errno("No memory for ext2 mount"))?;
    writeback::init().map_err(errno)?;
    let slot = take_slot(id).map_err(errno)?;
    let mounted = (|| {
        let mut installed = fs_write_raw(slot).map_err(errno)?;
        slot.stacked.store(fs.device.stacked(), Ordering::Release);
        // Whoever finds the mount waits for the guard.
        publish(backend, fs.namespace.root.into(), fs.is_read_only())?;
        if let Err(error) = fs.mark_dirty() {
            let _ = registry::unmount(id, true);
            return Err(errno(error));
        }
        *installed = Some(fs);
        Ok(())
    })();
    if mounted.is_err() {
        slot.id.store(usize::MAX, Ordering::Release);
    }
    mounted
}

impl Ext2Fs {
    pub(super) fn sync_flags(&self) -> u32 {
        self.volume.as_ref().map_or(0, |volume| volume.sync)
    }

    pub(super) fn keeps_atime(&self) -> bool {
        self.volume.as_ref().is_some_and(|volume| volume.noatime)
    }

    /// The time of this mount, and one more of them (`Ext2Superblock::mount_history`).
    fn count_mount(&mut self) {
        let now = crate::time::current_unix_time() as u32;
        let history = &mut self.superblock.mount_history;
        history[..4].copy_from_slice(&now.to_le_bytes());
        let count = u16::from_le_bytes([history[8], history[9]]).saturating_add(1);
        history[8..10].copy_from_slice(&count.to_le_bytes());
    }

    /// Everything is written: say so on the disk, and write no more. A
    /// filesystem that was not clean before is still not.
    pub(super) fn leave_volume(&mut self) -> Result<(), &'static str> {
        let Some(volume) = &self.volume else { return Ok(()) };
        let state = match self.superblock.s_state & EXT2_ERROR_FS {
            0 => volume.state,
            errors => volume.state & !1 | errors,
        };
        let now = crate::time::current_unix_time() as u32;
        self.superblock.mount_history[4..8].copy_from_slice(&now.to_le_bytes());
        self.settle(state)?;
        self.device.set_read_only(true);
        Ok(())
    }
}

/// Go on after an unmount that was refused once the writes had stopped.
pub(super) fn resume(pin: MountPin) -> Result<(), &'static str> {
    let Ok(slot) = slot_for(pin) else { return Ok(()) };
    if !slot.stopped.swap(false, Ordering::AcqRel) {
        return Ok(());
    }
    start(slot)
}

fn start(slot: &'static MountSlot) -> Result<(), &'static str> {
    let mut guard = fs_write_raw(slot)?;
    let fs = guard.as_mut().ok_or("ext2 mount unavailable")?;
    fs.device.set_read_only(false);
    fs.mark_dirty()
}

/// mount(2), MS_REMOUNT. The boot's filesystems have no options, and their
/// mounts alone become read-only.
pub(super) fn remount(pin: MountPin, read_only: bool, data: &[u8]) -> Result<(), Errno> {
    let slot = slot_for(pin).map_err(errno)?;
    let (is_volume, was, writable) = {
        let guard = read_mount(pin).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        (fs.volume.is_some(), fs.is_read_only(), fs.superblock.access() == Access::Write)
    };
    if !is_volume {
        let options = if data.is_empty() { Ok(()) } else { Err(Errno(EINVAL)) };
        return options.and(if was && !read_only { Err(Errno(EROFS)) } else { Ok(()) });
    }
    let options = DiskWords::parse(data, read_only)?;
    if read_only && !was {
        shutdown_mount(pin, "remount", u64::MAX).map_err(errno)?;
        // It is to stay so, whatever becomes of a later unmount.
        slot.stopped.store(false, Ordering::Release);
    } else if !read_only && was {
        if !writable {
            return Err(Errno(EROFS));
        }
        start(slot).map_err(errno)?;
        if read_mount(pin).map_err(errno)?.as_ref().is_none_or(Ext2Fs::is_read_only) {
            return Err(Errno(EROFS)); // The device takes no writes.
        }
    }
    let mut guard = fs_write_raw(slot).map_err(errno)?;
    if let Some(volume) = guard.as_mut().and_then(|fs| fs.volume.as_mut()) {
        volume.noatime = options.noatime;
        volume.sync = options.sync;
    }
    Ok(())
}

/// umount2(2), MNT_FORCE, after `shutdown_mount` failed: what is not on the
/// disk is given up, and nothing more is written.
pub(super) fn abandon(pin: MountPin) -> bool {
    let Ok(mut guard) = slot_for(pin).and_then(fs_write_raw) else { return false };
    let Some(fs) = guard.as_mut().filter(|fs| fs.volume.is_some()) else { return false };
    if fs.check_written().is_ok() {
        log::warn!("ext2: unmounted by force with changes that are not on the disk; check it with e2fsck");
        fs.fail_writes();
    }
    true
}

pub(super) fn is_volume(pin: MountPin) -> bool {
    read_mount(pin).is_ok_and(|guard| guard.as_ref().is_some_and(|fs| fs.volume.is_some()))
}

pub(super) fn stacked(pin: MountPin) -> bool {
    slot_for(pin).is_ok_and(|slot| slot.stacked.load(Ordering::Acquire))
}

/// EBUSY while a file here is mapped. A program that has ended gives up its
/// mappings a little after its parent can know.
pub(super) fn refuse_mapped(pin: MountPin) -> Result<(), &'static str> {
    for _ in 0..TRIES {
        let guard = read_mount(pin)?;
        let fs = guard.as_ref().ok_or("ext2 mount unavailable")?;
        if fs.volume.is_none() || !fs.live_inodes.is_mapped() {
            return Ok(());
        }
        drop(guard);
        writeback::pause(PAUSE_NS);
    }
    Err("A file of the ext2 filesystem is mapped")
}

/// No mount shows the filesystem any more: give back its device, now if no
/// file is open, as whoever unmounted it expects of a loop device.
pub(super) fn retire(pin: MountPin) {
    let Ok(slot) = slot_for(pin) else { return };
    slot.retired.store(true, Ordering::Release);
    RETIRED.fetch_add(1, Ordering::AcqRel);
    // The service can have the device in hand, for as long as the disk takes.
    while read_mount(pin).is_ok_and(|guard| guard.as_ref().is_some_and(|fs| Arc::strong_count(&fs.device) != 1)) {
        writeback::pause(PAUSE_NS);
    }
    for _ in 0..TRIES {
        if release(slot) {
            return;
        }
        writeback::pause(PAUSE_NS);
    }
}

pub(super) fn any_retired() -> bool {
    RETIRED.load(Ordering::Acquire) != 0
}

/// The service's turn to give back what an open file kept.
pub(super) fn release_retired() {
    if any_retired() {
        for slot in mount_slots().filter(|slot| slot.retired.load(Ordering::Acquire)) {
            release(slot);
        }
    }
}

/// Whether a retired mount's filesystem is gone.
fn release(slot: &'static MountSlot) -> bool {
    let mut guard = loop {
        let Ok(guard) = fs_write_raw(slot) else { return false };
        if !slot.retired.load(Ordering::Acquire) {
            return true; // Another caller did it, and the slot may be in use again.
        }
        // Nothing is written any more (`shutdown_mount`, `abandon`).
        let mut budget = crate::memory::file_map::EVICT_BUDGET;
        match guard.as_ref().map(|fs| fs.live_inodes.let_go(&mut budget)) {
            Some(true) if budget != 0 => return false,
            Some(true) => {} // Others have their turn between two parts.
            // The service can still have the device in hand, and the claim on
            // the disk goes with it.
            _ if guard.as_ref().is_some_and(|fs| Arc::strong_count(&fs.device) != 1) => return false,
            _ => break guard,
        }
    };
    let fs = guard.take();
    if let Some(fs) = &fs {
        super::reclaim::forget(fs.device.as_ref());
    }
    slot.stacked.store(false, Ordering::Release);
    slot.stopped.store(false, Ordering::Release);
    slot.retired.store(false, Ordering::Release);
    RETIRED.fetch_sub(1, Ordering::AcqRel);
    slot.id.store(usize::MAX, Ordering::Release);
    // First the filesystem, with its claim on the disk: an unmount that waits
    // for the guard returns then, and the next mount is not to find the claim.
    drop(fs);
    drop(guard);
    true
}
