//! umount2(2) of a BreenFS mount that a mapping, an open file, or a freeze
//! still holds, through the entry the system call uses (#4480, #4481).
use crate::{
    block::cache::BufferCache,
    breenfs::vfs::BreenFs,
    errno::Errno,
    memory::file_map::bind_host,
    read_conformance::{Disk, NoWait},
    statfs_support::{mount as registry, namei::{Mount, Target}, TEST_MOUNTS},
    syscall_errno::{EBUSY, EINVAL},
    vfs::*,
};
use std::sync::Arc;

type Fs = Arc<BreenFs<NoWait>>;

fn mounted(disk: Arc<Disk>, id: usize) -> Fs {
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(NoWait)), id, 1).unwrap();
    registry::register(registry::MountPoint::new(
        id, format!("/unmount-users-{id}").into_bytes(), "breenfs", Default::default(),
        registry::Backend::Fs(fs.clone()), 2, Some((0, id as u64)), Some((0, 2)),
    )).unwrap();
    fs
}

fn unmount(id: usize, flags: u64) -> Result<(), i32> {
    let target = Target::Inode { mount: Mount(id), ino: 2 };
    crate::breenfs::mount::unmount(&target, flags).unwrap().map(|_| ()).map_err(|error| error as i32)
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
    let _serial = TEST_MOUNTS.lock().unwrap();
    let disk = crate::writable_owner::fixture();
    let fs = mounted(disk.clone(), 4_480);
    let node = create(&fs, b"mapped");
    write(&fs, &node, &[b'a'; 4096]).unwrap();
    let (ino, mapping) = (node.ino, bind_host(node, 4096, true, true, true));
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

/// A frozen volume (fsfreeze(8)) stays frozen when its unmount is refused, and
/// its unmount writes nothing: a copy of the device is being made.
#[test]
fn an_unmount_leaves_a_freeze_and_the_frozen_device_alone() {
    let _serial = TEST_MOUNTS.lock().unwrap();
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
    // A writer that the freeze holds goes on, and is refused, once a forced
    // unmount has taken the volume away.
    let writer = std::thread::spawn({
        let (fs, node) = (fs.clone(), node.clone());
        move || write(&fs, &node, b"after the freeze")
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(unmount(4_482, 1), Ok(()));
    assert!(writer.join().unwrap().is_err());
    drop(open);
    assert!(*disk.bytes.lock().unwrap() == copy, "the unmount wrote to the frozen device");
}
