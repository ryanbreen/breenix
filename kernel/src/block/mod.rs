//! Block Device Abstraction Layer
//!
//! Provides a generic interface for block devices, allowing filesystems to work
//! with different underlying storage implementations (VirtIO, AHCI, etc.) through
//! a common trait.

use core::fmt;
use core::ops::Range;

pub mod bytes;
pub mod cache;
pub mod cache_kernel;
pub mod cache_report;
pub mod claims;
pub(crate) mod held;
pub mod loop_abi;
pub mod loop_channel;
pub mod loop_file;
pub mod loops;
pub(crate) mod mount_device;
pub mod stacked;
pub mod stats;
pub mod table;
pub mod topology;
pub mod whole;

pub(crate) mod read_only;
mod boot_mount;
pub(crate) mod memory_device;

#[cfg(all(target_arch = "x86_64", feature = "block_fence_inject"))]
pub mod fence_fault;
pub mod gpt;
#[cfg(target_arch = "x86_64")]
pub mod install;
#[cfg(target_arch = "x86_64")]
pub mod nvme;
pub mod partition;
#[cfg(target_arch = "x86_64")]
pub mod ramdisk;
pub mod virtio;
pub mod write_behind;
pub mod read_failure;
use read_failure::VirtioReadFailure;
#[cfg(all(feature = "testing", not(feature = "interactive")))]
pub mod testing_fixture;

mod write_policy;
pub use write_policy::{hardware_read_only, hardware_disk_read_only, hardware_write_allowed, HardwareDisk};
#[cfg(target_arch = "x86_64")]
pub use write_policy::{fence, fence_seal, init_hardware_policy, Fence, Opening};
#[cfg(target_arch = "x86_64")]
use write_policy::{fence_add, fence_clear};

/// Which partition of the installed disk this boot's root is (docs/metal/README.md, "Boot intents and root
/// selection"): not chosen yet, the test root, or the persistent install's system partition.
#[cfg(target_arch = "x86_64")]
static ROOT_ROLE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
#[cfg(target_arch = "x86_64")]
const ROLE_TEST_ROOT: u8 = 1;
#[cfg(target_arch = "x86_64")]
const ROLE_SYSTEM: u8 = 2;

#[cfg(target_arch = "x86_64")]
static FIXTURE_DEVICES: spin::Once<alloc::vec::Vec<partition::Partition>> = spin::Once::new();
#[cfg(target_arch = "x86_64")]
static EXT2_FIXTURE: spin::Once<partition::Partition> = spin::Once::new();

/// Prefer a supplied bootloader RAM disk; on physical x86 otherwise mount exactly the partition the boot intent
/// names, and refuse any other hardware root (issue #1702).
#[cfg(target_arch = "x86_64")]
pub fn root_devices() -> alloc::vec::Vec<alloc::boxed::Box<dyn BlockDevice>> {
    let mut roots = alloc::vec::Vec::new();
    roots.try_reserve_exact(1).expect("boot: root device list");
    match ramdisk::device() {
        Some(device) => roots.push(device),
        None if hardware_read_only() => roots.extend(named_root()),
        None => return devices(),
    }
    roots
}

/// Whether root was taken from the test root partition the delivery stub installed.
#[cfg(target_arch = "x86_64")]
pub fn root_on_installed_disk() -> bool {
    ROOT_ROLE.load(core::sync::atomic::Ordering::Acquire) == ROLE_TEST_ROOT
}

/// Whether root was taken from the persistent install's system partition.
#[cfg(target_arch = "x86_64")]
pub fn root_on_system_partition() -> bool {
    ROOT_ROLE.load(core::sync::atomic::Ordering::Acquire) == ROLE_SYSTEM
}

/// The one partition on the attached hardware disks whose unique GUID is `text`, of one of `types`, as a block
/// device without the read-only barrier (the fence guards it), with its table entry and disk.
#[cfg(target_arch = "x86_64")]
fn named_partition(
    text: &str,
    types: &[gpt::Guid],
) -> Result<(partition::Partition, gpt::Partition, HardwareDisk), &'static str> {
    boot_mount::find_partition(discovered().map_err(|_| "no memory for storage devices")?, text, types)
}

/// Resolve a format-3 partition and retain its grant in an unpublished fence.
#[cfg(target_arch = "x86_64")]
pub(crate) fn explicit_mount_device(
    guid: &str,
    path: &str,
    writable: bool,
    fence: &mut Fence,
    root_role: &mut u8,
) -> Result<alloc::boxed::Box<dyn BlockDevice>, &'static str> {
    let types = if path == "/" && crate::boot::intent::test_root_only() {
        &[gpt::TEST_ROOT_TYPE]
    } else {
        boot_mount::partition_types(path)
    };
    let (mut device, entry, hardware) = named_partition(guid, types)?;
    if path == "/" {
        let test_root = entry.type_guid == gpt::TEST_ROOT_TYPE;
        if test_root {
            report_root_record(&mut device)?;
        }
        *root_role = if test_root { ROLE_TEST_ROOT } else { ROLE_SYSTEM };
    }
    let device = alloc::boxed::Box::try_new(device).map_err(|_| "no memory for the boot partition")?;
    boot_mount::grant_write(fence, hardware, &entry, writable)?;
    Ok(device)
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn publish_mount_fence(fence: Fence, root_role: u8) -> Result<(), &'static str> {
    write_policy::publish_mount_fence(fence)?;
    ROOT_ROLE.store(root_role, core::sync::atomic::Ordering::Release);
    Ok(())
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn explicit_mount_device(
    guid: &str,
) -> Result<alloc::boxed::Box<dyn BlockDevice>, &'static str> {
    use alloc::boxed::Box;
    let mut disks: alloc::vec::Vec<Box<dyn BlockDevice>> = alloc::vec::Vec::new();
    let indices = 0..crate::drivers::virtio::block_mmio::MAX_BLOCK_DEVICES;
    disks.try_reserve_exact(indices.len()).map_err(|_| "no memory for storage devices")?;
    for device in indices.filter_map(virtio::VirtioBlockWrapper::new) {
        disks.push(Box::try_new(device).map_err(|_| "no memory for a storage device")?);
    }
    boot_mount::find_filesystem(disks, crate::fs::FORMATS, guid)
}

/// Reopen a writable provisioning volume from the captured boot plan. On x86
/// this returns a partition view guarded by the existing sealed write fence.
pub(crate) fn provisioning_device(path: &str) -> Result<alloc::boxed::Box<dyn BlockDevice>, &'static str> {
    let intent = crate::boot::intent::captured().ok_or("missing migration intent")?;
    if intent.explicit_mounts() != Ok(true)
        || !matches!(crate::boot::intent::get(), Some(b"persistent-migrate\n" | b"persistent-install\n"))
        || !matches!(path, "/migrate/system" | "/migrate/home")
    {
        return Err("not a migration volume");
    }
    let (guid, _, _) = intent.mounts().find(|&(_, target, writable)| target == path && writable)
        .ok_or("migration volume is missing from boot intent")?;
    #[cfg(target_arch = "x86_64")]
    {
        let (device, _, _) = named_partition(guid, boot_mount::partition_types(path))?;
        Ok(alloc::boxed::Box::try_new(device).map_err(|_| "no memory for the provisioning device")?)
    }
    #[cfg(target_arch = "aarch64")]
    explicit_mount_device(guid)
}

/// The root the boot intent names: the test root (a test boot, or an install's migration) or the system partition
/// (a persistent boot), with the fence opened for its range alone.
#[cfg(target_arch = "x86_64")]
fn named_root() -> Option<alloc::boxed::Box<dyn BlockDevice>> {
    let Some(text) = crate::boot::intent::root_partition() else {
        let why = crate::boot::intent::refused().unwrap_or("the boot intent names no root partition");
        log::warn!("[storage] root refused: {}", why);
        return None;
    };
    let allowed: &[_] = if crate::boot::intent::test_root_only() { &[gpt::TEST_ROOT_TYPE] }
        else { &[gpt::TEST_ROOT_TYPE, gpt::SYSTEM_TYPE] };
    let (mut device, entry, hardware) = match named_partition(text, allowed) {
        Ok(found) => found,
        Err(why) => {
            log::warn!("[storage] root refused: {}", why);
            return None;
        }
    };
    let test_root = entry.type_guid == gpt::TEST_ROOT_TYPE;
    log::info!(
        "[storage] root partition: {} {} LBA {}-{} on {}",
        if test_root { "test root" } else { "system" },
        text,
        entry.first,
        entry.last,
        hardware
    );
    let full_partition = device.clone();
    if test_root {
        if let Err(why) = report_root_record(&mut device) {
            log::warn!("[storage] root refused: {}", why);
            return None;
        }
    }
    let (fixtures, ext2) = match test_root_fixtures(&full_partition, device.num_blocks(), test_root) {
        Ok(fixtures) => fixtures,
        Err(why) => {
            log::warn!("[storage] root refused: {}", why);
            return None;
        }
    };
    let device = match alloc::boxed::Box::try_new(device) {
        Ok(device) => device,
        Err(_) => {
            log::warn!("[storage] root refused: no memory for the root device");
            return None;
        }
    };
    if let Err(why) = fence_add(hardware, entry.first, entry.last) {
        log::warn!("[storage] root refused: {}", why);
        return None;
    }
    if test_root {
        if !fixtures.is_empty() {
            FIXTURE_DEVICES.call_once(|| fixtures);
        }
        if let Some(ext2) = ext2 {
            EXT2_FIXTURE.call_once(|| ext2);
        }
        log::info!("[block] hardware disk writes granted: the root the storage lane installed");
    }
    ROOT_ROLE.store(if test_root { ROLE_TEST_ROOT } else { ROLE_SYSTEM }, core::sync::atomic::Ordering::Release);
    Some(device)
}

/// A fixture intent only binds to a named GPT test root. The root view was
/// narrowed to its installed image while this view still spans the partition.
#[cfg(target_arch = "x86_64")]
fn test_root_fixtures(
    partition: &partition::Partition,
    root_sectors: u64,
    test_root: bool,
) -> Result<(alloc::vec::Vec<partition::Partition>, Option<partition::Partition>), &'static str> {
    let intent = crate::boot::intent::captured().ok_or("the boot intent is missing")?;
    let sector = install::SECTOR as u64;
    let partition_bytes = if test_root {
        partition.num_blocks().checked_mul(sector).ok_or("test root size overflow")?
    } else {
        0
    };
    let root_bytes = if test_root {
        root_sectors.checked_mul(sector).ok_or("root size overflow")?
    } else {
        0
    };
    let slices = intent.fixture_slices(root_bytes, partition_bytes)?;
    let mut fixtures = alloc::vec::Vec::new();
    fixtures.try_reserve_exact(slices.len()).map_err(|_| "no memory for the root fixtures")?;
    for slice in slices {
        fixtures.push(partition.slice(slice.offset / sector, slice.length / sector)?);
    }
    let ext2 = match intent.ext2_fixture(partition_bytes)? {
        Some(slice) => Some(partition.slice(slice.offset / sector, slice.length / sector)?),
        None => None,
    };
    Ok((fixtures, ext2))
}

/// The empty ext2 volume a BreenFS test root's filesystem suite boot carries
/// after its fixtures (DEV-359(3)(e)), for `vfs::mount_ext2_fixture`. It is
/// not one of `devices()`: no fixture probe or disk index sees it.
#[cfg(target_arch = "x86_64")]
pub fn ext2_fixture() -> Option<alloc::boxed::Box<dyn BlockDevice>> {
    let device = EXT2_FIXTURE.get()?.clone();
    Some(alloc::boxed::Box::try_new(device).ok()?)
}

/// The storage record in the test root partition's first sector, which the delivery stub wrote last.
#[cfg(target_arch = "x86_64")]
fn report_root_record(device: &mut partition::Partition) -> Result<(), &'static str> {
    let mut first = [0; install::SECTOR];
    let install::Record::Root { boot, bytes, sha256 } = install::root_record(device, &mut first)? else {
        return Err("the test root holds no valid root record");
    };
    log::info!("[storage] root record: installed by boot {}, {} bytes, sha256 {}", boot, bytes, install::hex(&sha256));
    match install::matches(device, bytes, &sha256) {
        Ok(true) => log::info!("[storage] root image matches its install record"),
        Ok(false) => log::info!("[storage] root image differs from its install record: written since"),
        Err(why) => return Err(why),
    }
    // The stage replaces a prefix of this GPT partition. The filesystem's
    // mirror and I/O bounds follow that installed image.
    device.limit_to(bytes / install::SECTOR as u64)
}

/// Whether the boot intent names a home partition.
#[cfg(target_arch = "x86_64")]
pub fn home_named() -> bool {
    crate::boot::intent::home_partition().is_some()
}

/// The home the boot intent names: the home partition beside the system root (a persistent boot), or the system
/// partition beside the test root (an install's migration, which fills it). Any other pairing is refused.
#[cfg(target_arch = "x86_64")]
pub fn named_home() -> Option<alloc::boxed::Box<dyn BlockDevice>> {
    let text = crate::boot::intent::home_partition()?;
    let wanted = match ROOT_ROLE.load(core::sync::atomic::Ordering::Acquire) {
        ROLE_SYSTEM => gpt::HOME_TYPE,
        ROLE_TEST_ROOT if crate::boot::intent::get() == Some(b"persistent-install\n") => gpt::SYSTEM_TYPE,
        _ => {
            log::warn!("[storage] home refused: no partition root was chosen");
            return None;
        }
    };
    if Some(text) == crate::boot::intent::root_partition() {
        log::warn!("[storage] home refused: it names the root partition");
        return None;
    }
    let (device, entry, hardware) = match named_partition(text, &[wanted]) {
        Ok(found) => found,
        Err(why) => {
            log::warn!("[storage] home refused: {}", why);
            return None;
        }
    };
    log::info!(
        "[storage] home partition: {} {} LBA {}-{} on {}",
        if wanted == gpt::HOME_TYPE { "home" } else { "system" },
        text,
        entry.first,
        entry.last,
        hardware
    );
    let device = match alloc::boxed::Box::try_new(device) {
        Ok(device) => device,
        Err(_) => {
            log::warn!("[storage] home refused: no memory for the home device");
            return None;
        }
    };
    if let Err(why) = fence_add(hardware, entry.first, entry.last) {
        log::warn!("[storage] home refused: {}", why);
        return None;
    }
    Some(device)
}

/// Before root mounts: when the RAM disk's first sector asks for a recovery install, copy the RAM disk into the
/// test root partition the request names, read it back, and close the fence again. A request that names no
/// partition is refused: this layout has no whole-disk root.
#[cfg(target_arch = "x86_64")]
pub fn install_requested_root() {
    if crate::boot::intent::explicit_mounts_requested() {
        return;
    }
    let Some(ram) = ramdisk::device() else { return };
    let mut first = [0u8; install::SECTOR];
    if ram.read_block(0, &mut first).is_err() {
        return;
    }
    let Some(install::Record::Install { boot, partition }) = install::Record::parse(&first) else { return };
    let Some(partition) = partition else {
        log::warn!("[storage] install refused: the request names no partition");
        return;
    };
    let (target, entry, hardware) = match named_partition(partition, &[gpt::TEST_ROOT_TYPE]) {
        Ok(found) => found,
        Err(why) => {
            log::warn!("[storage] install refused: {}", why);
            return;
        }
    };
    if let Err(why) = fence_add(hardware, entry.first, entry.last) {
        log::warn!("[storage] install refused: {}", why);
        return;
    }
    let bytes = ram.num_blocks() * install::SECTOR as u64;
    log::info!("[storage] install requested by boot {}: {} bytes onto the test root partition", boot, bytes);
    let started = crate::time::get_monotonic_time();
    // The fence holds the partition's range for the copy and is cleared once writing ends.
    let result = install::install(&*ram, &target, boot, &mut |granted| {
        if !granted {
            fence_clear();
        }
    });
    let elapsed = crate::time::get_monotonic_time().saturating_sub(started);
    match result {
        Ok(done) => {
            log::info!("[storage] wrote {} bytes to the test root partition from its first sector", done.bytes);
            match done.verified {
                Ok(()) => log::info!(
                    "[storage] read back identical: {} bytes, sha256 after the record sector {} ({} ms)",
                    done.bytes,
                    install::hex(&done.sha256),
                    elapsed
                ),
                Err(why) => log::warn!("[storage] read back failed: {} bytes, {}", done.bytes, why),
            }
        }
        Err(why) => log::warn!("[storage] install failed: {}", why),
    }
    fence_clear();
}

/// The x86 disks the drivers attached, in backend order: VirtIO block
/// devices, AHCI SATA disks, then NVMe namespaces, without the physical-boot
/// write barrier.
#[cfg(target_arch = "x86_64")]
fn discovered() -> Result<alloc::vec::Vec<alloc::boxed::Box<dyn BlockDevice>>, BlockError> {
    use alloc::{boxed::Box, vec::Vec};
    let mut devices: Vec<Box<dyn BlockDevice>> = Vec::new();
    let mut add = |device: Box<dyn BlockDevice>| {
        devices.try_reserve(1).map_err(|_| BlockError::IoError)?;
        devices.push(device);
        Ok::<(), BlockError>(())
    };
    let mut index = 0;
    while let Some(device) = virtio::VirtioBlockWrapper::new(index) {
        add(Box::try_new(device).map_err(|_| BlockError::IoError)?)?;
        index += 1;
    }
    for index in 0..crate::drivers::ahci::sata_device_count() {
        if let Some(device) = crate::drivers::ahci::get_block_device_by_index(index) {
            add(Box::try_new(device).map_err(|_| BlockError::IoError)?)?;
        }
    }
    for index in 0..crate::drivers::nvme::controller_count() {
        if let Some(device) = nvme::NvmeBlockDevice::new(index) {
            add(Box::try_new(device).map_err(|_| BlockError::IoError)?)?;
        }
    }
    Ok(devices)
}

/// Enumerate usable x86 disks in backend order: VirtIO block devices, AHCI
/// SATA disks, then NVMe namespaces. Consumers identify disk contents,
/// rather than relying on PCI slots or a fixed index shared across transports.
#[cfg(target_arch = "x86_64")]
pub fn devices() -> alloc::vec::Vec<alloc::boxed::Box<dyn BlockDevice>> {
    try_devices().unwrap_or_else(|error| {
        log::warn!("[storage] device discovery failed: {}", error);
        alloc::vec::Vec::new()
    })
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn try_devices() -> Result<alloc::vec::Vec<alloc::boxed::Box<dyn BlockDevice>>, BlockError> {
    enumerate(false)
}

/// The same disks, in the same order, for a node that root opens for writing: the disk that the write fence names
/// comes without the read-only barrier. The fence, not the device, keeps its writes in the node's sectors (`Opening`).
#[cfg(target_arch = "x86_64")]
pub(crate) fn devices_to_write() -> Result<alloc::vec::Vec<alloc::boxed::Box<dyn BlockDevice>>, BlockError> {
    enumerate(true)
}

#[cfg(target_arch = "x86_64")]
fn enumerate(to_write: bool) -> Result<alloc::vec::Vec<alloc::boxed::Box<dyn BlockDevice>>, BlockError> {
    use alloc::boxed::Box;
    let mut devices = discovered()?;
    if !hardware_read_only() {
        return Ok(devices);
    }
    let fixtures = FIXTURE_DEVICES.get().map_or(&[][..], |fixtures| fixtures.as_slice());
    let mut protected = alloc::vec::Vec::new();
    protected.try_reserve_exact(devices.len() + fixtures.len()).map_err(|_| BlockError::IoError)?;
    for device in devices.drain(..) {
        let fenced = to_write && device.hardware_disk().is_some_and(|disk| !hardware_disk_read_only(disk));
        protected.push(if fenced { device } else { read_only::try_device(device)? });
    }
    // In the four-disk fixture the first volume is read-only. A single
    // scratch volume uses the test-root write grant.
    for (index, fixture) in fixtures.iter().enumerate() {
        let device = Box::try_new(fixture.clone()).map_err(|_| BlockError::IoError)?;
        if index == 0 && fixtures.len() > 1 {
            protected.push(read_only::try_device(device)?);
        } else {
            protected.push(device);
        }
    }
    Ok(protected)
}

/// The x86-64 disk at `index` in `devices()` order.
///
/// The x86 launcher attaches every hardware profile's disks to one kind of
/// controller in a fixed order (0 = UEFI boot image, 1 = test binaries,
/// 2 = ext2 root, 3 = optional home disk), so the index names the same disk
/// whichever controller carries it. The root and test disks are found by
/// content through `devices()`; the home disk is an ext2 filesystem like the
/// root, so it is found by its place in that order.
#[cfg(target_arch = "x86_64")]
pub fn disk(index: usize) -> Option<alloc::boxed::Box<dyn BlockDevice>> {
    devices().into_iter().nth(index)
}

/// A write a device started and has not been waited for
/// (`BlockDevice::start_write`); only that device's `finish_write` ends it.
/// The first three fields are the device's own: a virtio chain's slot,
/// completion token and admission record.
#[must_use]
#[derive(Debug)]
pub struct WriteTicket {
    pub slot: usize,
    pub token: u64,
    pub record: usize,
    /// The write's length.
    pub bytes: usize,
}

/// Generic block device interface
///
/// This trait provides a uniform interface for block-based storage devices.
/// Block sizes are device-specific (typically 512 bytes for raw sectors,
/// but filesystems may use 1024, 2048, or 4096 byte blocks).
#[allow(dead_code)] // Part of public block device API, will be used by ext2 filesystem
pub trait BlockDevice: Send + Sync {
    /// Whether the backing device refuses writes.
    fn is_read_only(&self) -> bool { false }

    /// Whether the sectors are a file on another filesystem (a loop device),
    /// so that a request here waits for that filesystem, which must not wait
    /// for this device in turn (docs/devices/loop-devices.md, "What may wait
    /// for what").
    fn stacked(&self) -> bool { false }
    /// Hardware backend used for a device-specific write grant.
    fn hardware_disk(&self) -> Option<HardwareDisk> { None }

    /// Stable allocation-quarantine identity, retained by operation-local wrappers.
    fn identity(&self) -> usize { self as *const Self as *const () as usize }

    /// The sectors of which disk this device covers (`claims`): a whole disk
    /// unless the device is a partition.
    fn extent(&self) -> claims::Extent {
        claims::Extent { disk: self.identity(), first: 0, sectors: self.num_blocks() }
    }

    /// Read a block into the provided buffer
    ///
    /// # Arguments
    /// * `block_num` - The block number to read (0-indexed)
    /// * `buf` - Buffer to read into (must be at least `block_size()` bytes)
    ///
    /// # Errors
    /// Returns `BlockError::OutOfBounds` if block_num >= num_blocks()
    /// Returns `BlockError::IoError` if the read operation fails
    fn read_block(&self, block_num: u64, buf: &mut [u8]) -> Result<(), BlockError>;

    /// Read a sector for a prepared read-modify-write. A caching adapter
    /// must not require a new snapshot after the caller has started writing.
    fn read_block_for_update(&self, block_num: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.read_block(block_num, buf)
    }

    /// Read consecutive blocks into the provided buffer.
    ///
    /// The default implementation preserves compatibility for simple block
    /// devices. Drivers with native multi-block commands should override this
    /// to avoid issuing one hardware command per sector.
    fn read_blocks(
        &self,
        start_block: u64,
        block_count: usize,
        buf: &mut [u8],
    ) -> Result<(), BlockError> {
        let block_size = self.block_size();
        if buf.len() < block_count.saturating_mul(block_size) {
            return Err(BlockError::IoError);
        }

        for i in 0..block_count {
            self.read_block(
                start_block + i as u64,
                &mut buf[i * block_size..(i + 1) * block_size],
            )?;
        }

        Ok(())
    }

    /// Write a block from the provided buffer
    ///
    /// # Arguments
    /// * `block_num` - The block number to write (0-indexed)
    /// * `buf` - Buffer to write from (must be at least `block_size()` bytes)
    ///
    /// # Errors
    /// Returns `BlockError::OutOfBounds` if block_num >= num_blocks()
    /// Returns `BlockError::IoError` if the write operation fails
    fn write_block(&self, block_num: u64, buf: &[u8]) -> Result<(), BlockError>;


    /// Write consecutive blocks, using one command per sector unless the
    /// backend supplies a native multi-block implementation.
    fn write_blocks(&self, start_block: u64, block_count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let block_size = self.block_size();
        let byte_count = block_count.checked_mul(block_size).ok_or(BlockError::IoError)?;
        if buf.len() < byte_count { return Err(BlockError::IoError); }
        for i in 0..block_count {
            self.write_block(start_block + i as u64, &buf[i * block_size..(i + 1) * block_size])?;
        }
        Ok(())
    }

    /// `write_blocks` of a filesystem that says what the blocks are to it. A
    /// device that holds writes back orders them by that, and one that does not
    /// writes them now.
    fn write_as(&self, role: write_behind::Role, start_block: u64, block_count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let _ = role;
        self.write_blocks(start_block, block_count, buf)
    }

    /// What one block counts for in the cache's hits and misses. A filesystem
    /// whose blocks are several of its disk's counts in the disk's.
    fn cache_units(&self) -> usize { 1 }

    /// Whether a write can stay in memory until a flush, or for some seconds.
    fn holds_back(&self) -> bool { false }

    /// Set the bits of `map`, a filesystem's bitmap from block `start_block` on, that
    /// were cleared, and that a loss of power could still set again.
    fn keep_freed(&self, start_block: u64, map: &mut [u8]) { let _ = (start_block, map); }

    /// An error for blocks that a filesystem is made of itself, which no file has: they
    /// are damage where one is given out, given back, or written for a file.
    fn check_place(&self, start_block: u64, block_count: usize) -> Result<(), BlockError> {
        let _ = (start_block, block_count);
        Ok(())
    }

    /// Largest whole-sector write that `write_blocks` issues in one command.
    /// Return 0 to keep the caller on the sector path.
    fn max_single_write_bytes(&self) -> usize { 0 }

    /// Consecutive bytes that can keep multiple preallocated write chains in
    /// flight in one call, or zero for the default buffered write path.
    fn max_write_window_bytes(&self) -> usize { 0 }

    /// Start writing `buf`, whole blocks of at most `max_single_write_bytes`,
    /// at `start_block`, returning before the device completes it when the
    /// device can (virtio 1.2 5.2.6: a driver may keep several requests
    /// outstanding, which the device completes in its own order). `buf` is not
    /// read after the call returns. A ticket must go to `finish_write`;
    /// no ticket means the write already completed, as the default, which
    /// writes synchronously.
    fn start_write(&self, start_block: u64, buf: &[u8]) -> Result<Option<WriteTicket>, BlockError> {
        let size = self.block_size();
        if size == 0 || buf.len() % size != 0 { return Err(BlockError::IoError); }
        self.write_blocks(start_block, buf.len() / size, buf).map(|()| None)
    }

    /// Wait for a write `start_write` started and give back what it holds on
    /// the device; the write's result.
    fn finish_write(&self, ticket: WriteTicket) -> Result<(), BlockError> {
        let _ = ticket;
        Err(BlockError::IoError)
    }

    /// Largest write `start_write` leaves on the device after it returns; 0
    /// when it writes synchronously (the default), so a caller keeps its own
    /// windowed writes instead of splitting them into started chains.
    fn max_started_write_bytes(&self) -> usize { 0 }

    /// Tell the device that `count` blocks from `start` hold no data it must
    /// keep (blkdiscard(8)). No Breenix driver sends a discard command yet,
    /// so each device answers with this default, `Unsupported`.
    fn discard(&self, start: u64, count: u64) -> Result<(), BlockError> {
        let _ = (start, count);
        Err(BlockError::Unsupported)
    }

    /// How the disk likes to be written, as it says. A partition gives its disk's.
    fn topology(&self) -> topology::Topology { topology::Topology::plain(self.block_size() as u32) }

    /// The names the disk gives itself, if its driver is told any.
    fn names(&self) -> Option<topology::Names> { None }

    /// Get the block size in bytes
    ///
    /// This is the native block size for this device. For raw sector devices,
    /// this is typically 512 bytes. Filesystems may use larger block sizes
    /// (1024, 2048, 4096) and perform multiple sector reads/writes as needed.
    fn block_size(&self) -> usize;

    /// Get the total number of blocks on the device
    fn num_blocks(&self) -> u64;

    /// Flush any cached writes to persistent storage
    ///
    /// This ensures all pending writes are committed to the physical device.
    /// Implementations that don't cache writes may return Ok(()) immediately.
    fn flush(&self) -> Result<(), BlockError>;

    /// `flush` for the holder of `blocks` of a device that others share, such as
    /// one partition of a disk. It fails if completed writes to them may be gone
    /// since `known`, which is what `hold` gave the holder. So each holder is told
    /// of its losses, whichever flushes first, until it opens the blocks again,
    /// and of no other's.
    fn flush_since(&self, known: u32, blocks: Range<u64>) -> Result<(), BlockError> {
        let _ = (known, blocks);
        self.flush()
    }

    /// Begin to hold `blocks`: the losses of completed writes that the holder does
    /// not have to be told of. A device that loses none has the default.
    fn hold(&self, blocks: Range<u64>) -> u32 {
        let _ = blocks;
        0
    }

    /// The end of one `hold` of the same `blocks`. It frees no memory and takes
    /// only the device's own lock, as a descriptor may close with others held.
    fn release(&self, blocks: Range<u64>) {
        let _ = blocks;
    }
}

/// Errors that can occur during block device operations
#[allow(dead_code)] // Part of public block device API, will be used by ext2 filesystem
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    /// The filesystem has no free block for data or addressing.
    NoSpace,
    /// The file behind a loop device got no block for the write. A filesystem on
    /// the device has free blocks all the same, so to it this is a failed write.
    BackingFull,
    /// A fallible filesystem buffer allocation failed.
    OutOfMemory,
    /// I/O error occurred during operation
    IoError,
    /// A kill of the calling thread ended the request before it finished, at a
    /// wait for its turn or before one: this is not an answer from the device.
    KillClaimed,
    /// The ARM driver receipt, captured before request state is cleared.
    VirtioRead(VirtioReadFailure),
    /// The AHCI read phase and reason, including refusals before submission.
    AhciRead(read_failure::AhciReadError),
    /// Block number is out of bounds
    OutOfBounds,
    /// Device is not ready or not responding
    DeviceNotReady,
    /// Operation timed out
    Timeout,
    /// Deferred allocation metadata could not be published; inode links must not be published.
    MetadataPublishFailed,
    /// The device does not do this kind of request (a discard, `BlockDevice::discard`).
    Unsupported,
}

impl fmt::Display for BlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BlockError::NoSpace => write!(f, "no space left"),
            BlockError::BackingFull => write!(f, "no space left for the device's file"),
            BlockError::OutOfMemory => write!(f, "out of memory"),
            BlockError::IoError => write!(f, "I/O error"),
            BlockError::KillClaimed => write!(f, "request ended by a kill of its thread"),
            BlockError::VirtioRead(failure) => failure.fmt(f),
            BlockError::AhciRead(error) => error.fmt(f),
            BlockError::OutOfBounds => write!(f, "block number out of bounds"),
            BlockError::DeviceNotReady => write!(f, "device not ready"),
            BlockError::Timeout => write!(f, "operation timed out"),
            BlockError::MetadataPublishFailed => write!(f, "allocation metadata publication failed"),
            BlockError::Unsupported => write!(f, "request not supported by the device"),
        }
    }
}

impl From<&'static str> for BlockError {
    fn from(s: &'static str) -> Self {
        // Map common error strings from VirtIO driver to BlockError variants
        match s {
            "Sector out of range" | "Start sector out of range" => BlockError::OutOfBounds,
            "Read request timed out" | "Write request timed out" => BlockError::Timeout,
            "Block device not initialized" => BlockError::DeviceNotReady,
            read_failure::KILLED_ERROR | "Block MMIO request gate refused a kill-claimed thread" => {
                BlockError::KillClaimed
            }
            read_failure::NO_WAITER_ERROR => BlockError::OutOfMemory,
            _ => BlockError::IoError,
        }
    }
}
