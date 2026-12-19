//! A mounted filesystem keeps device-node writers off its sectors, and a
//! writer keeps filesystems from being mounted (`block::claims`).
use crate::{
    block::{
        claims::{mounted, Claim, Refused},
        BlockDevice,
    },
    errno::Errno,
    read_conformance::NoWait,
    syscall_errno::*,
    writable_owner::{fixture, Device},
};
use crate::{block::cache::BufferCache, breenfs::vfs::BreenFs, vfs::FileSystem};
use std::sync::{atomic::Ordering, Arc};

fn cache() -> Arc<BufferCache<NoWait>> {
    Arc::new(BufferCache::new(NoWait))
}

#[test]
fn breenfs_mounts_exclude_writers_for_as_long_as_they_hold_the_device() {
    let disk = fixture();
    let extent = disk.extent();
    for writable in [true, false] {
        let fs = BreenFs::mount_named(Device::new(disk.clone()), cache(), 426, None, writable).unwrap();
        assert_eq!(Claim::writer(extent).unwrap_err(), Refused::Busy, "writable={writable}");
        if writable {
            // A lazy unmount leaves an open file holding the filesystem.
            fs.shutdown("unmount", u64::MAX).unwrap();
            assert!(mounted(extent));
        }
        drop(fs);
        assert!(!mounted(extent), "writable={writable}");
    }
    let writer = Claim::writer(extent).unwrap();
    for writable in [true, false] {
        let device = Device::new(disk.clone());
        let refused = BreenFs::mount_named(device.clone(), cache(), 426, None, writable);
        assert_eq!(refused.err(), Some(Errno(EBUSY)), "writable={writable}");
        // Recovery would write to a disk someone else is writing to.
        assert!(device.calls.load(Ordering::SeqCst) <= 1, "the refused mount read the disk");
    }
    drop(writer);
    // A mount that fails for another reason gives its claim up.
    let device = Device::new(disk.clone());
    device.fail.store(true, Ordering::SeqCst);
    assert!(BreenFs::mount_named(device, cache(), 426, None, true).is_err());
    assert!(!mounted(extent));
}
