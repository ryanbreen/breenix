//! Whether a directory's listing stamps its access time, on the production
//! descriptor and mount table. The directory keeps its mount in the
//! descriptor's object, where a file keeps it in the open file description.
use crate::fd::{DirectoryFile, FdKind, FileDescriptor};
use crate::fs::attrs::MountFlags;
use crate::fs::vfs::{file::OpenFile, mount_table::{Entry, MountTable}};
use crate::sync::SpinLock;
use alloc::sync::Arc;

#[test]
fn a_listing_through_a_read_only_mount_is_no_access() {
    let mut table = MountTable::new();
    // A mount, and a read-only bind of it.
    for (id, path, read_only) in [(1, "/", false), (2, "/view", true)] {
        let flags = MountFlags { read_only, ..MountFlags::default() };
        let cover = (id == 2).then_some((1, 5));
        table.insert(Entry::new(id, path.into(), "breenfs", flags, (), 2, cover, cover).unwrap()).unwrap();
    }
    let open = |mount, status| {
        let directory = DirectoryFile {
            open: OpenFile, inode_num: 7, namespace_mount: mount, position: 0, ended: None,
            mount_pin: table.pin(mount).unwrap(),
        };
        FileDescriptor::try_opened(FdKind::Directory(Arc::new(SpinLock::new(directory))), status).unwrap()
    };
    assert!(open(1, 0).updates_atime());
    assert!(!open(2, 0).updates_atime());
    assert!(!open(1, crate::syscall::fs::O_NOATIME).updates_atime());
}
