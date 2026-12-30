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
use std::sync::{atomic::Ordering, Arc};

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

/// A file of one page, mapped with room for more.
fn mapped(table: &LiveInodes, mount: MountPin) -> (live_inode::FileHandle, crate::memory::file_map::HostBinding) {
    let handle = table.pin(mount, 12, 4096, 0).unwrap();
    let vnode = crate::vfs::VNode::shared(
        1, 12, 1, handle.size.clone(), Default::default(), handle.filesystem.clone(), handle.map.clone(), Arc::new(()),
    );
    let mapping = crate::memory::file_map::bind_unpopulated(Arc::new(vnode), 8 * 4096);
    (handle, mapping)
}

/// A fault on a page that the file has, and its cache not yet, sleeps until the cache
/// comes to the size. Whoever published that sees to it, however the call ends.
#[test]
fn a_size_that_is_published_takes_the_cache_along_when_the_call_fails() {
    let mount = MountPin { mount_id: 1, instance: 1 };
    let table = LiveInodes::new();
    let (handle, _mapping) = mapped(&table, mount);
    let sleeps = || handle.map.growth_to_wait_for(|| handle.size.load(Ordering::Acquire));
    // fallocate(2)'s last batch, after which the inode cannot be read.
    table.publish_size(12, 3 * 4096);
    assert_eq!(sleeps(), None, "nobody ends this sleep");
    // What fails between the size and the cache, inside another change of the size.
    let fails = |size| {
        let sizing = handle.sizing();
        sizing.publish(size);
        Err::<(), _>(sleeps().expect("a fault waits for the end of the change"))
    };
    let outer = handle.sizing();
    let seen = fails(4 * 4096).unwrap_err();
    assert_eq!(sleeps(), Some(seen), "the cache came to the size before the outer change ended");
    drop(outer);
    assert_eq!(sleeps(), None);
    assert_ne!(handle.map.sized().seq(), seen, "nobody wakes the fault");
    // The inode got its size, and the write failed after that. The next open finds it.
    drop(table.pin(mount, 12, 5 * 4096, 0).unwrap());
    assert_eq!((handle.size.load(Ordering::Acquire), sleeps()), (5 * 4096, None));
}

/// The size that a fault read can be gone before it sleeps. It has then to sleep with a
/// number from before that, which has moved.
#[test]
fn a_fault_sleeps_with_a_number_from_before_the_sizes() {
    let table = LiveInodes::new();
    let (handle, _mapping) = mapped(&table, MountPin { mount_id: 1, instance: 1 });
    let seen = handle.map.growth_to_wait_for(|| {
        let sizing = handle.sizing();
        sizing.publish(3 * 4096);
        let size = handle.size.load(Ordering::Acquire);
        drop(sizing);
        handle.resized(4096);
        size
    });
    assert_ne!(seen, Some(handle.map.sized().seq()), "the file has grown and shrunk, and nobody ends this sleep");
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
