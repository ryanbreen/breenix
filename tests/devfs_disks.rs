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
#[path = "../kernel/src/fs/devfs/entries.rs"]
mod entries;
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
        Random, Urandom, Watchdog, Zero, Full, Console, Tty, Rtc, Ptmx, Tty0, Seat, LoopControl, Sound, HostClipboard, Tunnel];
    devices.extend((1..=6).map(Vt));
    devices.extend((0..=6).map(Vcs));
    devices.extend((0..=6).map(Vcsa));
    devices
}

#[test]
fn disks_and_partitions_have_distinct_names_inodes_and_numbers() {
    let mut inodes: std::collections::BTreeSet<u64> = existing_devices().iter().map(|device| device.inode()).collect();
    inodes.extend([1, 43, 58, 0x1000, 0x1001]); // The directories.
    let mut numbers = std::collections::BTreeSet::new();
    for disk in 0..=u8::MAX {
        for part in 0..=u8::MAX {
            let (device, name) = match part {
                0 => (DeviceType::Disk(disk), format!("disk{disk}")),
                part => (DeviceType::Partition(disk, part), format!("disk{disk}p{part}")),
            };
            assert!(inodes.insert(device.inode()), "{name} shares inode {}", device.inode());
            let node = disks::Node::Disk { disk, part };
            assert_eq!((node.device_type(), disks::Node::of(device)), (device, Some(node)));
            assert_eq!(node.name(), name.as_str());
            assert_eq!(disks::Node::named(&name), Some(node));
            let (major, minor) = node.numbers();
            // proc_pid_stat(5), tty_nr: the minor number is in bits 31 to 20
            // and 7 to 0. Its major has the bits between, 12 in makedev(3).
            let rdev = disks::rdev(major, minor);
            assert_eq!(((rdev >> 8) as u32 & 0xfff, (rdev as u32 & 0xff) | (rdev >> 12) as u32 & 0xfff00), (major, minor));
            assert!(numbers.insert(rdev), "{name} shares device number {rdev:#x}");
        }
    }
    // devices.txt: block major 7 is the loop devices, by number.
    for number in 0..=u8::MAX {
        let (node, name) = (disks::Node::Loop(number), format!("loop{number}"));
        assert!(inodes.insert(node.device_type().inode()), "{name} shares an inode");
        assert_eq!((node.device_type(), disks::Node::of(DeviceType::Loop(number))), (DeviceType::Loop(number), Some(node)));
        assert_eq!(node.name(), name.as_str());
        assert_eq!(disks::Node::named(&name), Some(node));
        assert_eq!(node.numbers(), (7, u32::from(number)));
        assert!(numbers.insert(disks::rdev(7, u32::from(number))), "{name} shares a device number");
    }
    for (number, part) in [(0, 1), (0, 255), (7, 16), (255, 1), (255, 255)] {
        let (node, name) = (disks::Node::LoopPart { number, part }, format!("loop{number}p{part}"));
        assert!(inodes.insert(node.device_type().inode()), "{name} shares an inode");
        assert_eq!(disks::Node::of(node.device_type()), Some(node));
        assert_eq!(node.name(), name.as_str());
        assert_eq!(disks::Node::named(&name), Some(node));
        let (major, minor) = node.numbers();
        let rdev = disks::rdev(major, minor);
        assert_eq!(((rdev >> 8) as u32 & 0xfff, (rdev as u32 & 0xff) | (rdev >> 12) as u32 & 0xfff00), (major, minor));
        assert!(numbers.insert(rdev), "{name} shares a device number");
    }
    // Disk numbers stay as they were: major 8 and the disk as the minor.
    assert_eq!(disks::rdev(8, 3), 0x803);
    let node = disks::attrs();
    assert_eq!((node.mode, node.uid, node.gid), (0o060600, attrs::Kuid::ROOT, attrs::Kgid::ROOT));
}

/// The persistent install's root image is shorter than its partition.
#[test]
fn a_mount_is_named_by_the_partition_its_sectors_are_in() {
    let table = [(1, 2048, 1000), (2, 4096, 5000), (3, 9096, 100)];
    let part = |first, sectors| disks::part_with((first, sectors), (0, 10_000), table.into_iter());
    assert_eq!((part(0, 10_000), part(2048, 1000), part(4096, 1200), part(9096, 100)), (Some(0), Some(1), Some(2), Some(3)));
    // Sectors of no partition, or of two.
    assert_eq!((part(0, 100), part(9000, 150), part(u64::MAX, 2)), (None, None, None));
}

#[test]
fn only_the_exact_name_finds_a_disk_node() {
    for name in ["disk", "disk01", "disk256", "disk1p", "disk1p0", "disk1p01", "disk1p256", "disk1p1p1", "diskp1", "disk+1", "disk1p+1", "1p1", "null",
        "loop", "loop01", "loop256", "loop1p", "loop1p0", "loop1p01", "loop1p256", "loopp1", "loop+1", "loop-control"] {
        assert_eq!(disks::Node::named(name), None, "{name}");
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
