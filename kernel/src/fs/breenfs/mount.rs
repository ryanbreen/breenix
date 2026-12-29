//! Explicit disk mounts and native mount teardown.
//!
//! `unmount` and `mount_root_volume` also build in tools/vfs-host-tests, so
//! the host drives the same native entry the umount syscall calls.
use super::vfs::BreenFs;
#[cfg(not(test))]
use super::{mount_args, probe::probe};
#[cfg(not(test))]
use crate::block::BlockDevice;
#[cfg(not(test))]
use crate::block::cache_kernel::KernelWait as SystemWait;
#[cfg(test)]
use crate::block::cache_kernel::HostWait as SystemWait;
#[cfg(not(test))]
use crate::fs::{
    permissions::Credentials,
    vfs::{mount as registry, mount_ops::cover, MountFlags},
};
#[cfg(test)]
use crate::statfs_support::mount as registry;
use crate::fs::{namei::Target, vfs::{mount_table::InodeKey, FileSystem}};
use crate::syscall::errno::*;
#[cfg(not(test))]
use crate::syscall::userptr;
#[cfg(not(test))]
use alloc::boxed::Box;
use alloc::{sync::Arc, vec::Vec};

#[cfg(not(test))]
pub fn mount(
    source: u64, target: u64, options: MountFlags, words: &[u8], data: u64, cred: &Credentials,
) -> Result<(), u64> {
    let flags = options.statvfs_bits();
    mount_args::validate(cred.has(crate::process::capability::SYS_ADMIN, crate::process::user_ns::Over::First), flags)?;
    let data = if data == 0 { None } else {
        Some(userptr::copy_path_bytes_from_user(data)?)
    };
    mount_args::parse_root(data.as_deref())?;
    let source = userptr::copy_path_bytes_from_user(source)?;
    let raw = userptr::copy_path_bytes_from_user(target)?;
    if source == b"root-volume" {
        let name = mount_args::parse_root(data.as_deref())?.ok_or(EINVAL as u64)?;
        // It has the options of the volume at `/`.
        if !words.is_empty() {
            return Err(EINVAL as u64);
        }
        let (point, cover, parent, _covering) = cover(raw, cred)?;
        let path = point.path.clone();
        let custody: Arc<dyn Send + Sync> = Arc::try_new(point).map_err(|_| ENOMEM as u64)?;
        return mount_root_volume(name, flags, path, cover, parent, custody);
    }
    // The node's claim lasts until the filesystem has its own.
    let (device, _claim): (Box<dyn BlockDevice>, _) = if source == b"boot" {
        let path = core::str::from_utf8(&raw).map_err(|_| EINVAL as u64)?;
        (crate::block::provisioning_device(path).map_err(|_| ENODEV as u64)?, None)
    } else {
        use crate::{block::claims::Claim, fs::devfs::disks};
        let node = match mount_args::parse(cred.has(crate::process::capability::SYS_ADMIN, crate::process::user_ns::Over::First), flags, &source)? {
            mount_args::Source::Disk(disk, part) => disks::Node::Disk { disk, part },
            mount_args::Source::Loop(number) => disks::Node::Loop(number),
            mount_args::Source::LoopPart(number, part) => disks::Node::LoopPart { number, part },
        };
        let (device, claim) = disks::claimed(node, Claim::mount)?;
        if let Some(number) = node.loop_device() {
            crate::block::loops::sole_mount(number).map_err(|errno| errno as u64)?;
        }
        (device, Some(claim))
    };
    let device: Arc<dyn BlockDevice> = device.into();
    if !probe(device.as_ref()).map_err(|e| e.0 as u64)? {
        return Err(EINVAL as u64);
    }

    let (point, cover, parent, _covering) = cover(raw, cred)?;
    let id = registry::allocate_id().map_err(|e| e.0 as u64)?;
    let cache = crate::block::cache_kernel::system_cache();
    let fs = BreenFs::mount_named_cached(device, cache, id, data.as_deref(), !options.read_only)
    .map_err(|e| e.0 as u64)?;
    if !words.is_empty() {
        fs.remount(options.read_only, words).map_err(|e| e.0 as u64)?;
    }
    let root = fs.root().map_err(|e| e.0 as u64)?;
    let mut entry = registry::MountPoint::new(
        id,
        point.path.clone(),
        "breenfs",
        MountFlags {
            read_only: fs.read_only().map_err(|e| e.0 as u64)?,
            ..options
        },
        registry::Backend::Fs(fs.clone()),
        root,
        Some(cover),
        Some(parent),
    );
    entry.space = cred.space;
    entry.source = source;
    entry.custody = Some(Arc::try_new(point).map_err(|_| ENOMEM as u64)?);
    // Publish after validating the source, recovery state and mount point.
    // Start before publication: a visible writable mount can receive fsync.
    fs.init_service().map_err(|e| e.0 as u64)?;
    if let Err(error) = registry::register(entry) {
        fs.shutdown("mount", u64::MAX).map_err(|e| e.0 as u64)?;
        return Err(error.0 as u64);
    }
    Ok(())
}

/// `mount("root-volume", dir, "breenfs", 0, "root=<name>")`: serve writable
/// root `name` of the volume mounted at `/` at `path`, through the writer
/// that already owns it (docs/metal/paired-generations.md 3.2). `custody`
/// holds the covered directory until unmount.
pub fn mount_root_volume(
    name: &[u8],
    flags: u64,
    path: Vec<u8>,
    cover: InodeKey,
    parent: InodeKey,
    custody: Arc<dyn Send + Sync>,
) -> Result<(), u64> {
    // GenerationView already gives read-only access to any root.
    if flags != 0 {
        return Err(EINVAL as u64);
    }
    let writer_id = registry::find_mount("/").ok_or(ENODEV as u64)?;
    let writer = system_writer(writer_id).ok_or(ENODEV as u64)?;
    if writer.read_only().map_err(|e| e.0 as u64)? {
        return Err(ENODEV as u64);
    }
    let root = writer.attach_staging(name).map_err(|e| e.0 as u64)?;
    let published = (|| {
        let id = registry::allocate_id()?;
        let fs: Arc<dyn FileSystem> = writer.clone();
        let mut entry = registry::MountPoint::new(
            id,
            path,
            "breenfs",
            Default::default(),
            registry::Backend::Fs(fs),
            root,
            Some(cover),
            Some(parent),
        );
        entry.bind = Some((writer_id, root));
        entry.custody = Some(custody);
        entry.source.try_reserve_exact(name.len()).map_err(|_| crate::fs::errno::Errno(ENOMEM))?;
        entry.source.extend_from_slice(name);
        registry::register(entry)
    })();
    if let Err(error) = published {
        // No path reached the tree yet. A refused detach leaves it claimed until reboot.
        writer.detach_staging().map_err(|e| e.0 as u64)?;
        return Err(error.0 as u64);
    }
    Ok(())
}

/// The writable BreenFS writer registered as mount `id`, if it is one.
fn system_writer(id: usize) -> Option<Arc<BreenFs<SystemWait>>> {
    let fs: Arc<dyn core::any::Any + Send + Sync> = registry::filesystem(id).ok()?;
    fs.downcast::<BreenFs<SystemWait>>().ok()
}

/// The writer behind a removed staging mount. The caller dropped its walk of
/// the mount point, which held the staging root, before `unmount`.
#[must_use]
pub struct StagingDetach(Arc<BreenFs<SystemWait>>);

impl StagingDetach {
    pub fn finish(self) -> Result<(), u64> {
        self.0.detach_staging().map_err(|e| e.0 as u64)
    }
}

/// The root of a breenfs that covers a directory, or of another filesystem
/// that mount(2) put on a disk (`FileSystem::unmountable`). Other targets fall
/// through to the caller's existing unmount behavior. A staging mount returns
/// its writer, for `StagingDetach::finish`.
pub fn unmount(target: &Target, flags: u64) -> Option<Result<Option<StagingDetach>, u64>> {
    let Target::Inode { mount, ino, .. } = target else {
        return None;
    };
    if registry::get_mount_info(mount.0)?.1 != "breenfs" && !registry::filesystem(mount.0).ok()?.unmountable()
        || registry::root_inode(mount.0)? != *ino
        || registry::stays(mount.0)
    {
        return None;
    }
    Some((|| {
        // A staging mount first (3.2): a staged node in use refuses removal,
        // even forced, since detach could not then release the tree. The
        // table's busy check follows, under the same exclusion; then detach.
        // A copy in another namespace keeps the staged tree, and any other
        // mount of the filesystem keeps that: then only this mount goes.
        if let Some(writer) = system_writer(mount.0).filter(|writer| writer.is_staging_root(*ino)) {
            if let Some(done) = registry::unmount_shared(mount.0, true, flags != 0) {
                return done.map(|()| None).map_err(|error| error.0 as u64);
            }
            writer.unpublish_staging(|| registry::unmount(mount.0, flags != 0))
                .map_err(|error| error.0 as u64)?;
            return Ok(Some(StagingDetach(writer)));
        }
        if let Some(done) = registry::unmount_shared(mount.0, false, flags != 0) {
            return done.map(|()| None).map_err(|error| error.0 as u64);
        }
        let fs = registry::filesystem(mount.0).map_err(|e| e.0 as u64)?;
        #[cfg(not(test))]
        let storage = registry::storage_of(mount.0).ok_or(EINVAL as u64)?;
        let stop = || -> Result<(), u64> {
            // A forced unmount can have taken it since it was looked up.
            if registry::get_mount_info(mount.0).is_none() {
                return Err(EINVAL as u64);
            }
            // A mount in use is refused before anything is written or stopped.
            registry::removable(mount.0, flags != 0).map_err(|e| e.0 as u64)?;
            if flags == 0 {
                fs.hold_mappings(true).map_err(|e| e.0 as u64)?;
            }
            let stopped = stop_and_remove(fs.as_ref(), mount.0, flags != 0);
            if stopped.is_err() {
                let _ = fs.hold_mappings(false);
            } else {
                // Writers that a freeze held go on, and find the mount closed.
                let _ = fs.thaw();
            }
            stopped
        };
        #[cfg(not(test))]
        let device = fs.extent().and_then(|extent| crate::block::loops::number_of(extent.disk));
        // A refused unmount must not have stopped the writes of a filesystem
        // on a loop device whose file is here.
        #[cfg(not(test))]
        crate::block::loops::without_files(storage, stop).map_err(|errno| errno as u64)??;
        // The filesystem of a loop device's file can be unmounted next.
        #[cfg(not(test))]
        if let Some(number) = device {
            drop(fs);
            crate::block::loops::wait_closed(number, crate::task::park::kill_pending);
        }
        #[cfg(test)]
        stop()?;
        Ok(None)
    })())
}

/// Stop the filesystem of its last mount `id`, and take that out of the table.
/// A freeze (fsfreeze(8)) holds through this: a refusal leaves the mount frozen.
fn stop_and_remove(fs: &dyn FileSystem, id: usize, force: bool) -> Result<(), u64> {
    // The last commit of a filesystem on a loop device waits for the one its
    // file is on, which can be frozen. That wait is here, where a kill ends it
    // with the mount as it was. If the wait comes back later, the shutdown is
    // EBUSY at its deadline.
    if fs.stacked() && fs.sync() == Err(crate::fs::errno::Errno(EINTR)) {
        return Err(EINTR as u64);
    }
    match fs.shutdown("umount", native_deadline()) {
        // umount2(2), MNT_FORCE: "could cause data loss".
        Err(error) if !force || error == crate::fs::errno::Errno(EINTR) || !fs.abandon() => return Err(error.0 as u64),
        _ => {}
    }
    if let Err(error) = registry::unmount_last(id, force) {
        // Custody, or a namespace that copied the mount since, can refuse
        // removal; keep the registered mount usable.
        fs.init_service().map_err(|e| e.0 as u64)?;
        return Err(error.0 as u64);
    }
    fs.unmounted();
    Ok(())
}

/// Ten seconds from now, for a native mount's shutdown.
#[cfg(not(test))]
fn native_deadline() -> u64 {
    let (sec, nsec) = crate::time::get_monotonic_time_ns();
    (sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(nsec as u64)
        .saturating_add(10_000_000_000)
}
#[cfg(test)]
fn native_deadline() -> u64 {
    u64::MAX
}
