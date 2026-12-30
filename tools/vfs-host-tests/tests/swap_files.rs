//! What swapon(2) and O_DIRECT ask of a filesystem, for each one that keeps
//! files on a disk.
use crate::{
    attrs::InodeAttrs,
    block::cache::BufferCache,
    breenfs::vfs::BreenFs,
    errno::Errno,
    host_mounts::Fixture,
    read_conformance::NoWait,
    syscall_errno::*,
    vfs::{swap_files, FileSystem, NewNode, Remove, VNode, WriteAt, WriteReq},
};
use std::sync::Arc;

fn write(fs: &dyn FileSystem, node: &VNode, at: WriteAt, bytes: &[u8]) -> Result<u64, Errno> {
    fs.write(node, WriteReq { at, limit: u64::MAX, clear_setid: false }, bytes)
        .map(|done| done.offset)
        .map_err(|error| error.errno())
}

fn remove(fs: &dyn FileSystem, dir: u64, name: &[u8]) -> Result<(), Errno> {
    if let Some(done) = fs.unlink_file(dir, name, &|_, _| Ok(())) {
        return done;
    }
    let victim = fs.getattr(fs.lookup(dir, name)?)?;
    let parent = fs.getattr(dir)?.attrs;
    fs.remove(dir, name, Remove { directory: false, expected: victim.ino, owner: victim.attrs.uid, parent })
}

/// `holes`: whether a file here can have one.
pub fn check(fs: &dyn FileSystem, holes: bool) {
    let root = fs.root().unwrap();
    let make = |name: &[u8]| {
        fs.open(fs.create(root, name, NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap()).unwrap()
    };
    let size = |node: &VNode| fs.getattr(node.ino).unwrap().size;

    // open(2), O_DIRECT: the place of an append is the end of the file.
    let node = make(b"direct");
    let append = WriteAt::AlignedAppend(512);
    assert_eq!(write(fs, &node, append, &[1; 512]), Ok(0));
    write(fs, &node, WriteAt::Append, &[2]).unwrap();
    assert_eq!(write(fs, &node, append, &[3; 512]), Err(Errno(EINVAL)));
    assert_eq!(size(&node), 513, "a refused write changed the file");
    // Another description makes the end a multiple again.
    write(fs, &node, WriteAt::Offset(513), &[4; 511]).unwrap();
    assert_eq!(write(fs, &node, append, &[5; 512]), Ok(1024));
    assert_eq!(size(&node), 1536);

    // A block past a hole, and then one in it.
    let area = make(b"area");
    write(fs, &area, WriteAt::Offset(0), &[6; 4096]).unwrap();
    write(fs, &area, WriteAt::Offset(3 * 4096), &[6; 4096]).unwrap();
    assert_eq!(fs.is_whole(&area), Ok(!holes));
    write(fs, &area, WriteAt::Offset(4096), &[6; 8192]).unwrap();
    assert_eq!(fs.is_whole(&area), Ok(true));

    // An active one keeps its name.
    let kept = swap_files::keep(area.mount, area.ino).unwrap();
    assert_eq!(swap_files::keep(area.mount, area.ino).unwrap_err(), Errno(EBUSY));
    assert_eq!(remove(fs, root, b"area"), Err(Errno(EPERM)));
    assert_eq!(fs.lookup(root, b"area"), Ok(area.ino));
    remove(fs, root, b"direct").unwrap();
    drop(kept);
    remove(fs, root, b"area").unwrap();
    // One that was removed first is seen by the look after `keep`.
    let _kept = swap_files::keep(area.mount, area.ino).unwrap();
    assert_eq!(fs.getattr(area.ino).unwrap().nlink, 0);
}

/// open(2): a swap file is not cut (ETXTBSY), nor is it written, but by the
/// thread of the loop device that has it.
pub fn check_writes(fs: &dyn FileSystem) {
    let ino = fs.create(fs.root().unwrap(), b"full", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    write(fs, &node, WriteAt::Offset(0), &[6; 4096]).unwrap();
    let kept = swap_files::keep(node.mount, ino).unwrap();
    assert_eq!(write(fs, &node, WriteAt::Offset(0), &[7]), Err(Errno(ETXTBSY)));
    assert_eq!(write(fs, &node, WriteAt::Append, &[7]), Err(Errno(ETXTBSY)));
    assert_eq!(fs.resize(&node, 0, false, &|_| Ok(())), Err(Errno(ETXTBSY)));
    assert_eq!(fs.fallocate(&node, 0, 0, 8192, false), Err(Errno(ETXTBSY)));
    let worker = crate::block::stacked::Worker::enter(crate::fs::breenfs::node_cache::thread_token()).unwrap();
    assert_eq!(write(fs, &node, WriteAt::Offset(0), &[8; 4096]), Ok(0));
    drop((worker, kept));
    assert_eq!(fs.getattr(ino).unwrap().size, 4096);
    fs.resize(&node, 0, false, &|_| Ok(())).unwrap();
}

#[test]
fn ext2_keeps_a_swap_file() {
    let disk = Fixture::new();
    let fs = crate::adapter::Ext2Adapter::new(disk.pin());
    check(&fs, true);
    check_writes(&fs);
}

#[test]
fn breenfs_keeps_a_swap_file() {
    let disk = crate::writable_owner::fixture();
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(NoWait)), 4_714, 1).unwrap();
    check(&*fs, true);
}

/// mount(2) of a disk whose filesystem was found in the table and unmounted
/// before the new mount got there.
#[test]
fn a_stopped_filesystem_gets_no_new_mount() {
    use crate::vfs::mount_table::{Entry, MountTable};
    let entry = |id: usize, bind| {
        let mut entry = Entry::new(id, format!("/{id}").into_bytes(), "ext4", Default::default(), (), 2, Some((1, id as u64)), Some((1, 2))).unwrap();
        entry.bind = bind;
        entry
    };
    let mut table = MountTable::new();
    table.insert(entry(5, None)).unwrap();
    table.insert_beside(entry(6, Some((5, 2)))).unwrap();
    for id in [6, 5] {
        drop(table.remove(id, false).unwrap());
    }
    assert_eq!(table.insert_beside(entry(8, Some((5, 2)))), Err(Errno(EBUSY)));
}
