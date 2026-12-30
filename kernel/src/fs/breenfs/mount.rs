//! Explicit disk mounts.
//!
//! `mount_root_volume` also builds in tools/vfs-host-tests.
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
    vfs::{mount as registry, mount_ops::cover, mount_table::copy_bytes, MountFlags},
};
#[cfg(test)]
use crate::statfs_support::mount as registry;
use crate::fs::vfs::{mount_table::InodeKey, FileSystem};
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
        copy_bytes(&point.path).map_err(|e| e.0 as u64)?,
        "breenfs",
        MountFlags {
            read_only: fs.read_only().map_err(|e| e.0 as u64)?,
            ..options
        },
        registry::Backend::Fs(fs.clone()),
        root,
        Some(cover),
        Some(parent),
    )
    .map_err(|e| e.0 as u64)?;
    entry.space = cred.space;
    entry.source = source;
    entry.custody = Some(Arc::try_new(point).map_err(|_| ENOMEM as u64)?);
    // Publish after validating the source, recovery state and mount point.
    // Start before publication: a visible writable mount can receive fsync.
    fs.init_service().map_err(|e| e.0 as u64)?;
    if let Err(error) = registry::register_disk(entry) {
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
        )?;
        entry.bind = Some((writer_id, root));
        entry.staged = true;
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
    let fs = registry::filesystem(id).ok()?;
    let fs: Arc<dyn core::any::Any + Send + Sync> = (*fs).clone();
    fs.downcast::<BreenFs<SystemWait>>().ok()
}

