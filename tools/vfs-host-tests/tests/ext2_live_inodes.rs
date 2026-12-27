//! ext2's own table of live inodes, which the disk-only shim of the other
//! tests replaces, and what the adapter records at an rmdir(2).
#![allow(dead_code)]
#[path = "../../../kernel/src/fs/ext2/fifo_times.rs"]
mod fifo_times;
#[path = "../../../kernel/src/fs/ext2/inode_index.rs"]
mod inode_index;
#[path = "../../../kernel/src/fs/ext2/live_inode.rs"]
mod live_inode;
use crate::{
    attrs::InodeAttrs, host_mounts::Fixture, memory::file_map::RemovedFrom, storage::Ext2Inode,
    vfs::{FileSystem, NewNode, Remove},
};
use live_inode::{LiveInodes, MountPin};
use std::sync::Arc;

pub struct Ext2Fs { mount_id: usize, mount_pin: MountPin }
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
        let removed = table.pin(mount, child, 0).unwrap();
        let handle = table.pin(mount, parent, 0).unwrap();
        let before = handle.object.key.incarnation;
        let kept = hold.then(|| Arc::new(handle.clone()) as Arc<_>);
        removed.map.set_removed(RemovedFrom::new(parent.into(), before, b"d", kept).unwrap());
        drop(handle);
        for ino in 100..200 { drop(table.pin(mount, ino, 0).unwrap()); }
        assert_eq!(table.get(parent).is_some(), hold);
        let from = removed.map.removed().unwrap();
        let again = table.pin(mount, parent, 0).unwrap();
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
        fs.remove(parent, b"child", Remove { directory: true, expected: child, owner: 0, parent: attrs }).unwrap();
        let from = recorded::take().map(|from| from.downcast::<Box<RemovedFrom>>().unwrap());
        assert_eq!(from.is_some(), held);
        if let Some(from) = from {
            assert_eq!((from.parent, from.name.as_slice()), (parent, &b"child"[..]));
            assert_eq!(from.incarnation, fs.open(parent).unwrap().incarnation);
        }
    }
}
