//! mount(2) of the filesystems that other systems make: ext2, ext3, ext4, and
//! FAT, on a disk, a partition, or a file behind a loop device.

use super::{
    mount as registry,
    mount_ops::cover,
    mount_request::{DiskWords, FatOptions},
    mount_table::copy_bytes,
    unmount, FileSystem, MountFlags,
};
use crate::block::{claims::{look_or_claim, Claim, Extent, Found}, loops, mount_device::MountDevice};
use crate::fs::{devfs::disks, errno::Errno, fat::Fat, permissions::Credentials, FORMATS};
use crate::syscall::{errno::*, userptr};
use alloc::{boxed::Box, sync::Arc, vec::Vec};

/// A type of mount(2) that is mounted here, as /proc/mounts names it.
pub fn kind(fstype: &[u8]) -> Option<&'static str> {
    ["ext2", "ext3", "ext4", "vfat"].into_iter().find(|kind| kind.as_bytes() == fstype)
}

/// The options of a mount, by its type.
enum Words {
    Ext(DiskWords),
    Fat(FatOptions),
}

/// `words` are the options that mount(2) has flags for (`disk_words`), `data`
/// the others.
pub fn mount(kind: &'static str, source: u64, target: u64, flags: MountFlags, words: &[u8], data: u64, cred: &Credentials) -> Result<(), u64> {
    let mut options = if data == 0 { Vec::new() } else { userptr::copy_path_bytes_from_user(data)? };
    options.try_reserve(words.len()).map_err(|_| ENOMEM as u64)?;
    options.extend_from_slice(words);
    let source = userptr::copy_path_bytes_from_user(source)?;
    let raw = userptr::copy_path_bytes_from_user(target)?;
    let node = disks::at_path(&source)?.ok_or(ENOTBLK as u64)?;
    // Refused before anything is touched.
    let words = match kind {
        "vfat" => Words::Fat(FatOptions::parse(&options, FatOptions::of(cred.euid.number(), cred.egid.number(), cred.umask))?),
        _ => Words::Ext(DiskWords::parse(&options, flags.read_only)?),
    };
    let (point, cover, parent, _covering) = cover(raw, cred)?;
    let path = copy_bytes(&point.path)?;
    let custody: Arc<dyn Send + Sync> = Arc::try_new(point).map_err(|_| ENOMEM as u64)?;
    let id = registry::allocate_id()?;
    let entry = |fs: Arc<dyn FileSystem>, root, read_only| {
        let flags = MountFlags { read_only, ..flags };
        let fs = registry::Backend::Fs(fs);
        let mut entry = registry::MountPoint::new(id, copy_bytes(&path)?, kind, flags, fs, root, Some(cover), Some(parent));
        entry.space = cred.space;
        entry.source = copy_bytes(&source)?;
        entry.custody = Some(custody.clone());
        Ok(entry)
    };

    let extent = disks::device(node).ok_or(ENXIO as u64)?.extent();
    // The claim lasts until the filesystem gives its device back. The disk is
    // read with it, and with no lock held.
    let (device, claim) = loop {
        let seen = unmount::ends();
        let (shown, refused) = match look_or_claim(|| mounted(extent).map_err(u64::from), || disks::claimed(node, Claim::volume)) {
            // One whose last mount has gone is not joined while it still writes: the disk
            // is mounted again after that.
            Ok(Found::Mounted(shown)) if unmount::wait_ended(shown)? => continue,
            Ok(Found::Mounted(shown)) => match join(kind, shown, flags, &entry) {
                Ok(()) => return Ok(()),
                Err(errno) => (Some(shown), errno),
            },
            Ok(Found::Claimed(claimed)) => break claimed,
            Err(errno) => (None, errno),
        };
        // It can have begun to end since the look, or not have given its device back yet.
        if refused != EBUSY as u64 && refused != ENOENT as u64 || !unmount::wait_left(extent, shown, seen)? {
            return Err(refused);
        }
    };
    if let Some(number) = node.loop_device() {
        loops::sole_mount(number).map_err(|errno| errno as u64)?;
    }
    if device.is_read_only() && !flags.read_only {
        // mount(2): "The block device source is located on a device that was
        // opened read-only."
        return Err(EACCES as u64);
    }
    let mut publish = |fs, root, read_only| registry::register(entry(fs, root, read_only)?);
    match words {
        Words::Ext(words) => {
            let mount = FORMATS.iter().find_map(|format| format.mount_disk).ok_or(ENODEV as u64)?;
            mount(device, claim, id, words, &mut publish)?;
        }
        Words::Fat(options) => {
            let device = Box::try_new(MountDevice::new(device, claim, Arc::default(), true)).map_err(|_| ENOMEM as u64)?;
            let fs = Fat::new(id, device, options, flags.read_only)?;
            if let Err(error) = publish(fs.clone(), fs.root()?, flags.read_only) {
                let _ = fs.shutdown("mount", u64::MAX);
                fs.unmounted();
                return Err(error.0 as u64);
            }
        }
    }
    Ok(())
}

/// One filesystem has one writer. A second mount shows the first's, `shown`, in
/// the state that has.
fn join(
    kind: &'static str,
    shown: usize,
    flags: MountFlags,
    entry: &impl Fn(Arc<dyn FileSystem>, u64, bool) -> Result<registry::MountPoint, Errno>,
) -> Result<(), u64> {
    let from = registry::bind_source(shown)?;
    if from.kind != kind || from.fs.read_only()? != flags.read_only {
        return Err(EBUSY as u64);
    }
    let root = from.fs.root()?;
    let mut entry = entry(from.fs, root, flags.read_only)?;
    entry.device_id = from.device_id;
    entry.bind = Some((from.storage, root));
    entry.subtree = true;
    Ok(registry::register_with(|table| table.insert_beside(entry))?)
}

/// A mount of the filesystem on these sectors.
fn mounted(extent: Extent) -> Result<Option<usize>, Errno> {
    let on = |id: &usize| registry::filesystem(*id).is_ok_and(|fs| fs.extent() == Some(extent));
    Ok(registry::storage_mounts()?.into_iter().find(on))
}
