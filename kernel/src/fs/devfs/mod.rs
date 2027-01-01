//! Device Filesystem (devfs)
//!
//! Provides a virtual filesystem mounted at /dev containing device nodes.
//! Unlike ext2, devfs doesn't use disk storage - all nodes are virtual.
//!
//! # Supported Devices
//!
//! - `/dev/null` - Discards all writes, reads return EOF
//! - `/dev/zero` - Discards all writes, reads return zero bytes
//! - `/dev/full` - Reads give `\0` characters, writes fail with ENOSPC
//! - `/dev/console` - System console: tty1 (serial and the screen)
//! - `/dev/tty` - Current process's controlling terminal
//! - `/dev/tty0` - The foreground virtual terminal
//! - `/dev/tty1` .. `/dev/tty8` - The virtual terminals
//! - `/dev/disk0` .. and `/dev/disk0p1` .. - The disks and their partitions, for root
//! - `/dev/loop-control` and `/dev/loop0` .. - The loop devices, for root
//!   (`docs/devices/loop-devices.md`)
//! - `/dev/vcs`, `/dev/vcsa` and their numbered forms - The terminals' screens
//!   (`docs/console/contract.md` section 3)
//! - `/dev/seat0` - The console seat, which root assigns (`seat.rs`)
//! - `/dev/net/tun` - A program's end of a tunnel device (`docs/networking.md`)
//! - `/dev/hidraw0` .. - The USB HID devices that are no keyboard and no mouse, while
//!   they are plugged in (`docs/devices/hidraw.md`)
//! - `/dev/sound` - Samples to play, where there is a sound device (`docs/devices/sound.md`)
//! - `/dev/host-clipboard` - The clipboard of the host, where it shares it
//!   (`docs/gui/shared-clipboard.md`)
//!
//! # Architecture
//!
//! ```text
//! sys_open("/dev/null")
//!         |
//!         v
//!     devfs_open()
//!         |
//!         v
//!     DeviceFile { device_type: DevNull }
//!         |
//!         v
//!     sys_read/sys_write dispatch to device handlers
//! ```

pub mod changed;
pub mod entries;
#[cfg(target_arch = "aarch64")]
pub mod host_clipboard;
pub mod links;
pub mod watchdog;
mod watchdog_state;
pub(crate) mod kmsg;
pub(crate) use kmsg::write as audit_write;
mod device_type;
pub mod disks;
pub mod disk_file;
pub mod loop_ioctl;
pub use device_type::DeviceType;
mod screen_capture;
pub mod folder;
pub mod seat;
pub use entries::{SHM_DIRECTORY_INO, SHM_DIRECTORY_MODE};

use alloc::string::String;
use alloc::vec::Vec;
use super::attrs::{Kgid, Kuid};
use super::vfs::attributes::{change_metadata, AttributeChange, Metadata};
use spin::Mutex;

/// The tty group, which owns the virtual terminals.
pub const TTY_GID: u32 = 5;

/// Each virtual terminal's owner, group and permission bits. A terminal is
/// root's and the tty group's at 0620 until login gives it to an account; getty
/// returns it when it next serves the terminal (`docs/users/design.md`, section 2).
static VT_METADATA: Mutex<[Metadata; crate::console::vt::VT_COUNT]> = Mutex::new([VT_ROOTS; crate::console::vt::VT_COUNT]);
const VT_ROOTS: Metadata = (Kuid::ROOT, Kgid::stored(TTY_GID), 0o620);

/// Change virtual terminal `n`'s (1-based) permission bits or owner by the
/// rules for any file.
pub fn change_vt_metadata(n: u8, change: AttributeChange, cred: &crate::fs::permissions::Credentials) -> Result<(), u64> {
    let mut table = VT_METADATA.lock();
    let entry = table.get_mut(usize::from(n).wrapping_sub(1)).ok_or(crate::syscall::errno::EINVAL as u64)?;
    change_metadata(entry, 0o020000, change, cred)?;
    if let Some(times) = crate::tty::times::vt(usize::from(n)) {
        times.was_changed();
    }
    Ok(())
}

fn vt_attrs(n: usize) -> crate::fs::attrs::InodeAttrs {
    let (uid, gid, mode) = VT_METADATA.lock().get(n.wrapping_sub(1)).copied().unwrap_or(VT_ROOTS);
    crate::fs::attrs::InodeAttrs::of(0o020000 | mode, uid, gid)
}

const VT_NAMES: [&str; 9] = ["tty0", "tty1", "tty2", "tty3", "tty4", "tty5", "tty6", "tty7", "tty8"];
const VCS_NAMES: [&str; 9] = ["vcs", "vcs1", "vcs2", "vcs3", "vcs4", "vcs5", "vcs6", "vcs7", "vcs8"];
const VCSA_NAMES: [&str; 9] = ["vcsa", "vcsa1", "vcsa2", "vcsa3", "vcsa4", "vcsa5", "vcsa6", "vcsa7", "vcsa8"];

impl DeviceType {
    /// Get the device name (without /dev/ prefix)
    pub fn name(&self) -> entries::NodeName {
        if let Some(node) = disks::Node::of(*self) {
            return node.name();
        }
        let name = match self {
            DeviceType::Disk(_) | DeviceType::Partition(..) | DeviceType::Loop(_) | DeviceType::LoopPartition(..) => "", // Named above.
            DeviceType::HidRaw(n) => return entries::NodeName::hidraw(*n),
            DeviceType::LoopControl => "loop-control",
            DeviceType::Null => "null",
            DeviceType::Random => "random",
            DeviceType::Urandom => "urandom",
            DeviceType::Watchdog => "watchdog",
            DeviceType::InputEvents => "input/events",
            DeviceType::Uinput => "uinput",
            DeviceType::Ufs => "ufs",
            DeviceType::Kmsg => "kmsg",
            DeviceType::ScreenEvidence => "screen-evidence",
            DeviceType::ConsoleSerial => "console-serial",
            DeviceType::Zero => "zero",
            DeviceType::Full => "full",
            DeviceType::Console => "console",
            DeviceType::Tty => "tty",
            DeviceType::Rtc => "rtc0",
            DeviceType::Seat => "seat0",
            DeviceType::Sound => "sound",
            DeviceType::HostClipboard => "host-clipboard",
            DeviceType::Tunnel => "net/tun",
            DeviceType::Ptmx => "ptmx",
            DeviceType::Tty0 => VT_NAMES[0],
            DeviceType::Vt(n) => VT_NAMES[*n as usize],
            DeviceType::Vcs(n) => VCS_NAMES[*n as usize],
            DeviceType::Vcsa(n) => VCSA_NAMES[*n as usize],
        };
        name.into()
    }

    /// The virtual terminal (1-based) a terminal device names now: tty1 for
    /// /dev/console, the foreground for /dev/tty0. No terminal for other devices.
    pub fn terminal(&self) -> Option<usize> {
        match self {
            DeviceType::Console => Some(1),
            DeviceType::Vt(n) => Some(*n as usize),
            DeviceType::Tty0 => Some(crate::console::vt::foreground()),
            _ => None,
        }
    }

    /// The node's times. `/dev/tty` has those of the caller's controlling terminal, and
    /// a device that is no terminal has been as it is since the boot.
    pub fn times(&self) -> crate::tty::times::Shown {
        use crate::tty::{ctty, times};
        let terminal = match self {
            DeviceType::Seat => Some(&times::SEAT),
            DeviceType::Tty => return ctty::times().unwrap_or_else(times::since_boot),
            _ => self.terminal().and_then(times::vt),
        };
        terminal.map_or_else(times::since_boot, times::Times::shown)
    }

    /// The node's type, permission bits, owner, and group, which open, stat,
    /// and access checks read.
    pub fn attrs(&self) -> crate::fs::attrs::InodeAttrs {
        changed::with_owner(self.first_attrs(), changed::owner(*self))
    }

    /// Those that the node has until chmod(2) or chown(2) (`docs/users/design.md`, section 2). The
    /// data sinks and sources, the controlling terminal and the multiplexor
    /// are for everyone, and so is `/dev/net/tun`, whose requests ask who it is; the console and the screens are root's; a virtual
    /// terminal is root's and writable by the tty group until a login gives it
    /// to an account; `/dev/tty0` stays root's, because its descriptor follows
    /// the foreground to other accounts' terminals; the clock is read-only.
    fn first_attrs(&self) -> crate::fs::attrs::InodeAttrs {
        let (permissions, gid) = match self {
            DeviceType::Disk(_) | DeviceType::Partition(..) | DeviceType::Loop(_) | DeviceType::LoopPartition(..) => return disks::attrs(),
            DeviceType::LoopControl => (0o600, 0),
            DeviceType::Random | DeviceType::Urandom | DeviceType::Tunnel => (0o666, 0),
            DeviceType::Watchdog => (0o600, 0),
            DeviceType::Null | DeviceType::Zero | DeviceType::Full | DeviceType::Tty | DeviceType::Ptmx => (0o666, 0),
            DeviceType::Console | DeviceType::Vcs(_) | DeviceType::Vcsa(_) => (0o600, 0),
            DeviceType::Kmsg => (kmsg::MODE, 0),
            DeviceType::ScreenEvidence | DeviceType::ConsoleSerial => (0o200, 0),
            DeviceType::InputEvents | DeviceType::Uinput | DeviceType::Ufs | DeviceType::Sound
            | DeviceType::HostClipboard | DeviceType::HidRaw(_) => (0o600, 0),
            DeviceType::Tty0 => (0o600, TTY_GID),
            DeviceType::Vt(n) => return vt_attrs(usize::from(*n)),
            DeviceType::Seat => return seat::attrs(),
            DeviceType::Rtc => (0o444, 0),
        };
        crate::fs::attrs::InodeAttrs::new(0o020000 | permissions, 0, gid)
    }

    /// Check if this device is readable
    pub fn is_readable(&self) -> bool {
        !matches!(self, DeviceType::ScreenEvidence | DeviceType::ConsoleSerial)
    }

    /// Check if this device is writable
    pub fn is_writable(&self) -> bool {
        !matches!(self, DeviceType::Rtc | DeviceType::InputEvents)
    }
}

/// A devfs device node
#[derive(Debug, Clone)]
pub struct DeviceNode {
    /// Device type
    pub device_type: DeviceType,
    /// Device major number (for st_rdev)
    pub major: u32,
    /// Device minor number (for st_rdev)
    pub minor: u32,
}

impl DeviceNode {
    /// Create a new device node
    pub fn new(device_type: DeviceType, major: u32, minor: u32) -> Self {
        Self {
            device_type,
            major,
            minor,
        }
    }

    /// The device number stat(2) reports
    pub fn rdev(&self) -> u64 {
        disks::rdev(self.major, self.minor)
    }
}

/// Global devfs state
struct DevfsState {
    /// Registered devices
    devices: Vec<DeviceNode>,
    /// Whether devfs is initialized
    initialized: bool,
}

impl DevfsState {
    const fn new() -> Self {
        Self {
            devices: Vec::new(),
            initialized: false,
        }
    }
}

static DEVFS: Mutex<DevfsState> = Mutex::new(DevfsState::new());

/// The major and minor numbers of `/dev/rtc0`.
pub const RTC_NUMBERS: (u32, u32) = (254, 0);

/// Initialize devfs with standard devices
pub fn init() {
    let mut devfs = DEVFS.lock();
    if devfs.initialized {
        log::warn!("devfs already initialized");
        return;
    }

    // Register standard devices
    // Major 1 = memory devices (null, zero, etc.)
    devfs.devices.push(DeviceNode::new(DeviceType::Null, 1, 3)); // /dev/null
    devfs.devices.push(DeviceNode::new(DeviceType::Kmsg, 1, 11));
    // random(4) and watchdog(4) character device numbers.
    devfs.devices.push(DeviceNode::new(DeviceType::Random, 1, 8));
    devfs.devices.push(DeviceNode::new(DeviceType::Urandom, 1, 9));
    devfs.devices.push(DeviceNode::new(DeviceType::Watchdog, 10, 130));
    // devices.txt: 10 is the miscellaneous devices, and 237 is loop-control.
    devfs.devices.push(DeviceNode::new(DeviceType::LoopControl, 10, 237));
    // Documentation/networking/tuntap: 10 200.
    devfs.devices.push(DeviceNode::new(DeviceType::Tunnel, 10, 200));
    devfs.devices.push(DeviceNode::new(DeviceType::Zero, 1, 5)); // /dev/zero
    devfs.devices.push(DeviceNode::new(DeviceType::Full, 1, 7)); // full(4)

    devfs.devices.push(DeviceNode::new(DeviceType::InputEvents, 13, 0));
    devfs.devices.push(DeviceNode::new(DeviceType::Uinput, 13, 1));
    devfs.devices.push(DeviceNode::new(DeviceType::Ufs, 240, 1));
    devfs.devices.push(DeviceNode::new(DeviceType::Seat, 240, 3));

    // Major 5 = TTY devices
    devfs
        .devices
        .push(DeviceNode::new(DeviceType::Console, 5, 1)); // /dev/console
    devfs.devices.push(DeviceNode::new(DeviceType::ScreenEvidence, 240, 0));
    devfs.devices.push(DeviceNode::new(DeviceType::ConsoleSerial, 240, 2));
    devfs.devices.push(DeviceNode::new(DeviceType::Tty, 5, 0)); // /dev/tty
    devfs.devices.push(DeviceNode::new(DeviceType::Ptmx, 5, 2)); // /dev/ptmx

    // Major 4 = virtual terminals, major 7 = their screens (`devices.txt`).
    devfs.devices.push(DeviceNode::new(DeviceType::Tty0, 4, 0));
    for n in 1..=crate::console::vt::VT_COUNT as u8 {
        devfs.devices.push(DeviceNode::new(DeviceType::Vt(n), 4, u32::from(n)));
    }
    for n in 0..=crate::console::vt::VT_COUNT as u8 {
        devfs.devices.push(DeviceNode::new(DeviceType::Vcs(n), 7, u32::from(n)));
        devfs.devices.push(DeviceNode::new(DeviceType::Vcsa(n), 7, 128 + u32::from(n)));
    }

    #[cfg(target_arch = "aarch64")]
    let (has_sound, has_host_clipboard) =
        (crate::drivers::virtio::sound_mmio::irq().is_some(), crate::drivers::virtio::serial_mmio::irq().is_some());
    #[cfg(not(target_arch = "aarch64"))]
    let (has_sound, has_host_clipboard) = (false, false);
    if has_sound {
        devfs.devices.push(DeviceNode::new(DeviceType::Sound, 240, 4));
    }
    if has_host_clipboard {
        devfs.devices.push(DeviceNode::new(DeviceType::HostClipboard, 240, 5));
    }

    #[cfg(target_arch = "aarch64")]
    let has_rtc = crate::platform_config::is_qemu() || crate::time::firmware_rtc::available();
    #[cfg(not(target_arch = "aarch64"))]
    let has_rtc = true;
    if has_rtc {
        devfs.devices.push(DeviceNode::new(DeviceType::Rtc, RTC_NUMBERS.0, RTC_NUMBERS.1));
    }

    devfs.initialized = true;
    log::info!("devfs: initialized with {} devices", devfs.devices.len());

    // Register mount point
    crate::fs::vfs::mount::mount("/dev", "devfs");
}

/// A device was plugged in: it has a node until `remove`.
pub fn add(device: DeviceType, major: u32, minor: u32) -> Result<(), i32> {
    let mut devfs = DEVFS.lock();
    devfs.devices.try_reserve(1).map_err(|_| crate::syscall::errno::ENOMEM)?;
    devfs.devices.push(DeviceNode::new(device, major, minor));
    Ok(())
}

/// The device was pulled out.
pub fn remove(device: DeviceType) {
    DEVFS.lock().devices.retain(|node| node.device_type != device);
    changed::forget(|ino| ino == device.inode());
}

/// Look up a device by path (without /dev/ prefix)
pub fn lookup(name: &str) -> Option<DeviceNode> {
    let devfs = DEVFS.lock();
    for device in &devfs.devices {
        if device.device_type.name() == name {
            return Some(device.clone());
        }
    }
    drop(devfs);
    disks::lookup(name)
}

/// The character device a native device inode numbers. Disks are block devices,
/// so a character inode with a disk's numbers has no device.
pub fn lookup_by_rdev(rdev: u64) -> Option<DeviceNode> {
    DEVFS
        .lock()
        .devices
        .iter()
        .find(|device| device.rdev() == rdev)
        .cloned()
}

/// Look up a device by inode number
pub fn lookup_by_inode(inode: u64) -> Option<DeviceNode> {
    let devfs = DEVFS.lock();
    for device in &devfs.devices {
        if device.device_type.inode() == inode {
            return Some(device.clone());
        }
    }
    drop(devfs);
    disks::lookup_by_inode(inode)
}

/// List all device names (for /dev directory listing)
pub fn list_devices() -> Result<Vec<String>, u64> {
    let devfs = DEVFS.lock();
    let mut names: Vec<String> = devfs
        .devices
        .iter()
        .map(|d| d.device_type.name())
        .map(|name| String::from(entries::folder_of(&name).map_or(&*name, |folder| folder.name)))
        .collect();
    names.push(String::from("shm"));
    names.push(String::from("mqueue"));
    drop(devfs);
    names.extend(disks::nodes()?.iter().map(|disk| String::from(&*disk.device_type.name())));
    Ok(names)
}

/// Snapshot directory metadata without allocating per-name strings.
pub fn directory_entries() -> Result<Vec<entries::DirectoryEntry>, u64> {
    let devfs = DEVFS.lock();
    let mut entries = entries::entries(
        devfs
            .devices
            .iter()
            .map(|d| (d.device_type.name(), d.device_type.inode())),
    )?;
    drop(devfs);
    let disks = disks::nodes()?;
    entries.try_reserve_exact(disks.len() + 1 + links::LINKS.len()).map_err(|_| 12u64)?;
    entries.push(entries::DirectoryEntry {
        name: "bus".into(), ino: crate::fs::procfs::bus::Node::DevBus.inode(), kind: 4,
    });
    entries.extend(links::LINKS.map(|(name, ino, _)| entries::DirectoryEntry {
        name: name.into(), ino, kind: 10, // DT_LNK, getdents(2)
    }));
    entries.extend(disks.iter().map(|disk| entries::DirectoryEntry {
        name: disk.device_type.name(),
        ino: disk.device_type.inode(),
        kind: 6, // DT_BLK
    }));
    Ok(entries)
}

/// Check if devfs is initialized
pub fn is_initialized() -> bool {
    DEVFS.lock().initialized
}

/// Device file operations - read from device
pub fn device_read(device_type: DeviceType, buf: &mut [u8]) -> Result<usize, i32> {
    match device_type {
        // An open disk is a `disk_file::DiskFile`, not this type.
        DeviceType::Disk(_) | DeviceType::Partition(..) | DeviceType::Loop(_) | DeviceType::LoopPartition(..) => Err(-crate::syscall::errno::ENXIO),
        // sys_read handles this device with its open description's cursor.
        DeviceType::Random | DeviceType::Urandom => {
            if device_type == DeviceType::Random && !crate::random::is_ready() {
                return Err(-crate::syscall::errno::EAGAIN);
            }
            let n = device_type.random_limit(buf.len() as u64).unwrap() as usize;
            crate::random::fill(&mut buf[..n]);
            Ok(n)
        }
        DeviceType::Watchdog => Err(-crate::syscall::errno::EINVAL),
        DeviceType::Kmsg => Err(-crate::syscall::errno::EBADF),
        DeviceType::ScreenEvidence | DeviceType::ConsoleSerial => Err(-13), // Write-only sinks.
        DeviceType::InputEvents | DeviceType::Uinput | DeviceType::Ufs | DeviceType::Sound
        | DeviceType::HostClipboard | DeviceType::Tunnel | DeviceType::HidRaw(_) => Err(-22),
        DeviceType::Seat | DeviceType::LoopControl => Err(-22), // These have only their ioctls.
        DeviceType::Rtc => Err(-22), // Its interrupts belong to an open description (`time::rtc_tick`).
        DeviceType::Ptmx => Err(-6), // Opening /dev/ptmx gives a master, never this device.
        DeviceType::Null => {
            // /dev/null always returns EOF (0 bytes read)
            Ok(0)
        }
        DeviceType::Zero | DeviceType::Full => {
            // These devices fill the buffer with `\0`
            for byte in buf.iter_mut() {
                *byte = 0;
            }
            Ok(buf.len())
        }
        DeviceType::Console | DeviceType::Tty => {
            // This device API is non-sleeping; sys_read owns the blocking adapter.
            crate::ipc::stdin::read_bytes(buf).map_err(|e| -e)
        }
        DeviceType::Tty0 | DeviceType::Vt(_) => match device_type.terminal() {
            Some(1) => crate::ipc::stdin::read_bytes(buf).map_err(|e| -e),
            Some(number) => match crate::ipc::stdin::vt_input(number - 1) {
                Some(input) => input.read_or_prepare(buf, true, &|| true, &|| true, &mut None).map_err(|_| -11),
                None => Err(-6),
            },
            None => Err(-6),
        },
        // The screens are read through their own descriptors (`console::vcs`).
        DeviceType::Vcs(_) | DeviceType::Vcsa(_) => Err(-22),
    }
}

/// Device file operations - write to device
pub fn device_write(device_type: DeviceType, buf: &[u8]) -> Result<usize, i32> {
    match device_type {
        DeviceType::Disk(_) | DeviceType::Partition(..) | DeviceType::Loop(_) | DeviceType::LoopPartition(..) => Err(crate::syscall::errno::ENXIO),
        DeviceType::InputEvents | DeviceType::Uinput | DeviceType::Ufs | DeviceType::Seat | DeviceType::Sound
        | DeviceType::HostClipboard | DeviceType::LoopControl | DeviceType::Tunnel | DeviceType::HidRaw(_) => Err(22),
        DeviceType::Random | DeviceType::Urandom => {
            crate::random::mix_input(buf);
            Ok(buf.len())
        }
        DeviceType::Watchdog => Err(crate::syscall::errno::EBADF), // Requires an open handle.
        DeviceType::Kmsg => audit_write(buf),
        DeviceType::ScreenEvidence => screen_evidence_write(buf),
        DeviceType::ConsoleSerial => console_serial_write(buf),
        DeviceType::Rtc => Err(13), // EACCES: no clock writes through this device.
        DeviceType::Ptmx => Err(6), // ENXIO: opening /dev/ptmx gives a master.
        DeviceType::Full => Err(crate::syscall::errno::ENOSPC),
        DeviceType::Null | DeviceType::Zero => {
            // /dev/null and /dev/zero discard all writes
            Ok(buf.len())
        }
        DeviceType::Console | DeviceType::Tty => {
            // Console/TTY write - output to serial port
            crate::tty::driver::write_unprocessed(buf);
            Ok(buf.len())
        }
        DeviceType::Tty0 | DeviceType::Vt(_) => match device_type.terminal().and_then(crate::tty::driver::vt) {
            Some(tty) => tty.write_opened(buf, false, crate::tty::revoke::now()),
            None => Err(6),
        },
        DeviceType::Vcs(_) | DeviceType::Vcsa(_) => Err(22),
    }
}

/// `/dev/console-serial`: the bytes go to the console's serial line as tty1's
/// output does (each LF sent as CR LF, as the console's ONLCR sends it, through
/// the same per-producer line assembly), and not to the screen or the kernel
/// log. Diagnostics and harness receipts that serial readers need, and a person
/// at the console does not, are written here (ruling DEV-235).
pub fn console_serial_write(buf: &[u8]) -> Result<usize, i32> {
    serial_units(buf, |unit| {
        crate::serial_writer::terminal(unit, |line| {
            crate::serial::write_bytes_atomic(crate::serial::Writer::Tty, line)
        })
    });
    Ok(buf.len())
}

/// D5 (contract 1.2). Do not hold partial lines behind a blocked route,
/// or enqueue the copy on a stopped tty1.
pub(crate) fn redirect_serial_write(buf: &[u8]) {
    serial_units(buf, crate::serial::write_redirected);
}

fn serial_units(buf: &[u8], flush: impl Fn(&[u8])) {
    let mut unit = [0u8; 128];
    let mut used = 0;
    for &byte in buf {
        if used + 2 > unit.len() {
            flush(&unit[..used]);
            used = 0;
        }
        if byte == b'\n' {
            unit[used] = b'\r';
            used += 1;
        }
        unit[used] = byte;
        used += 1;
    }
    flush(&unit[..used]);
}

include!("screen_evidence.rs");
