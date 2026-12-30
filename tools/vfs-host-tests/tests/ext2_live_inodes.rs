//! ext2's own table of live inodes, which the disk-only shim of the other
//! tests replaces, and what the adapter records at an rmdir(2).
#![allow(dead_code)]
#[path = "../../../kernel/src/fs/ext2/fifo_times.rs"]
mod fifo_times;
#[path = "../../../kernel/src/fs/ext2/inode_index.rs"]
mod inode_index;
#[path = "../../../kernel/src/fs/ext2/live_inode.rs"]
mod live_inode;
use crate::fs::attrs::Kuid;
use crate::{
    attrs::InodeAttrs, host_mounts::Fixture, memory::file_map::RemovedFrom, storage::Ext2Inode,
    vfs::{FileSystem, NewNode, Remove},
};
use live_inode::{LiveInodes, MountPin};
use std::sync::Arc;

#[path = "../../../kernel/src/fs/ext2/stopped.rs"]
mod stopped;
#[path = "ext2_stopped.rs"]
mod stopped_mount;
use stopped_mount::{fs_write_raw, slot_for, Ext2Fs, Finalize};
mod writeback {
    pub fn request() {}
    pub fn request_orphan() {}
}
mod adapter {
    pub struct Ext2Adapter;
    impl Ext2Adapter {
        pub fn new(_: super::MountPin) -> crate::adapter::Ext2Adapter {
            crate::adapter::Ext2Adapter::new(crate::host_mounts::MountPin { mount_id: 0, instance: 0 })
        }
    }
}

// An inode that nobody holds leaves the table as others come in, and is
// another incarnation when it comes back. A removed directory holds its
// parent, so `..` still finds it.
#[test]
fn a_removed_directory_keeps_its_parent_in_the_table() {
    let mount = MountPin { mount_id: 1, instance: 1 };
    let (parent, child) = (12, 13);
    for hold in [false, true] {
        let table = LiveInodes::new();
        let removed = table.pin(mount, child, 0, 0).unwrap();
        let handle = table.pin(mount, parent, 0, 0).unwrap();
        let before = handle.object.key.incarnation;
        let kept = hold.then(|| Arc::new(handle.clone()) as Arc<_>);
        removed.map.set_removed(RemovedFrom::new(parent.into(), before, b"d", kept).unwrap());
        drop(handle);
        for ino in 100..200 { drop(table.pin(mount, ino, 0, 0).unwrap()); }
        assert_eq!(table.get(parent).is_some(), hold);
        let from = removed.map.removed().unwrap();
        let again = table.pin(mount, parent, 0, 0).unwrap();
        assert_eq!(again.object.key.incarnation == from.incarnation, hold);
        drop(again);
        // The hold ends with the removed directory.
        let object = removed.object.clone();
        drop(removed);
        table.remove(&object);
        drop(object);
        assert!(table.get(parent).unwrap().unused());
    }
}

/// Pages in memory, with one that was not written, keep a filesystem that is
/// unmounted only as long as a file of it is open.
#[test]
fn pages_do_not_keep_a_filesystem_that_is_gone() {
    use crate::memory::file_map::bind_host;
    let mount = MountPin { mount_id: 1, instance: 1 };
    // The host's ext2 maps nothing, so the bytes come from another filesystem.
    let fs = crate::tmpfs::Tmpfs::new(4_714_001, crate::vfs::mount_request::TmpfsOptions::default(), crate::statfs_support::BY_ROOT, false).unwrap();
    let ino = fs.create(fs.root().unwrap(), b"f", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    let request = crate::vfs::WriteReq { at: crate::vfs::WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    fs.write(&node, request, &[1; 3 * 4096]).unwrap();
    let table = LiveInodes::new();
    let handle = table.pin(mount, ino as u32, 3 * 4096, 0).unwrap();
    // The table's file has the pages of one that is mapped.
    let vnode = crate::vfs::VNode::shared(
        node.mount, node.ino, node.incarnation, node.size.clone(), Default::default(), node.filesystem.clone(),
        handle.map.clone(), Arc::new(()),
    );
    let mapping = bind_host(Arc::new(vnode), 3 * 4096, true, true, true);
    mapping.store(4096, 7).unwrap();
    let mut budget = 1;
    assert!(table.let_go(&mut budget), "a mapped file");
    drop(mapping);
    assert!(handle.map.nonempty() && handle.map.has_dirty());
    assert!(table.let_go(&mut 64), "an open file");
    assert!(handle.map.has_dirty(), "the pages of an open file are read");
    drop(handle);
    assert!(table.is_pinned());
    let mut passes = 0;
    while table.let_go(&mut { 1 }) {
        passes += 1;
        assert!(passes <= 3);
    }
    assert!(!table.is_pinned());
}

#[test]
fn an_rmdir_records_the_place_of_a_held_directory() {
    use crate::storage::recorded;
    let disk = Fixture::new();
    let fs = crate::adapter::Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let dir = |at, name: &[u8]| fs.create(at, name, NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).unwrap();
    let parent = dir(root, b"parent");
    for held in [false, true] {
        let child = dir(parent, b"child");
        recorded::hold(held.then_some(child));
        let attrs = fs.getattr(parent).unwrap().attrs;
        fs.remove(parent, b"child", Remove { directory: true, expected: child, owner: Kuid::ROOT, parent: attrs }).unwrap();
        let from = recorded::take().map(|from| from.downcast::<Box<RemovedFrom>>().unwrap());
        assert_eq!(from.is_some(), held);
        if let Some(from) = from {
            assert_eq!((from.parent, from.name.as_slice()), (parent, &b"child"[..]));
            assert_eq!(from.incarnation, fs.open(parent).unwrap().incarnation);
        }
    }
}
