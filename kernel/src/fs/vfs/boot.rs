//! Device discovery and boot consumers above the filesystem boundary.
#[cfg(not(test))]
use crate::fs::vfs::{mount as registry, probe_mount, Report};
#[cfg(test)]
use crate::statfs_support::mount as registry;
use crate::{
    block::BlockDevice,
    boot::intent::Captured,
    fs::{
        errno::Errno,
        vfs::{
            format::{detect, ExplicitMount},
            mount_table::{copy_bytes, InodeKey},
            BootMount, FileSystem, Format,
        },
    },
    syscall::errno::*,
};
#[cfg(not(test))]
use alloc::string::String;
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::fmt;
#[cfg(not(test))]
use core::fmt::Write;

pub(crate) struct MountFailure<'a> {
    source: Option<(&'a str, &'a str)>,
    reason: &'static str,
}

impl fmt::Debug for MountFailure<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, out)
    }
}

impl fmt::Display for MountFailure<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "stage=boot-mount")?;
        if let Some((guid, path)) = self.source {
            write!(out, " guid={guid} path={path}")?;
        }
        write!(out, " reason={}", self.reason)
    }
}

pub(crate) struct MountLine<'a> {
    guid: &'a str,
    path: &'a str,
    writable: bool,
    kind: &'static str,
    generation: Option<&'a str>,
    persistent_rw: bool,
    device: Box<dyn BlockDevice>,
}

/// Resolve and probe the whole set before publishing a mount or a write grant.
pub(crate) fn prepare_mounts<'a>(
    intent: Option<&'a Captured>,
    formats: &[Format],
    mut resolve: impl FnMut(&str, &str, bool) -> Result<Box<dyn BlockDevice>, &'static str>,
) -> Result<Option<Vec<MountLine<'a>>>, MountFailure<'a>> {
    let Some(intent) = intent else {
        return Ok(None);
    };
    if !intent.explicit_mounts().map_err(|reason| MountFailure {
        source: None,
        reason,
    })? {
        return Ok(None);
    }

    if intent.test_root_only() && intent.mounts().any(|(_, path, rw)| rw && path != "/") {
        return Err(MountFailure { source: None, reason: "a test boot requires read-only access to persistent data" });
    }

    let mut mounts: Vec<MountLine<'_>> = Vec::new();
    let userland = intent.userland();
    for (guid, path, writable) in intent.mounts() {
        let fail = |reason| MountFailure {
            source: Some((guid, path)),
            reason,
        };
        if path != "/" && path[1..].split('/').any(str::is_empty) {
            return Err(fail("the mount path is not canonical"));
        }
        if mounts
            .iter()
            .any(|line| (line.writable || writable) && line.guid.eq_ignore_ascii_case(guid))
        {
            return Err(fail("a writable source has more than one mount line"));
        }
        let device = resolve(guid, path, writable).map_err(fail)?;
        let format = detect(formats, device.as_ref())
            .map_err(|_| fail("the filesystem magic is unreadable"))?
            .ok_or_else(|| fail("the filesystem magic is unrecognized"))?;
        if writable && format.kind != "breenfs" {
            return Err(fail("format-3 mounts require read-only access to non-BreenFS volumes"));
        }
        mounts.push(MountLine {
            guid,
            path,
            writable,
            kind: format.kind,
            generation: userland.filter(|_| path == "/" && writable && format.kind == "breenfs"),
            persistent_rw: intent.writable_persistent_root(),
            device,
        });
    }
    // The cover for a nested mount belongs to the closest mounted ancestor.
    mounts.sort_by_key(|line| {
        (
            line.path != "/",
            line.path.bytes().filter(|&b| b == b'/').count(),
        )
    });
    Ok(Some(mounts))
}

/// Keep device-node writers off the disks of a persistent boot until shutdown,
/// so also once a volume is unmounted. An ARM64 install's volumes are whole
/// disks, with no partition type to show what they are.
pub(crate) fn keep_from_writers<'a>(devices: impl IntoIterator<Item = &'a dyn BlockDevice>) -> Result<(), Errno> {
    use crate::block::claims::{keep, Refused};
    devices.into_iter().try_for_each(|device| keep(device.extent())).map_err(|refused| Errno(match refused {
        Refused::Busy => EBUSY,
        Refused::NoMemory => ENOMEM,
    }))
}

/// The node of the disk or partition `device`, which is the source of the mounts
/// on it. A device in memory has none.
fn node_name(device: &dyn BlockDevice) -> Result<Vec<u8>, Errno> {
    #[cfg(not(test))]
    let name = crate::fs::devfs::disks::holding(device.extent()).map(|node| node.name());
    #[cfg(test)]
    let name = (device.num_blocks() != 0).then_some("test");
    let mut path = Vec::new();
    if let Some(name) = name {
        path.try_reserve_exact(5 + name.len()).map_err(|_| Errno(ENOMEM))?;
        path.extend_from_slice(b"/dev/");
        path.extend_from_slice(name.as_bytes());
    }
    Ok(path)
}

/// `probe_mount`, with the mount named after its disk.
#[cfg(not(test))]
fn mount_disk(device: Box<dyn BlockDevice>, target: BootMount<'_>) -> Result<(), Errno> {
    let source = node_name(device.as_ref())?;
    registry::set_source(&probe_mount(crate::fs::FORMATS, device, target)?, source);
    Ok(())
}

impl<'a> MountLine<'a> {
    pub(crate) fn device(&self) -> &dyn BlockDevice {
        self.device.as_ref()
    }

    pub(crate) fn point(
        &self,
        id: usize,
        cover: Option<InodeKey>,
        parent: Option<InodeKey>,
    ) -> ExplicitMount<'a> {
        let mut flags = if self.path == "/home" {
            registry::HOME_FLAGS
        } else {
            Default::default()
        };
        flags.read_only = !self.writable || (self.generation.is_some() && !self.persistent_rw);
        ExplicitMount {
            id,
            path: self.path,
            flags,
            cover,
            parent,
        }
    }

    pub(crate) fn mount(
        self,
        formats: &[Format],
        point: &ExplicitMount<'_>,
    ) -> Result<Arc<dyn FileSystem>, Errno> {
        let device = if self.writable {
            if self.device.is_read_only() {
                return Err(Errno(EROFS));
            }
            self.device
        } else {
            crate::block::read_only::device(self.device)
        };
        if let Some(generation) = self.generation {
            return mount_cutover(point, device.into(), generation, self.persistent_rw);
        }
        let format = formats
            .iter()
            .find(|format| format.kind == self.kind)
            .ok_or(Errno(ENODEV))?;
        let source = node_name(device.as_ref())?;
        let fs = (format.mount)(device, BootMount::Explicit(point))?;
        registry::set_source(&fs, source);
        Ok(fs)
    }
}

/// Attach the selected OS and the default tree’s data binds together.
fn mount_cutover(
    point: &ExplicitMount<'_>,
    device: Arc<dyn BlockDevice>,
    generation: &str,
    persistent_rw: bool,
) -> Result<Arc<dyn FileSystem>, Errno> {
    use crate::fs::{breenfs::vfs::BreenFs, vfs::NodeKind};

    let cache = crate::block::cache_kernel::system_cache();
    let name = alloc::format!("gen-{generation}");
    let disk = node_name(device.as_ref())?;
    let (writer, view, writer_id, default): (_, Arc<dyn FileSystem>, _, _) = if persistent_rw {
        let fs = BreenFs::mount_persistent_cached(device, cache, point.id, name.as_bytes())?;
        let default = fs.default_root_inode();
        (fs.clone(), fs, point.id, default)
    } else {
        // The historical cutover still uses a read-only view of the OS.
        // /root retains the writer's separate native identity.
        let id = registry::allocate_id()?;
        let fs = BreenFs::mount_writable_cached(device, cache, id, 1)?;
        let view = fs.generation_view(point.id, name.as_bytes())?;
        let default = fs.root()?;
        (fs, view, id, default)
    };
    let root = view.root()?;
    let shared = writer.lookup(default, b".breenix-shared")?;
    let mut entries = Vec::new();
    let mut entry = point.entry(view.clone())?;
    entry.source = copy_bytes(&disk)?;
    if persistent_rw {
        entry.generation = name.into_bytes();
    }
    entries.push(entry);
    let writer: Arc<dyn FileSystem> = writer;
    let bind_flags = registry::MountFlags { read_only: writer.read_only()?, ..Default::default() };
    for (path, source_parent) in [
        ("/root", default),
        ("/etc", shared),
        ("/var", shared),
        ("/opt", shared),
        ("/srv", shared),
        ("/tmp", shared),
        ("/run", shared),
    ] {
        let name = &path.as_bytes()[1..];
        let source = writer.lookup(source_parent, name)?;
        let cover = view.lookup(root, name)?;
        if writer.getattr(source)?.kind != NodeKind::Directory
            || view.getattr(cover)?.kind != NodeKind::Directory
        {
            return Err(Errno(ENOTDIR));
        }
        let id = if path == "/root" && !persistent_rw { writer_id } else { registry::allocate_id()? };
        let mut entry = registry::MountPoint::new(
            id,
            path.as_bytes().to_vec(),
            "breenfs",
            bind_flags,
            registry::Backend::Fs(writer.clone()),
            source,
            Some((point.id, cover)),
            Some((point.id, root)),
        );
        entry.source = copy_bytes(&disk)?;
        entry.bind = Some((writer_id, source));
        entry.custody = Some(writer.open(source)?);
        entries.push(entry);
    }
    registry::register_cutover(entries, writer_id)?;
    Ok(view)
}

impl ExplicitMount<'_> {
    pub(crate) fn entry(&self, fs: Arc<dyn FileSystem>) -> Result<registry::MountPoint, Errno> {
        Ok(registry::MountPoint::new(
            self.id,
            self.path.as_bytes().to_vec(),
            fs.kind()?,
            registry::MountFlags { read_only: self.flags.read_only || fs.read_only()?, ..self.flags },
            registry::Backend::Fs(fs.clone()),
            fs.root()?,
            self.cover,
            self.parent,
        ))
    }
}

/// Format a fresh, zeroed boot device using the regular BreenFS writer.
pub(crate) fn format_volatile(device: &dyn BlockDevice) -> Result<(), Errno> {
    use crate::fs::breenfs::{
        commit::{partition_blocks, Committer, DeviceStore},
        format::{Superblock, Time},
        ops::Files,
    };

    let mut seed = [0; 32];
    #[cfg(not(test))]
    crate::random::fill(&mut seed);
    #[cfg(test)]
    seed.fill(1);
    let time = Time {
        seconds: crate::time::current_unix_time() as i64,
        nanos: 0,
    };
    let sb = Superblock {
        fs_uuid: seed[..16].try_into().unwrap(),
        dirhash_key: seed[16..].try_into().unwrap(),
        generation: 1,
        slot: 1,
        total_blocks: partition_blocks(device).map_err(|_| Errno(EIO))?,
        global_reserve: 4096,
        next_root_id: 2,
        mkfs_time: time,
        commit_time: time,
        ..Superblock::default()
    };
    let mut files = Files::format(DeviceStore(device), &sb).map_err(|_| Errno(EIO))?;
    for (name, mode) in [(b"tmp".as_slice(), 0o1777), (b"run", 0o755)] {
        files.mkdir(2, name, mode, time).map_err(|_| Errno(EIO))?;
    }
    // Boot-local RAM storage uses checkpoint publication and has no journal to replay.
    files.fsync(device, &mut Committer::format(sb)).map_err(|_| Errno(EIO))?;
    Ok(())
}

pub(crate) fn mount_volatile_if_needed(
    intent: &Captured,
    device: impl FnOnce() -> Result<Arc<dyn BlockDevice>, Errno>,
) -> Result<(), Errno> {
    use crate::fs::{breenfs::vfs::BreenFs, vfs::NodeKind};

    if !intent.explicit_mounts().map_err(|_| Errno(EINVAL))? {
        return Ok(());
    }
    let root_id = registry::find_mount("/").ok_or(Errno(ENODEV))?;
    let root = registry::filesystem(root_id)?;
    let writable_system = intent.mounts().any(|(_, path, writable)| path == "/" && writable)
        && root.kind()? == "breenfs";
    if writable_system || !root.read_only()? {
        return Ok(());
    }
    let root_ino = registry::root_inode(root_id).ok_or(Errno(EIO))?;
    let cover = |name: &[u8]| {
        let ino = root.lookup(root_ino, name)?;
        if root.getattr(ino)?.kind != NodeKind::Directory {
            return Err(Errno(ENOTDIR));
        }
        Ok((root_id, ino))
    };
    let (tmp_cover, run_cover) = (cover(b"tmp")?, cover(b"run")?);

    let device = device()?;
    format_volatile(device.as_ref())?;
    let (tmp_id, run_id) = (registry::allocate_id()?, registry::allocate_id()?);
    let fs = BreenFs::mount_boot(
        device,
        crate::block::cache_kernel::system_cache(),
        tmp_id,
        "/tmp",
        true,
    )?;
    let source = fs.root()?;
    let make_entry = |id, path: &[u8], cover| {
        let ino = fs.lookup(source, &path[1..])?;
        let mut entry = registry::MountPoint::new(
            id,
            path.to_vec(),
            fs.kind()?,
            Default::default(),
            registry::Backend::Fs(fs.clone()),
            ino,
            Some(cover),
            Some((root_id, root_ino)),
        );
        entry.custody = Some(fs.open(ino)?);
        Ok::<_, Errno>(entry)
    };
    let tmp = make_entry(tmp_id, b"/tmp", tmp_cover)?;
    let run = make_entry(run_id, b"/run", run_cover)?;
    registry::register_volatile_mounts(tmp, run)
}

#[cfg(not(test))]
fn explicit_covers(path: &str) -> Result<(Option<InodeKey>, Option<InodeKey>), Errno> {
    use crate::fs::namei::{resolve, working_dir, Target};

    if path == "/" {
        return Ok((None, None));
    }
    let point = resolve(path, false).map_err(|error| Errno(error as i32))?;
    if point.path != path || point.is_mount_point() {
        return Err(Errno(EBUSY));
    }
    working_dir(&point).map_err(|error| Errno(error as i32))?;
    let Target::Inode { mount, ino, .. } = point.target else {
        return Err(Errno(ENOTDIR));
    };
    let (parent_path, _) = path.rsplit_once('/').ok_or(Errno(EINVAL))?;
    let parent = resolve(
        if parent_path.is_empty() {
            "/"
        } else {
            parent_path
        },
        true,
    )
    .map_err(|error| Errno(error as i32))?;
    let Target::Inode {
        mount: parent_mount,
        ino: parent_ino,
        ..
    } = parent.target
    else {
        return Err(Errno(ENOTDIR));
    };
    Ok((Some((mount.0, ino)), Some((parent_mount.0, parent_ino))))
}

#[cfg(not(test))]
fn mount_explicit() -> Result<(), Errno> {
    use crate::{block, boot::intent, fs::FORMATS};

    #[cfg(target_arch = "x86_64")]
    let (mut fence, mut root_role) = (block::Fence::CLOSED, 0);
    let captured = intent::captured().ok_or(Errno(EINVAL))?;
    let plan = prepare_mounts(Some(captured), FORMATS, |guid, _path, _writable| {
        #[cfg(target_arch = "x86_64")]
        {
            block::explicit_mount_device(guid, _path, _writable, &mut fence, &mut root_role)
        }
        #[cfg(target_arch = "aarch64")]
        {
            block::explicit_mount_device(guid)
        }
    })
    .map_err(|failure| {
        root_mount_receipt(None, format_args!("{failure}"));
        Errno(ENODEV)
    })?
    .ok_or(Errno(EINVAL))?;

    #[cfg(target_arch = "x86_64")]
    block::publish_mount_fence(fence, root_role).map_err(|reason| {
        root_mount_receipt(None, format_args!("stage=boot-mount-fence reason={reason}"));
        Errno(EIO)
    })?;

    keep_from_writers(plan.iter().map(MountLine::device)).inspect_err(|error| {
        root_mount_receipt(None, format_args!("stage=boot-mount-claim errno={}", error.0));
    })?;
    for line in plan {
        let (path, guid) = (line.path, line.guid);
        let mounted = (|| {
            let (cover, parent) = explicit_covers(path)?;
            let point = line.point(registry::allocate_id()?, cover, parent);
            line.mount(FORMATS, &point)
        })();
        if let Err(error) = mounted {
            root_mount_receipt(
                None,
                format_args!("stage=boot-mount path={path} guid={guid} errno={}", error.0),
            );
            return Err(error);
        }
    }
    mount_volatile_if_needed(captured, || {
        let disk = block::memory_device::MemoryDevice::new().map_err(|_| Errno(ENOMEM))?;
        let disk = Arc::try_new(disk).map_err(|_| Errno(ENOMEM))?;
        Ok(disk)
    }).inspect_err(|error| {
        root_mount_receipt(None, format_args!("stage=boot-volatile-mount errno={}", error.0));
    })
}

/// Emit one bounded record without allocating or waiting for serial ownership.
#[cfg(not(test))]
pub(crate) fn root_mount_receipt(device: Option<&dyn BlockDevice>, details: fmt::Arguments<'_>) {
    struct Line {
        bytes: [u8; 256],
        len: usize,
    }
    impl Write for Line {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            let end = self.len + text.len();
            let slot = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
            slot.copy_from_slice(text.as_bytes());
            self.len = end;
            Ok(())
        }
    }
    let mut line = Line { bytes: [0; 256], len: 0 };
    let _ = line.write_str("\n[ROOT_MOUNT_FAILURE ");
    if let Some(device) = device {
        let _ = write!(line, "device={:?}/{:x} ", device.hardware_disk(), device.identity());
    } else {
        let _ = line.write_str("device=none ");
    }
    if write!(line, "{}]\n", details).is_err() {
        // Keep the framing even when a source error exceeds the receipt's budget.
        let end = line.len.min(line.bytes.len() - 5);
        line.bytes[end..end + 5].copy_from_slice(b"...]\n");
        line.len = end + 5;
    }
    if let Ok(text) = core::str::from_utf8(&line.bytes[..line.len]) {
        #[cfg(target_arch = "x86_64")]
        crate::serial::write_str_briefly(text);
        #[cfg(target_arch = "aarch64")]
        crate::serial_aarch64::write_str_bounded(text);
    }
}

/// A request available before the root mounts (fw_cfg or the boot loader's
/// intent). The on-disk boot-target file cannot be read on a failed mount.
#[cfg(not(test))]
pub fn suite_boot_requested() -> bool {
    let mut mode = [0u8; 256];
    #[cfg(target_arch = "x86_64")]
    let fw_cfg = true;
    #[cfg(target_arch = "aarch64")]
    let fw_cfg = crate::platform_config::is_qemu();
    if fw_cfg {
        let size = crate::drivers::fw_cfg::read_file("opt/breenix/mode", &mut mode);
        if size != 0 {
            return mode.get(..size)
                .and_then(|bytes| core::str::from_utf8(bytes).ok())
                .is_some_and(|text| text.trim_end_matches('\0').trim() == "suite");
        }
    }
    crate::boot::intent::get().is_some_and(|target| target.starts_with(b"suite "))
}

#[cfg(not(test))]
pub fn mount_root() -> Result<(), Errno> {
    // Boot-lifetime: allocated here, before any mount and any suite's memory
    // reading, rather than by the boot's first BreenFS mount (DEV-357(4)(a)).
    super::path_cache::init();
    if crate::boot::intent::explicit_mounts_requested() {
        return mount_explicit();
    }
    #[cfg(target_arch = "x86_64")]
    let devices = crate::block::root_devices();
    #[cfg(target_arch = "aarch64")]
    let devices: Vec<Box<dyn BlockDevice>> = {
        use crate::block::virtio::VirtioBlockWrapper;
        let mut devices: Vec<Box<dyn BlockDevice>> = Vec::new();
        if let Some(dev) = VirtioBlockWrapper::new(0) {
            devices.push(Box::new(dev));
        } else {
            for i in 0..crate::drivers::ahci::sata_device_count() {
                if let Some(dev) = crate::drivers::ahci::get_block_device_by_index(i) {
                    devices.push(Box::new(dev));
                }
            }
        }
        devices
    };
    let mut error = Errno(ENODEV);
    if devices.is_empty() {
        root_mount_receipt(None, format_args!("stage=discovery expected=root-device found=absent"));
    }
    for device in devices {
        match mount_disk(device, BootMount::Root) {
            Ok(()) => return Ok(()),
            Err(e) => error = e,
        }
    }
    Err(error)
}

#[cfg(not(test))]
pub fn mount_home() -> Result<(), Errno> {
    #[cfg(target_arch = "x86_64")]
    let device = if crate::block::hardware_read_only() {
        crate::block::named_home()
    } else {
        crate::block::disk(3).or_else(|| crate::block::disk(1))
    };
    #[cfg(target_arch = "aarch64")]
    let device = {
        use crate::block::virtio::VirtioBlockWrapper;
        VirtioBlockWrapper::new(1)
            .map(|dev| Box::new(dev) as Box<dyn BlockDevice>)
    };
    #[cfg(all(feature = "testing", not(feature = "interactive")))]
    let device = device.or_else(|| {
        Some(Box::new(crate::block::testing_fixture::ReadOnlyFixture) as Box<dyn BlockDevice>)
    });
    let device = device.ok_or(Errno(ENODEV))?;
    // The boots that are not test boots are those of the persistent install.
    if crate::boot::intent::captured().is_some_and(|intent| !intent.test_root_only()) {
        keep_from_writers([device.as_ref()])?;
    }
    mount_disk(device, BootMount::Home)
}

/// Mount the empty ext2 volume a BreenFS test root's filesystem suite boot
/// carries after its fixtures (`block::ext2_fixture`) at /srv: the root and
/// the fixtures are BreenFS, and buffer-cache/write-through measures ext2's
/// writes (DEV-359(3)(e)). Ok(false) when the boot intent names no such
/// volume.
#[cfg(all(not(test), target_arch = "x86_64"))]
pub fn mount_ext2_fixture() -> Result<bool, Errno> {
    const PATH: &str = "/srv";
    let Some(device) = crate::block::ext2_fixture() else {
        return Ok(false);
    };
    // Probed by magic (fs_backend_boundary_structure boot_mounts_probe_by_magic);
    // the build wrote an ext2 image.
    let (cover, parent) = explicit_covers(PATH)?;
    let point = ExplicitMount { id: registry::allocate_id()?, path: PATH, flags: Default::default(), cover, parent };
    mount_disk(device, BootMount::Explicit(&point))?;
    Ok(true)
}

#[cfg(not(test))]
fn storage() -> Result<Vec<(usize, Arc<dyn FileSystem>)>, Errno> {
    let ids = super::mount::storage_mounts()?;
    let mut mounts = Vec::new();
    mounts.try_reserve_exact(ids.len()).map_err(super::mountinfo::out_of_memory)?;
    for id in ids {
        mounts.push((id, super::mount::filesystem(id)?));
    }
    Ok(mounts)
}

#[cfg(not(test))]
pub(crate) fn release_path_cache() -> bool {
    super::path_cache::release(|| {
        storage().is_ok_and(|mounts| mounts.into_iter().all(|(_, fs)| fs.release_path_pins().is_ok()))
    })
}

/// Each storage mount's in-memory caches (`FileSystem::release_caches`).
#[cfg(not(test))]
pub(crate) fn release_fs_caches() -> bool {
    storage().is_ok_and(|mounts| mounts.into_iter().all(|(_, fs)| fs.release_caches().is_ok()))
}

#[cfg(not(test))]
pub fn init_services() -> Result<(), Errno> {
    // Boot-lifetime cache threads, before any suite's memory reading
    // (DEV-359(3)(a)).
    crate::memory::file_map::start_cache_services();
    for (_, fs) in storage()? {
        fs.init_service()?;
    }
    Ok(())
}

#[cfg(not(test))]
pub fn shutdown() -> Result<(), Errno> {
    // The home mount shuts down before root, as it did before the trait move.
    let seconds_from_now = |seconds: u64| {
        let (sec, nsec) = crate::time::get_monotonic_time_ns();
        (sec as u64)
            .saturating_add(seconds)
            .saturating_mul(1_000_000_000)
            .saturating_add(nsec as u64)
    };
    let mut mounts = storage()?;
    mounts.reverse();
    // A loop mount's last commit writes the file its device is on, so a frozen
    // filesystem under one is thawed before either stops. One that is not
    // frozen refuses the thaw and stays as it was.
    for (_, fs) in &mounts {
        let _ = fs.thaw();
    }
    let stop = |id: usize, fs: &Arc<dyn FileSystem>, deadline| -> Result<(), Errno> {
        let info = super::mount::get_mount_info(id).ok_or(Errno(EIO))?;
        let name = match info.0.as_str() { "/" => "root", "/home" => "home", path => path };
        fs.requested_shutdown(name, deadline)
    };
    let mut result = Ok(());
    // Loop mounts first, each with more time than a loop device's worker waits
    // for memory (`loop_channel`). One that is not done by then has kept its
    // changes, and the filesystem with its file must not stop before it does,
    // so the shutdown is refused. The changes of one that has failed (EIO) are
    // lost already, as when it is unmounted, and do not keep the machine up,
    // nor do the mapped pages for which one has no space (ENOSPC): it has
    // committed the rest.
    for (id, fs) in mounts.iter().filter(|(_, fs)| fs.stacked()) {
        match stop(*id, fs, seconds_from_now(40)) {
            Ok(()) | Err(Errno(EIO | ENOSPC)) => {}
            Err(error) => return Err(error),
        }
    }
    let deadline = seconds_from_now(10);
    for (id, fs) in mounts.iter().filter(|(_, fs)| !fs.stacked()) {
        // Finish the other barriers under the same deadline even on failure.
        result = result.and(stop(*id, fs, deadline));
    }
    result
}

#[cfg(not(test))]
pub fn report(report: Report) -> Result<String, Errno> {
    let mut text = String::new();
    for (id, fs) in storage()? {
        let info = super::mount::get_mount_info(id).ok_or(Errno(EIO))?;
        fs.report(
            report,
            if info.0 == "/" { "root" } else { "home" },
            &mut text,
        )?;
    }
    Ok(text)
}

/// Counter transport used by failure observations, without backend state locks.
#[cfg(not(test))]
pub fn mutation_costs() -> Result<String, Errno> {
    use core::fmt::Write;
    let mut text = String::new();
    text.try_reserve(192).map_err(|_| Errno(ENOMEM))?;
    let (hits, misses, invalidations, view_invalidations) = super::path_cache::counters();
    writeln!(text, "path_cache hits={hits} misses={misses} invalidations={invalidations} view_invalidations={view_invalidations}")
        .map_err(|_| Errno(EIO))?;
    #[cfg(feature = "profile")]
    {
        let [name, attrs, replace, touch] = super::path_cache::invalidation_sites();
        writeln!(text, "path_invalidations name={name} attrs={attrs} replace={replace} touch={touch}")
            .map_err(|_| Errno(EIO))?;
        let (cache_only, cache_only_ns, walked, walked_ns) = crate::syscall::fs::stat_measurement::stat_counters();
        writeln!(text, "path_stat cache_only={cache_only} cache_only_ns={cache_only_ns} walked={walked} walked_ns={walked_ns}")
            .map_err(|_| Errno(EIO))?;
    }
    for (id, fs) in storage()? {
        let info = super::mount::get_mount_info(id).ok_or(Errno(EIO))?;
        let name = match info.0.as_str() {
            "/" => "root",
            "/home" => "home",
            path => path,
        };
        fs.mutation_costs(name, &mut text)?;
    }
    Ok(text)
}

/// Configuration reads retain the resolved VNode and use only filesystem ops.
#[cfg(not(test))]
pub fn read_config(path: &str, max: usize) -> Result<Vec<u8>, Errno> {
    let (_, _, node, _) = crate::fs::namei::resolve_file(path).map_err(|e| Errno(e as i32))?;
    read_config_node(&node, max)
}

#[cfg(not(test))]
pub fn read_config_node(node: &super::VNode, max: usize) -> Result<Vec<u8>, Errno> {
    let attrs = node.filesystem.getattr(node.ino)?;
    if attrs.kind == super::NodeKind::Directory {
        return Err(Errno(EISDIR));
    }
    if attrs.kind != super::NodeKind::Regular {
        return Err(Errno(EINVAL));
    }
    if attrs.size > max as u64 {
        return Err(Errno(EFBIG));
    }
    let size = attrs.size as usize;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|_| Errno(ENOMEM))?;
    bytes.resize(size, 0);
    let mut at = 0;
    while at < size {
        let read = node.filesystem.read(node, at as u64, &mut bytes[at..])?;
        if read == 0 {
            return Err(Errno(EIO));
        }
        at += read;
    }
    Ok(bytes)
}

/// Retain the mounted root backend without holding the table during I/O.
#[cfg(not(test))]
pub fn root_filesystem() -> Result<Arc<dyn FileSystem>, Errno> {
    let id = super::mount::find_mount("/").ok_or(Errno(ENODEV))?;
    super::mount::filesystem(id)
}

/// Boot diagnostics name the backend retained by the mounted root.
#[cfg(not(test))]
pub fn root_kind() -> &'static str {
    root_filesystem().and_then(|fs| fs.kind()).unwrap_or("unmounted")
}
