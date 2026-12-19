//! Disk names and metadata shared with devfs, without hardware or syscall shims.
extern crate alloc;

#[path = "../kernel/src/fs/attrs.rs"]
pub mod attrs;
pub mod fs {
    pub use crate::attrs;
}
#[path = "../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall {
    pub use crate::errno;
}
#[path = "../kernel/src/fs/devfs/device_type.rs"]
mod device_type;
use device_type::DeviceType;
#[path = "../kernel/src/fs/devfs/disks.rs"]
mod disks;

#[test]
fn random_read_limits() {
    assert_eq!(DeviceType::Random.random_limit(513), Some(512));
    assert_eq!(DeviceType::Urandom.random_limit(64), Some(64));
    assert_eq!(DeviceType::Urandom.random_limit(u64::MAX), Some(32 * 1024 * 1024));
    assert_eq!(DeviceType::Zero.random_limit(8), None);
}

fn existing_devices() -> Vec<DeviceType> {
    use DeviceType::*;
    let mut devices = vec![Null, InputEvents, Uinput, Ufs, Kmsg, ScreenEvidence, ConsoleSerial,
        Random, Urandom, Watchdog, Zero, Full, Console, Tty, Rtc, Ptmx, Tty0];
    devices.extend((1..=6).map(Vt));
    devices.extend((0..=6).map(Vcs));
    devices.extend((0..=6).map(Vcsa));
    devices
}

#[test]
fn disk_names_and_root_only_block_attributes_have_distinct_inodes() {
    let existing = existing_devices();
    let mut inodes = std::collections::BTreeSet::new();
    for n in 0..=u8::MAX {
        assert_eq!(disks::name(n), format!("disk{n}"));
        let attrs = disks::attrs();
        assert_eq!((attrs.mode, attrs.uid, attrs.gid), (0o060600, 0, 0));
        let inode = DeviceType::Disk(n).inode();
        assert!(inodes.insert(inode), "duplicate disk inode {inode}");
        for device in &existing {
            assert_ne!(inode, device.inode(), "disk{n} aliases {device:?}");
        }
        for directory in [1, 43, 0x1000, 0x1001] {
            assert_ne!(inode, directory);
        }
    }
}

#[test]
fn open_refuses_disks_with_enxio_and_leaves_existing_devices_to_their_handlers() {
    for n in 0..=u8::MAX {
        assert_eq!(disks::open_refusal(&DeviceType::Disk(n)), Some(errno::ENXIO as u64));
    }
    for device in existing_devices() {
        assert_eq!(disks::open_refusal(&device), None, "refused {device:?}");
    }
}

/// null(4), full(4) and random(4) give these devices no position, so an
/// explicit offset is ignored. lseek(2) gives ESPIPE for a terminal, and
/// pread(2) needs a descriptor that can seek. A negative offset is EINVAL.
#[test]
fn only_terminals_refuse_an_explicit_offset() {
    use DeviceType::*;
    for device in existing_devices() {
        let terminal = matches!(device, Console | Tty | Tty0 | Vt(_));
        let want = if terminal { Err(errno::ESPIPE) } else { Ok(()) };
        for offset in [0, 7, i64::MAX] {
            assert_eq!(device.positional_access(offset, true), want, "{device:?} at {offset}");
        }
        assert_eq!(device.positional_access(-1, true), Err(errno::EINVAL), "{device:?}");
        let refused = if terminal { errno::ESPIPE } else { errno::EBADF };
        assert_eq!(device.positional_access(7, false), Err(refused), "{device:?}");
    }
}

/// full(4) says that seeks succeed. A device without a position stays at 0.
#[test]
fn seeks_succeed_at_zero_except_on_terminals() {
    use DeviceType::*;
    for device in [Null, Zero, Full, Random, Urandom] {
        for whence in 0..=4 {
            assert_eq!(device.seek(whence), Ok(0), "{device:?} whence {whence}");
        }
        assert_eq!(device.seek(5), Err(errno::EINVAL));
        assert_eq!(device.seek(-1), Err(errno::EINVAL));
    }
    for device in [Console, Tty, Tty0, Vt(1)] {
        assert_eq!(device.seek(0), Err(errno::ESPIPE), "{device:?}");
        assert_eq!(device.seek(5), Err(errno::EINVAL));
    }
}
