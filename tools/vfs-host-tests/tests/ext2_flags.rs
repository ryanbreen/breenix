//! DEV-618 K35 on ext2: inode flags live in i_flags at their own values
//! (ioctl_iflags(2)), a stale expectation leaves them as they were, and they survive
//! a fresh adapter over the same disk.
use crate::{
    adapter::Ext2Adapter,
    attrs::{inode_flags, InodeAttrs},
    errno::Errno,
    host_mounts::Fixture,
    syscall_errno::{EAGAIN, EINVAL},
    vfs::{FileSystem, NewNode},
};

#[test]
fn ext2_keeps_inode_flags_in_i_flags() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let ino = fs.create(root, b"flagged", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    assert_eq!(fs.inode_flags(), inode_flags::SUPPORTED);
    assert_eq!(fs.getattr(ino).unwrap().flags, 0);
    assert_eq!(fs.set_inode_flags(ino, inode_flags::NODUMP, 0), Err(Errno(EAGAIN)));
    assert_eq!(fs.set_inode_flags(ino, 0, 0x8000), Err(Errno(EINVAL)));
    fs.set_inode_flags(ino, 0, inode_flags::IMMUTABLE | inode_flags::NODUMP).unwrap();
    assert_eq!(fs.getattr(ino).unwrap().flags, inode_flags::IMMUTABLE | inode_flags::NODUMP);
    drop(fs);
    let fs = Ext2Adapter::new(disk.pin());
    assert_eq!(fs.getattr(ino).unwrap().flags, inode_flags::IMMUTABLE | inode_flags::NODUMP);
    fs.set_inode_flags(ino, inode_flags::IMMUTABLE | inode_flags::NODUMP, inode_flags::APPEND).unwrap();
    assert_eq!(fs.getattr(ino).unwrap().flags, inode_flags::APPEND);
}
