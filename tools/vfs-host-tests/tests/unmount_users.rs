//! umount2(2) of BreenFS mounts that a mapping, an open file, or a freeze still holds,
//! and of a disk that is mounted in two places, through the entry that the system call
//! uses (#4480, #4481).
use crate::{
    block::{cache::BufferCache, claims::Extent, BlockDevice, BlockError},
    breenfs::vfs::BreenFs,
    errno::Errno,
    memory::file_map::bind_host,
    read_conformance::{Disk, NoWait},
    statfs_support::{mount as registry, unmount::{self, MNT_DETACH}, TEST_MOUNTS},
    syscall_errno::{EBUSY, EINVAL, EIO},
    vfs::*,
};
use std::sync::Arc;

type Fs = Arc<BreenFs<NoWait>>;

fn mounted(disk: Arc<dyn BlockDevice>, id: usize) -> Fs {
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(NoWait)), id, 1).unwrap();
    registry::register(registry::MountPoint::new(
        id, format!("/unmount-users-{id}").into_bytes(), "breenfs", Default::default(),
        registry::Backend::Fs(fs.clone()), 2, Some((0, id as u64)), Some((0, 2)),
    ).unwrap()).unwrap();
    fs
}

fn unmount(id: usize, flags: u64) -> Result<(), i32> {
    unmount::unmount(id, flags).map_err(|Errno(error)| error)
}

fn create(fs: &Fs, name: &[u8]) -> Arc<VNode> {
    let ino = fs.create(2, name, NewNode::Regular { attrs: crate::attrs::InodeAttrs::new(0o100600, 0, 0) }).unwrap();
    fs.open(ino).unwrap()
}

fn write(fs: &Fs, node: &VNode, bytes: &[u8]) -> Result<usize, Errno> {
    let request = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    fs.write(node, request, bytes).map(|done| done.bytes).map_err(WriteError::errno)
}

/// munmap(2): "it is not an error if the file is closed first": a mapping
/// alone keeps the mount busy (umount(2), EBUSY), so no store through it is
/// left out of what an unmount wrote.
#[test]
fn a_mapping_refuses_the_unmount_and_keeps_its_last_store() {
    let _serial = TEST_MOUNTS.lock();
    let disk = crate::writable_owner::fixture();
    let fs = mounted(disk.clone(), 4_480);
    let node = create(&fs, b"mapped");
    write(&fs, &node, &[b'a'; 4096]).unwrap();
    // mmap(2) gives the mapping the mount that the file was opened through.
    let (ino, mapping) = (node.ino, bind_host(node, 4096, true, true, true).through(registry::pin(4_480).ok()));
    mapping.store(0, b'b').unwrap();
    assert_eq!(unmount(4_480, 0), Err(EBUSY));
    // The refusal ended there: another writable mapping can be made.
    drop(bind_host(create(&fs, b"other"), 4096, true, true, false));
    mapping.store(1, b'c').unwrap();
    drop(mapping);
    assert_eq!(unmount(4_480, 0), Ok(()));
    drop(fs);
    let again = BreenFs::mount(disk, Arc::new(BufferCache::new(NoWait)), 4_481, 1).unwrap();
    let mut bytes = [0; 3];
    assert_eq!(again.read(&again.open(ino).unwrap(), 0, &mut bytes), Ok(3));
    assert_eq!(&bytes, b"bca");
}

/// The same filesystem at one more place, as a second mount(2) of its disk gives.
fn beside(fs: &Fs, shown: usize, id: usize) {
    let mut entry = registry::MountPoint::new(
        id, format!("/unmount-users-{id}").into_bytes(), "breenfs", Default::default(),
        registry::Backend::Fs(fs.clone()), 2, Some((0, id as u64)), Some((0, 2)),
    ).unwrap();
    entry.bind = Some((shown, 2));
    registry::register(entry).unwrap();
}

fn read_back(disk: Arc<Disk>, name: &[u8], length: usize) -> Vec<u8> {
    let fs = BreenFs::mount(disk, Arc::new(BufferCache::new(NoWait)), 4_499, 1).unwrap();
    let mut bytes = vec![0; length];
    let node = fs.open(fs.lookup(2, name).unwrap()).unwrap();
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(length));
    bytes
}

/// Defect: the first place of a disk was EBUSY while the second was there, and a mapping
/// kept the first one busy, whichever it was made through. Each place goes by itself, in
/// either order, kept by its own users alone, and the filesystem ends with the last.
#[test]
fn a_disk_in_two_places_leaves_them_in_either_order() {
    let _serial = TEST_MOUNTS.lock();
    for first_goes_first in [true, false] {
        let disk = crate::writable_owner::fixture();
        let fs = mounted(disk.clone(), 4_483);
        beside(&fs, 4_483, 4_484);
        let (goes, stays) = if first_goes_first { (4_483, 4_484) } else { (4_484, 4_483) };
        let node = create(&fs, b"mapped");
        write(&fs, &node, &[b'a'; 4096]).unwrap();
        let mapping = bind_host(node, 4096, true, true, true).through(registry::pin(stays).ok());
        assert_eq!(unmount(goes, 0), Ok(()));
        assert_eq!(unmount(stays, 0), Err(EBUSY));
        mapping.store(0, b'b').unwrap();
        drop(mapping);
        // What a dead disk does to the filesystem reaches the place that is left.
        if first_goes_first {
            registry::remount_read_only(4_483).unwrap();
            assert!(registry::flags_on(stays).unwrap().read_only);
        }
        assert_eq!(unmount(stays, 0), Ok(()));
        drop(fs);
        assert_eq!(read_back(disk, b"mapped", 3), b"baa");
    }
}

/// Defect: MNT_DETACH was a forced end, and what a program had written, or wrote to the
/// files that it still had open, was gone. It takes the name away alone. The filesystem
/// ends when the last user goes, with everything on the disk.
#[test]
fn a_lazy_unmount_ends_the_filesystem_with_its_last_user() {
    let _serial = TEST_MOUNTS.lock();
    let disk = crate::writable_owner::fixture();
    let fs = mounted(disk.clone(), 4_485);
    let node = create(&fs, b"open");
    write(&fs, &node, b"before").unwrap();
    let open = registry::hold(4_485, true).unwrap();
    assert_eq!(unmount(4_485, MNT_DETACH), Ok(()));
    assert_eq!(registry::enter((0, 4_485)).map(|_| ()), None);
    assert_eq!(unmount::end_idle(), None);
    assert_eq!(write(&fs, &node, b"after!"), Ok(6));
    drop((open, node));
    assert_eq!(unmount::end_idle(), None);
    assert!(registry::filesystem(4_485).is_err());
    drop(fs);
    assert_eq!(read_back(disk, b"open", 6), b"after!");
}

/// A disk that takes no more writes once it is broken.
struct Breaking(Arc<Disk>, std::sync::atomic::AtomicBool);

impl BlockDevice for Breaking {
    fn identity(&self) -> usize { self.0.identity() }
    fn extent(&self) -> Extent { self.0.extent() }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.0.read_block(block, bytes) }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        if self.1.load(std::sync::atomic::Ordering::SeqCst) { Err(BlockError::IoError) } else { self.0.write_block(block, bytes) }
    }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
}

/// Defect: BreenFS calls it a success when it stops without having written everything, and
/// so an unmount of either kind dropped what the disk had not taken, and told nobody. The
/// ordinary one in which the disk refuses says so, and after MNT_DETACH the log does.
#[test]
fn what_a_failed_volume_could_not_write_is_not_dropped_in_silence() {
    let _serial = TEST_MOUNTS.lock();
    for flags in [0, MNT_DETACH] {
        a_failed_volume_ends(flags);
    }
}

fn a_failed_volume_ends(flags: u64) {
    let disk = Arc::new(Breaking(crate::writable_owner::fixture(), Default::default()));
    let fs = mounted(disk.clone(), 4_486);
    let node = create(&fs, b"kept");
    write(&fs, &node, b"not on the disk").unwrap();
    drop(node);
    disk.1.store(true, std::sync::atomic::Ordering::SeqCst);
    let read = || {
        let mut bytes = [0; 15];
        let node = fs.open(fs.lookup(2, b"kept").unwrap()).unwrap();
        assert_eq!(fs.read(&node, 0, &mut bytes), Ok(15));
        assert_eq!(&bytes, b"not on the disk");
    };
    let lost = || unmount::kernel::LOST.take().len();
    if flags == 0 {
        assert_eq!((unmount(4_486, 0), lost()), (Err(EIO), 1));
        assert!(registry::filesystem(4_486).is_err());
        return;
    }
    let user = registry::pin(4_486).unwrap();
    assert_eq!(unmount(4_486, MNT_DETACH), Ok(()));
    assert!(registry::enter((0, 4_486)).is_none());
    assert_eq!((unmount::end_idle(), lost()), (None, 0));
    read();
    drop(user);
    assert_eq!((unmount::end_idle(), lost()), (None, 1));
    assert!(registry::filesystem(4_486).is_err());
}

/// A frozen volume (fsfreeze(8)) stays frozen when its unmount is refused, and
/// its unmount writes nothing: a copy of the device is being made.
#[test]
fn an_unmount_leaves_a_freeze_and_the_frozen_device_alone() {
    let _serial = TEST_MOUNTS.lock();
    let disk = crate::writable_owner::fixture();
    let fs = mounted(disk.clone(), 4_482);
    let node = create(&fs, b"open");
    write(&fs, &node, b"before the freeze").unwrap();
    fs.freeze().unwrap();
    let open = registry::pin(4_482).unwrap();
    assert_eq!(unmount(4_482, 0), Err(EBUSY));
    assert_eq!(fs.thaw(), Ok(()), "the refused unmount ended the freeze");
    assert_eq!(fs.thaw(), Err(Errno(EINVAL)));
    fs.freeze().unwrap();
    let copy = disk.bytes.lock().unwrap().clone();
    drop(open);
    // A writer that the freeze holds goes on, and is refused, once the unmount has
    // taken the volume away.
    let writer = std::thread::spawn({
        let (fs, node) = (fs.clone(), node.clone());
        move || write(&fs, &node, b"after the freeze")
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(unmount(4_482, 0), Ok(()));
    assert!(writer.join().unwrap().is_err());
    assert!(*disk.bytes.lock().unwrap() == copy, "the unmount wrote to the frozen device");
}
