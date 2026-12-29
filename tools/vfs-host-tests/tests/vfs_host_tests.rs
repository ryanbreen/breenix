use crate::fs::attrs::{Kgid, Kuid};
use crate::{
    adapter::Ext2Adapter,
    attrs::InodeAttrs,
    errno::Errno,
    host_mounts::Fixture,
    syscall_errno::*,
    vfs::{
        FileSystem, NewNode, NodeKind, Remove, RenameMode, SetAttr, Timestamp, WriteAt, WriteReq,
        WriteResult, Xattr, XattrSet,
    },
};

fn attrs(mode: u32) -> InodeAttrs {
    InodeAttrs::new(mode, 70000, 80000)
}
fn regular(fs: &dyn FileSystem, dir: u64, name: &[u8]) -> u64 {
    fs.create(
        dir,
        name,
        NewNode::Regular {
            attrs: attrs(0o640),
        },
    )
    .unwrap()
}

fn removal(fs: &dyn FileSystem, dir: u64, expected: u64, directory: bool) -> Remove {
    Remove {
        directory,
        expected,
        owner: fs.getattr(expected).unwrap().attrs.uid,
        parent: fs.getattr(dir).unwrap().attrs,
    }
}

#[test]
fn kf_dense_seek_and_noatime_owner() {
    use crate::open_directory::{check_open_access, O_NOATIME};
    use crate::permissions::Credentials;
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"dense");
    let node = fs.open(ino).unwrap();
    fs.resize(&node, 101, false, &|_| Ok(())).unwrap();
    assert_eq!(fs.seek_region(&node, 99, true), Ok(99));
    assert_eq!(fs.seek_region(&node, 99, false), Ok(101));
    assert_eq!(fs.seek_region(&node, 101, false), Err(Errno(ENXIO)));
    let attrs = fs.getattr(ino).unwrap().attrs;
    let mut cred = Credentials::kernel();
    assert_eq!(check_open_access(attrs, O_NOATIME, &cred), Ok(()));
    cred = Credentials::user(attrs.uid.number(), 0);
    assert_eq!(check_open_access(attrs, O_NOATIME, &cred), Ok(()));
    cred.euid = Kuid::stored(cred.euid.number() + 1);
    cred.egid = attrs.gid;
    assert_eq!(check_open_access(attrs, O_NOATIME, &cred), Err(EPERM as u64));
}

#[test]
fn chown_clears_setid_through_setattr() {
    use crate::vfs::attributes::{attribute_change, AttributeChange};
    use crate::permissions::Credentials;
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let root = fs.root().unwrap();
    let file = regular(fs, root, b"setid");
    fs.setattr(file, SetAttr { mode: Some(0o6755), ..SetAttr::default() }).unwrap();
    let before = fs.getattr(file).unwrap();
    let request = attribute_change(before.attrs, AttributeChange::Owner(Some(Kuid::stored(90000)), Some(Kgid::stored(90001))),
        &Credentials::kernel()).unwrap();
    fs.setattr(file, request).unwrap();
    let after = fs.getattr(file).unwrap();
    assert_eq!((after.attrs.uid, after.attrs.gid), (Kuid::stored(90000), Kgid::stored(90001)));
    assert_eq!(after.attrs.mode, 0o100755);
    assert_eq!(after.times.ctime.sec, 1);

    let mut owner = Credentials::user(90000, 90001);
    assert_eq!(attribute_change(after.attrs, AttributeChange::Owner(Some(Kuid::stored(42)), None), &owner), Err(Errno(EPERM)));
    assert_eq!(attribute_change(after.attrs, AttributeChange::Owner(None, Some(Kgid::stored(42))), &owner), Err(Errno(EPERM)));
    let mode = attribute_change(after.attrs, AttributeChange::Mode(0o6755), &owner).unwrap();
    fs.setattr(file, mode).unwrap();
    // Changing ownership invalidates a previously checked request. It must
    // refuse rather than apply permission bits based on the previous owner.
    assert_eq!(fs.setattr(file, request), Err(Errno(EAGAIN)));
    let fresh = fs.getattr(file).unwrap();
    let keep = attribute_change(fresh.attrs, AttributeChange::Owner(None, None), &owner).unwrap();
    fs.setattr(file, keep).unwrap();
    assert_eq!(fs.getattr(file).unwrap().attrs.mode, 0o100755);

    let dir = fs.create(root, b"inherit", NewNode::Directory { attrs: attrs(0o2775) }).unwrap();
    let change = attribute_change(fs.getattr(dir).unwrap().attrs,
        AttributeChange::Owner(Some(Kuid::stored(90000)), Some(Kgid::stored(90001))), &Credentials::kernel()).unwrap();
    fs.setattr(dir, change).unwrap();
    assert_eq!(fs.getattr(dir).unwrap().attrs.mode, 0o042775);
    owner.egid = Kgid::stored(42);
    let mode = attribute_change(fs.getattr(dir).unwrap().attrs, AttributeChange::Mode(0o2775), &owner).unwrap();
    fs.setattr(dir, mode).unwrap();
    assert_eq!(fs.getattr(dir).unwrap().attrs.mode, 0o040775);
}

/// Linux 7.0 answers fchmodat2(2) this way for a link, held or not followed. Its owner changes.
#[test]
fn a_symbolic_link_has_an_owner_and_no_mode_to_change() {
    use crate::vfs::attributes::{attribute_change, AttributeChange};
    use crate::permissions::Credentials;
    let link = InodeAttrs::new(0o120777, 90000, 90001);
    let root = Credentials::kernel();
    assert_eq!(attribute_change(link, AttributeChange::Mode(0o600), &root), Err(Errno(EOPNOTSUPP)));
    let change = attribute_change(link, AttributeChange::Owner(Some(Kuid::stored(1)), Some(Kgid::stored(2))), &root).unwrap();
    assert_eq!((change.uid, change.gid, change.mode), (Some(Kuid::stored(1)), Some(Kgid::stored(2)), None));
}

#[test]
fn failed_create_open_leaves_no_name_and_exclusive_retry_succeeds() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let root = fs.root().unwrap();
    let before = fs.statfs().unwrap();
    let policy = |parent: crate::vfs::NodeAttrs| {
        assert_eq!(parent.ino, root);
        Ok(attrs(0)) // The creating open works despite its restrictive mode.
    };
    // The caller receives the prepared VNode before publication and may still
    // fail allocation of its descriptor. No name or inode allocation survives.
    let mut calls = 0;
    assert_eq!(fs.create_open(root, b"exclusive", NodeKind::Regular, &policy, &mut |node| {
        calls += 1;
        assert_eq!(node.mount, disk.pin().mount_id);
        assert_eq!(node.size.load(core::sync::atomic::Ordering::Acquire), 0);
        Err(Errno(ENOMEM))
    }), Err(Errno(ENOMEM)));
    assert_eq!(calls, 1);
    assert_eq!(fs.lookup(root, b"exclusive"), Err(Errno(ENOENT)));
    assert_eq!(fs.statfs().unwrap(), before);

    // A publication I/O failure also leaves the exclusive retry possible.
    disk.fail_next_write();
    assert_eq!(fs.create_open(root, b"exclusive", NodeKind::Regular, &policy, &mut |_| Ok(())), Err(Errno(EIO)));
    assert_eq!(fs.lookup(root, b"exclusive"), Err(Errno(ENOENT)));
    let mut opened = None;
    fs.create_open(root, b"exclusive", NodeKind::Regular, &policy, &mut |node| {
        opened = Some(node);
        Ok(())
    }).unwrap();
    let node = opened.unwrap();
    assert_eq!(fs.lookup(root, b"exclusive"), Ok(node.ino));
    assert_eq!(fs.getattr(node.ino).unwrap().attrs.mode & 0o7777, 0);
    fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, b"prepared").unwrap();
    let mut bytes = [0; 8];
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(8));
    assert_eq!(&bytes, b"prepared");
    assert_eq!(fs.create_open(root, b"exclusive", NodeKind::Regular, &policy, &mut |_| panic!("existing name must not prepare")), Err(Errno(EEXIST)));
}

#[test]
fn socket_create_open_prepares_before_publication_and_pins_unlinked_inode() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let before = fs.statfs().unwrap();
    let policy = |_: crate::vfs::NodeAttrs| Ok(attrs(0o600));
    assert_eq!(fs.create_open(root, b"socket", NodeKind::Socket, &policy,
        &mut |_| Err(Errno(ENOMEM))), Err(Errno(ENOMEM)));
    assert_eq!(fs.lookup(root, b"socket"), Err(Errno(ENOENT)));
    assert_eq!(fs.statfs().unwrap(), before);
    let mut held = None;
    fs.create_open(root, b"socket", NodeKind::Socket, &policy, &mut |node| {
        held = Some(node);
        Ok(())
    }).unwrap();
    let held = held.unwrap();
    assert_eq!(fs.lookup(root, b"socket"), Ok(held.ino));
    assert_eq!(fs.getattr(held.ino).unwrap().kind, NodeKind::Socket);
    fs.remove(root, b"socket", removal(&fs, root, held.ino, false)).unwrap();
    let mut replacement = None;
    fs.create_open(root, b"socket", NodeKind::Socket, &policy, &mut |node| {
        replacement = Some(node);
        Ok(())
    }).unwrap();
    let replacement = replacement.unwrap();
    assert_ne!((held.ino, held.incarnation), (replacement.ino, replacement.incarnation));
    assert_eq!(fs.getattr(held.ino).unwrap().nlink, 0);
}

#[test]
fn timestamp_policy_checks_owner_and_write_access() {
    use crate::vfs::attributes::{timestamp_change, TimesAccess};
    use crate::permissions::Credentials;
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"times-policy");
    let mut writer = Credentials::user(70001, 80000);
    fs.setattr(ino, SetAttr { mode: Some(0o660), ..SetAttr::default() }).unwrap();
    let before = fs.getattr(ino).unwrap();
    let time = Some(Timestamp { sec: 123, nsec: 456 });
    assert_eq!(timestamp_change(before.attrs, time, None, &writer, TimesAccess::Owner), Err(Errno(EPERM)));
    let request = timestamp_change(before.attrs, time, None, &writer, TimesAccess::OwnerOrWrite).unwrap();
    fs.setattr(ino, request).unwrap();
    let after = fs.getattr(ino).unwrap();
    assert_eq!(after.times.atime, Timestamp { sec: 123, nsec: 0 });
    assert_eq!(after.times.mtime, before.times.mtime);
    writer.egid = Kgid::stored(80001);
    assert_eq!(timestamp_change(after.attrs, time, time, &writer, TimesAccess::OwnerOrWrite), Err(Errno(EACCES)));
    writer.euid = Kuid::stored(70000);
    assert!(timestamp_change(after.attrs, time, time, &writer, TimesAccess::Owner).is_ok());
    assert_eq!(fs.getattr(ino).unwrap(), after);
}

#[test]
fn directory_links_and_descendant_renames_are_refused() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let root = fs.root().unwrap();
    let parent = fs.create(root, b"parent", NewNode::Directory { attrs: attrs(0o755) }).unwrap();
    let child = fs.create(parent, b"child", NewNode::Directory { attrs: attrs(0o755) }).unwrap();
    let before = fs.getattr(parent).unwrap();
    assert_eq!(fs.link(parent, root, b"alias", &|_, _| Ok(())), Err(Errno(EPERM)));
    assert_eq!(fs.lookup(root, b"alias"), Err(Errno(ENOENT)));
    for destination in [parent, child] {
        assert_eq!(fs.rename(root, b"parent", destination, b"cycle", RenameMode::Replace, &|_, _, _, _| Ok(())), Err(Errno(EINVAL)));
        assert_eq!(fs.lookup(root, b"parent"), Ok(parent));
        assert_eq!(fs.lookup(parent, b"child"), Ok(child));
        assert_eq!(fs.lookup(destination, b"cycle"), Err(Errno(ENOENT)));
        assert_eq!(fs.getattr(parent).unwrap(), before);
    }
    let file = regular(fs, parent, b"file");
    // Policy sees current attributes and can refuse before a name changes.
    fs.setattr(parent, SetAttr { mode: Some(0o1777), ..SetAttr::default() }).unwrap();
    fs.setattr(file, SetAttr { uid: Some(Kuid::stored(90001)), ..SetAttr::default() }).unwrap();
    assert_eq!(fs.link(file, parent, b"denied", &|dir, source| {
        assert_eq!(dir.attrs.mode & 0o7777, 0o1777);
        assert_eq!(source.attrs.uid, 90001);
        Err(Errno(EPERM))
    }), Err(Errno(EPERM)));
    assert_eq!(fs.lookup(parent, b"denied"), Err(Errno(ENOENT)));
    assert_eq!(fs.getattr(file).unwrap().nlink, 1);
    let victim = regular(fs, root, b"victim");
    assert_eq!(fs.rename(parent, b"file", root, b"victim", RenameMode::Replace,
        &|from, to, source, dest| {
            assert_eq!(from.attrs.mode & 0o7777, 0o1777);
            assert_eq!(to.ino, root);
            assert_eq!(source.attrs.uid, 90001);
            assert_eq!(dest.unwrap().ino, victim);
            Err(Errno(EPERM))
        }), Err(Errno(EPERM)));
    assert_eq!(fs.lookup(parent, b"file"), Ok(file));
    assert_eq!(fs.lookup(root, b"victim"), Ok(victim));
    fs.link(file, root, b"alias", &|_, _| Ok(())).unwrap();
    fs.rename(parent, b"child", root, b"moved", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    assert_eq!(fs.lookup(root, b"alias"), Ok(file));
    assert_eq!(fs.lookup(root, b"moved"), Ok(child));
}

#[test]
fn rename_noreplace_refuses_existing() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let root = fs.root().unwrap();
    let source = regular(fs, root, b"source");
    let target = regular(fs, root, b"target");
    assert_eq!(
        fs.rename(root, b"source", root, b"target", RenameMode::NoReplace, &|_, _, _, _| Ok(())),
        Err(Errno(EEXIST))
    );
    assert_eq!(fs.lookup(root, b"source"), Ok(source));
    assert_eq!(fs.lookup(root, b"target"), Ok(target));
    assert_eq!(fs.getattr(source).unwrap().nlink, 1);
    assert_eq!(fs.getattr(target).unwrap().nlink, 1);
    assert_eq!(
        fs.rename(root, b"source", root, b"source", RenameMode::NoReplace, &|_, _, _, _| Ok(())),
        Err(Errno(EEXIST))
    );
    assert_eq!(
        fs.rename(root, b"source", root, b"target", RenameMode::Exchange, &|_, _, _, _| Ok(())),
        Err(Errno(EINVAL))
    );
    fs.rename(root, b"source", root, b"fresh", RenameMode::NoReplace, &|_, _, _, _| Ok(()))
        .unwrap();
    assert_eq!(fs.lookup(root, b"source"), Err(Errno(ENOENT)));
    assert_eq!(fs.lookup(root, b"fresh"), Ok(source));
    fs.rename(root, b"fresh", root, b"target", RenameMode::Replace, &|_, _, _, _| Ok(()))
        .unwrap();
    assert_eq!(fs.lookup(root, b"fresh"), Err(Errno(ENOENT)));
    assert_eq!(fs.lookup(root, b"target"), Ok(source));
}

#[test]
fn names_create_lookup_readdir_and_readlink() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let root = fs.root().unwrap();
    let a = attrs(0o750);
    let long_target = vec![b'x'; 120];
    let specs = [
        (
            b"regular".as_slice(),
            NewNode::Regular { attrs: a },
            NodeKind::Regular,
        ),
        (
            b"directory",
            NewNode::Directory { attrs: a },
            NodeKind::Directory,
        ),
        (
            b"symlink",
            NewNode::Symlink {
                attrs: a,
                target: &long_target,
            },
            NodeKind::Symlink,
        ),
        (
            b"character",
            NewNode::CharDevice {
                attrs: a,
                rdev: 0x12345678,
            },
            NodeKind::CharDevice,
        ),
        (
            b"block",
            NewNode::BlockDevice {
                attrs: a,
                rdev: 0x801,
            },
            NodeKind::BlockDevice,
        ),
        (b"fifo", NewNode::Fifo { attrs: a }, NodeKind::Fifo),
        (b"socket", NewNode::Socket { attrs: a }, NodeKind::Socket),
    ];
    let mut expected = std::collections::BTreeMap::new();
    for (name, node, kind) in specs {
        let ino = fs.create(root, name, node).unwrap();
        assert_eq!(fs.lookup(root, name), Ok(ino));
        let meta = fs.getattr(ino).unwrap();
        assert_eq!(meta.ino, ino);
        assert_eq!((meta.attrs.uid, meta.attrs.gid), (a.uid, a.gid));
        assert_eq!(meta.attrs.mode & 0o7777, a.mode);
        assert_eq!(meta.kind, kind);
        assert_eq!(meta.nlink, if kind == NodeKind::Directory { 2 } else { 1 });
        if kind == NodeKind::Symlink {
            assert_eq!(fs.readlink(ino).unwrap(), long_target);
        }
        if kind == NodeKind::CharDevice {
            assert_eq!(meta.rdev, 0x12345678);
        }
        if kind == NodeKind::BlockDevice {
            assert_eq!(meta.rdev, 0x801);
        }
        expected.insert(name.to_vec(), (ino, kind));
    }
    // Names and short symlink targets are bytes, including non-UTF-8.
    let ino = regular(fs, root, b"raw-\xff");
    expected.insert(b"raw-\xff".to_vec(), (ino, NodeKind::Regular));
    let sym = fs
        .create(
            root,
            b"short",
            NewNode::Symlink {
                attrs: a,
                target: b"raw-\xff",
            },
        )
        .unwrap();
    assert_eq!(fs.readlink(sym).unwrap(), b"raw-\xff");
    expected.insert(b"short".to_vec(), (sym, NodeKind::Symlink));
    assert_eq!(fs.lookup(root, b"absent"), Err(Errno(ENOENT)));
    assert_eq!(fs.lookup(ino, b"child"), Err(Errno(ENOTDIR)));
    assert_eq!(
        fs.create(root, b"regular", NewNode::Fifo { attrs: a }),
        Err(Errno(EEXIST))
    );
    assert_eq!(
        fs.create(root, &[b'x'; 256], NewNode::Regular { attrs: a }),
        Err(Errno(ENAMETOOLONG))
    );
    assert_eq!(
        fs.create(root, b"bad\0name", NewNode::Directory { attrs: a }),
        Err(Errno(EINVAL))
    );
    let mut seen = std::collections::BTreeMap::new();
    let mut cookie = 0;
    for _ in 0..expected.len() + 1 {
        let mut accepted = false;
        let next = fs
            .readdir(root, cookie, &mut |entry, _cookie| {
                if accepted {
                    return Ok(false);
                }
                assert!(
                    seen.insert(entry.name, (entry.ino, entry.kind)).is_none(),
                    "duplicate directory entry"
                );
                accepted = true;
                Ok(true)
            })
            .unwrap();
        assert!(next >= cookie);
        cookie = next;
        if !accepted {
            break;
        }
    }
    assert_eq!(seen, expected);
    assert_eq!(fs.readlink(ino), Err(Errno(EINVAL)));
}

/// A directory with a damaged record gives the names before it, and then an
/// error: not the end of the directory, a missing name, or an empty directory.
#[test]
fn a_directory_that_is_damaged_does_not_end_early() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let dir = fs.create(root, b"work", NewNode::Directory { attrs: attrs(0o755) }).unwrap();
    let first = regular(&fs, dir, b"first");
    regular(&fs, dir, b"second");
    let set_record = |name: &[u8], at: usize, bytes: &[u8]| {
        let guard = crate::host_mounts::write_mount(disk.pin()).unwrap();
        let ext2 = guard.as_ref().unwrap();
        let sector = u64::from(ext2.read_inode(dir as u32).unwrap().i_block[0]) * 8;
        let mut data = [0; 512];
        ext2.device.read_block(sector, &mut data).unwrap();
        let record = data.windows(name.len()).position(|found| found == name).unwrap() - 8;
        data[record + at..record + at + bytes.len()].copy_from_slice(bytes);
        ext2.device.write_block(sector, &data).unwrap();
    };
    let list = |cookie| {
        let mut names = Vec::new();
        let end = fs.readdir(dir, cookie, &mut |entry, next| { names.push((entry.name, next)); Ok(true) });
        (names, end)
    };
    // The record's length runs past the directory, is too short, or is
    // shorter than its name.
    for length in [4096u16, 0, 12] {
        set_record(b"second", 4, &length.to_le_bytes());
        let (names, end) = list(2);
        assert_eq!(end, Err(Errno(EIO)), "{length}");
        assert_eq!(names.len(), 1);
        assert_eq!(names[0].0, b"first");
        assert_eq!(list(names[0].1), (Vec::new(), Err(Errno(EIO))));
        assert_eq!(fs.lookup(dir, b"first"), Ok(first));
        assert_eq!(fs.lookup(dir, b"second"), Err(Errno(EIO)));
        assert_eq!(fs.create(dir, b"new", NewNode::Fifo { attrs: attrs(0o640) }), Err(Errno(EIO)));
    }
    // With its one good name deleted, it still is not an empty directory.
    set_record(b"first", 0, &[0; 4]);
    assert_eq!(fs.remove(root, b"work", removal(&fs, root, dir, true)), Err(Errno(EIO)));
    assert_eq!(fs.lookup(root, b"work"), Ok(dir));
}

#[test]
fn names_link_counts_and_typed_removal() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let root = fs.root().unwrap();
    let dir = fs
        .create(
            root,
            b"work",
            NewNode::Directory {
                attrs: attrs(0o755),
            },
        )
        .unwrap();
    let file = regular(fs, dir, b"file");
    assert_eq!(fs.getattr(root).unwrap().nlink, 3);
    assert_eq!(fs.remove(root, b"work", removal(fs, root, dir, false)), Err(Errno(EISDIR)));
    assert_eq!(fs.remove(root, b"work", removal(fs, root, dir, true)), Err(Errno(ENOTEMPTY)));
    assert_eq!(fs.remove(dir, b"file", removal(fs, dir, file, true)), Err(Errno(ENOTDIR)));
    assert_eq!(
        fs.remove(file, b"child", removal(fs, file, file, false)),
        Err(Errno(ENOTDIR))
    );
    fs.link(file, root, b"alias", &|_, _| Ok(())).unwrap();
    assert_eq!(fs.getattr(file).unwrap().nlink, 2);
    fs.remove(dir, b"file", removal(fs, dir, file, false)).unwrap();
    assert_eq!(fs.getattr(file).unwrap().nlink, 1);
    assert_eq!(fs.lookup(root, b"alias"), Ok(file));
    fs.remove(root, b"work", removal(fs, root, dir, true)).unwrap();
    assert_eq!(fs.getattr(root).unwrap().nlink, 2);
    assert_eq!(fs.lookup(root, b"work"), Err(Errno(ENOENT)));
    fs.remove(root, b"alias", removal(fs, root, file, false)).unwrap();
    assert_eq!(fs.lookup(root, b"alias"), Err(Errno(ENOENT)));
}

#[test]
fn mount_inode_attributes_and_open() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    assert_eq!(fs.kind(), Ok("ext2"));
    assert_eq!(fs.read_only(), Ok(false));
    assert!(fs.max_file_size().unwrap() > 0);
    // The image reserve is not enforced by the ext2 allocator.
    crate::host_mounts::write_mount(disk.pin()).unwrap().as_mut().unwrap()
        .superblock.s_r_blocks_count = 9;
    let stat = fs.statfs().unwrap();
    assert_eq!(
        (stat.block_size, stat.blocks, stat.free_blocks),
        (4096, 512, 490)
    );
    assert_eq!(stat.available_blocks, stat.free_blocks);
    let root = fs.root().unwrap();
    let ino = regular(fs, root, b"file");
    fs.setattr(
        ino,
        SetAttr {
            mode: Some(0o604),
            uid: Some(Kuid::stored(90000)),
            gid: Some(Kgid::stored(100000)),
            atime: Some(Timestamp { sec: 123, nsec: 0 }),
            mtime: Some(Timestamp { sec: 456, nsec: 0 }),
            ..SetAttr::default()
        },
    )
    .unwrap();
    let meta = fs.getattr(ino).unwrap();
    assert_eq!(meta.attrs, InodeAttrs::new(0o100604, 90000, 100000));
    assert_eq!((meta.times.atime.sec, meta.times.mtime.sec), (123, 456));
    let node = fs.open(ino).unwrap();
    assert_eq!((node.mount, node.ino), (disk.pin().mount_id, ino));
    assert!(node.incarnation > 0);
    assert_eq!(fs.getattr(u32::MAX as u64 + 1), Err(Errno(ENOENT)));
    fs.sync().unwrap();
}

#[test]
fn append_write_extends_and_reads_back() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"append");
    let node = fs.open(ino).unwrap();
    let other = fs.open(ino).unwrap();
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Offset(0),
                limit: u64::MAX,
                clear_setid: false
            },
            b"hello"
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Ok(5)
    );
    assert_eq!(
        fs.write(
            &other,
            WriteReq {
                at: WriteAt::Append,
                limit: u64::MAX,
                clear_setid: false
            },
            b" world"
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Ok(6)
    );
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Append,
                limit: u64::MAX,
                clear_setid: false
            },
            b"!"
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Ok(1)
    );
    let mut bytes = [0xa5; 20];
    assert_eq!(fs.read(&other, 0, &mut bytes), Ok(12));
    assert_eq!(&bytes[..12], b"hello world!");
    assert_eq!(&bytes[12..], &[0xa5; 8]);
    assert_eq!(fs.read(&node, 12, &mut bytes), Ok(0));
    assert_eq!(fs.read(&node, 6, &mut bytes[..5]), Ok(5));
    assert_eq!(&bytes[..5], b"world");
    assert_eq!(fs.getattr(ino).unwrap().size, 12);
    fs.fsync(&node, false).unwrap();
    fs.fsync(&other, true).unwrap();
    let mut value = [0; 8];
    assert_eq!(
        fs.xattr(
            ino,
            Xattr::Get {
                name: b"user.test",
                value: &mut value
            }
        ),
        Err(Errno(EOPNOTSUPP))
    );
    assert_eq!(
        fs.xattr(ino, Xattr::List { names: &mut value }),
        Err(Errno(EOPNOTSUPP))
    );
    assert_eq!(
        fs.xattr(
            ino,
            Xattr::Set {
                name: b"user.test",
                value: b"value",
                mode: XattrSet::Upsert
            }
        ),
        Err(Errno(EOPNOTSUPP))
    );
    assert_eq!(
        fs.xattr(ino, Xattr::Remove { name: b"user.test" }),
        Err(Errno(EOPNOTSUPP))
    );
}

#[test]
fn resize_shrink_then_grow_reads_zeros() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"resize");
    let node = fs.open(ino).unwrap();
    let data = vec![0x5a; 3 * 4096];
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Offset(0),
                limit: u64::MAX,
                clear_setid: false
            },
            &data
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Ok(data.len())
    );
    // Resize policy runs under mutation exclusion before size or data changes.
    assert_eq!(fs.resize(&node, 37, false, &|current| {
        assert_eq!(current.size, data.len() as u64);
        Err(Errno(EACCES))
    }), Err(Errno(EACCES)));
    assert_eq!(fs.getattr(ino).unwrap().size, data.len() as u64);
    fs.resize(&node, 37, false, &|_| Ok(())).unwrap();
    fs.resize(&node, data.len() as u64, false, &|_| Ok(())).unwrap();
    let mut bytes = vec![0xa5; data.len()];
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(bytes.len()));
    assert_eq!(&bytes[..37], &[0x5a; 37]);
    assert!(bytes[37..].iter().all(|b| *b == 0));
    assert_eq!(fs.getattr(ino).unwrap().size, data.len() as u64);
}

#[test]
fn write_beyond_max_file_size_is_efbig() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"limit");
    let node = fs.open(ino).unwrap();
    let before = fs.getattr(ino).unwrap();
    let free = fs.statfs().unwrap().free_blocks;
    let limit = fs.max_file_size().unwrap();
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Offset(limit),
                limit: u64::MAX,
                clear_setid: false
            },
            b"x"
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Err(Errno(EFBIG))
    );
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Offset(u64::MAX),
                limit: u64::MAX,
                clear_setid: false
            },
            b"x"
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Err(Errno(EFBIG))
    );
    assert_eq!(fs.getattr(ino).unwrap(), before);
    assert_eq!(fs.statfs().unwrap().free_blocks, free);
}

#[test]
fn statfs_free_blocks_fall_after_write() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"space");
    let node = fs.open(ino).unwrap();
    let before = fs.statfs().unwrap();
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Offset(0),
                limit: u64::MAX,
                clear_setid: false
            },
            &vec![1; 8192]
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Ok(8192)
    );
    let after = fs.statfs().unwrap();
    assert_eq!(after.blocks, before.blocks);
    assert_eq!(after.free_blocks, before.free_blocks - 2);
    assert_eq!(after.available_blocks, before.available_blocks - 2);
    fs.sync().unwrap();
}

#[test]
fn setattr_times_round_trip() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"times");
    let before = fs.getattr(ino).unwrap();
    fs.setattr(
        ino,
        SetAttr {
            atime: Some(Timestamp {
                sec: 123456789,
                nsec: 123456789,
            }),
            mtime: Some(Timestamp {
                sec: 234567890,
                nsec: 999999999,
            }),
            ..SetAttr::default()
        },
    )
    .unwrap();
    let after = fs.getattr(ino).unwrap();
    assert_eq!(
        after.times.atime,
        Timestamp {
            sec: 123456789,
            nsec: 0
        }
    );
    assert_eq!(
        after.times.mtime,
        Timestamp {
            sec: 234567890,
            nsec: 0
        }
    );
    assert_eq!(after.attrs, before.attrs);
    assert_eq!(
        fs.setattr(
            ino,
            SetAttr {
                mode: Some(0o777),
                mtime: Some(Timestamp {
                    sec: 1,
                    nsec: 1_000_000_000
                }),
                ..SetAttr::default()
            }
        ),
        Err(Errno(EINVAL))
    );
    assert_eq!(fs.getattr(ino).unwrap(), after);
}

#[test]
fn read_only_mount_write_is_erofs() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"readonly");
    let node = fs.open(ino).unwrap();
    disk.remount_read_only();
    assert_eq!(fs.read_only(), Ok(true));
    assert!(fs.statfs().unwrap().flags.read_only);
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Offset(0),
                limit: u64::MAX,
                clear_setid: false
            },
            b"x"
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Err(Errno(EROFS))
    );
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Append,
                limit: u64::MAX,
                clear_setid: false
            },
            b"x"
        ).map_err(|error| error.errno())
        .map(|r| r.bytes),
        Err(Errno(EROFS))
    );
    assert_eq!(fs.resize(&node, 1, false, &|_| Ok(())), Err(Errno(EROFS)));
    assert_eq!(
        fs.setattr(
            ino,
            SetAttr {
                mode: Some(0o777),
                ..SetAttr::default()
            }
        ),
        Err(Errno(EROFS))
    );
    assert_eq!(fs.getattr(ino).unwrap().size, 0);
}

#[test]
fn getdents_cookie_survives_concurrent_unlink() {
    use crate::{
        ext2::{generation::Namespace, live_inode::FileHandle},
        host_mounts::write_mount,
        vfs::file::OpenFile,
    };
    use std::{collections::BTreeMap, sync::Arc};

    let disk = Fixture::new();
    let fs: Arc<dyn FileSystem> = Arc::new(Ext2Adapter::new(disk.pin()));
    let generation = fs
        .create(
            2,
            b"generation",
            NewNode::Directory {
                attrs: attrs(0o755),
            },
        )
        .unwrap();
    // The physical parent is inode 2; the selected namespace's parent is itself.
    let ns = Namespace {
        root: generation as u32,
        ..Namespace::RAW
    };
    write_mount(disk.pin())
        .unwrap()
        .as_mut()
        .unwrap()
        .host_set_namespace(ns);
    let mut expected = BTreeMap::new();
    for name in [b"a".as_slice(), b"b", b"pending", b"c", b"d"] {
        expected.insert(
            name.to_vec(),
            (regular(fs.as_ref(), generation, name), NodeKind::Regular),
        );
    }
    expected.insert(b".".to_vec(), (generation, NodeKind::Directory));
    expected.insert(b"..".to_vec(), (u64::from(ns.root), NodeKind::Directory));
    let node = fs.open(generation).unwrap();
    let pin = node.pin::<FileHandle>().expect("ext2 inode pin");
    assert_eq!(pin.object.key.incarnation, node.incarnation);
    assert!(node.pin::<u64>().is_none());
    let file = OpenFile::new(fs.clone(), node);
    assert_eq!(file.dirents(0, &mut |_, _| Ok(false)), Ok(0));
    let mut seen = Vec::new();
    let cookie = file
        .dirents(0, &mut |entry, _cookie| {
            if seen.len() == 4 {
                return Ok(false);
            }
            seen.push(entry);
            Ok(true)
        })
        .unwrap();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0].name, b".");
    assert_eq!(
        (seen[1].name.as_slice(), seen[1].ino),
        (b"..".as_slice(), u64::from(ns.root))
    );
    let returned = seen[2].name.clone();
    assert_ne!(returned, b"pending");
    fs.remove(generation, &returned, removal(fs.as_ref(), generation, seen[2].ino, false)).unwrap();
    fs.remove(generation, b"pending", removal(fs.as_ref(), generation, expected[b"pending".as_slice()].0, false)).unwrap();
    expected.remove(b"pending".as_slice());
    // Larger than either freed slot, so ext2 inserts it beyond the saved cookie.
    let created = b"created-with-a-long-name-that-does-not-fit-unlinked-slots";
    expected.insert(
        created.to_vec(),
        (regular(fs.as_ref(), generation, created), NodeKind::Regular),
    );
    let mut pos = cookie;
    for _ in 0..expected.len() + 1 {
        let mut count = 0;
        let next = file
            .dirents(pos, &mut |entry, _cookie| {
                if count == 2 {
                    return Ok(false);
                }
                count += 1;
                seen.push(entry);
                Ok(true)
            })
            .unwrap();
        assert!(next >= pos);
        pos = next;
        if count == 0 {
            break;
        }
    }
    let mut actual = BTreeMap::new();
    for entry in seen {
        assert!(
            actual.insert(entry.name, (entry.ino, entry.kind)).is_none(),
            "repeated name after cookie resume"
        );
    }
    assert_eq!(actual, expected);
    let mut dots = Vec::new();
    let after_dots = file
        .dirents(0, &mut |entry, _cookie| {
            if dots.len() == 2 {
                return Ok(false);
            }
            dots.push(entry);
            Ok(true)
        })
        .unwrap();
    assert!(after_dots >= 2);
    assert_eq!(
        dots.iter()
            .map(|e| (e.name.as_slice(), e.ino))
            .collect::<Vec<_>>(),
        vec![
            (b".".as_slice(), generation),
            (b"..".as_slice(), generation)
        ]
    );
    let mut parent_only = Vec::new();
    let after_parent = file
        .dirents(1, &mut |entry, _cookie| {
            if !parent_only.is_empty() {
                return Ok(false);
            }
            parent_only.push(entry);
            Ok(true)
        })
        .unwrap();
    assert!(after_parent >= 2);
    assert_eq!(parent_only, dots[1..]);
}

#[test]
fn append_reports_offset_and_clears_setid() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let ino = regular(fs, fs.root().unwrap(), b"append-mode");
    let node = fs.open(ino).unwrap();
    let other = fs.open(ino).unwrap();
    let req = |clear_setid| WriteReq {
        at: WriteAt::Append,
        limit: u64::MAX,
        clear_setid,
    };
    fs.setattr(
        ino,
        SetAttr {
            mode: Some(0o6750),
            ..SetAttr::default()
        },
    )
    .unwrap();
    assert_eq!(
        fs.write(&other, req(false), b"first").map_err(|error| error.errno()),
        Ok(WriteResult {
            offset: 0,
            bytes: 5,
            limited: false
        })
    );
    assert_eq!(fs.getattr(ino).unwrap().attrs.mode & 0o7777, 0o6750);
    // node caches its opening size: append must choose the current inode's EOF.
    assert_eq!(
        fs.write(&node, req(true), b"!").map_err(|error| error.errno()),
        Ok(WriteResult {
            offset: 5,
            bytes: 1,
            limited: false
        })
    );
    assert_eq!(fs.getattr(ino).unwrap().attrs.mode & 0o7777, 0o750);
    let mut bytes = [0; 6];
    assert_eq!(fs.read(&other, 0, &mut bytes), Ok(6));
    assert_eq!(&bytes, b"first!");
    fs.setattr(
        ino,
        SetAttr {
            mode: Some(0o6750),
            ..SetAttr::default()
        },
    )
    .unwrap();
    fs.resize(&node, 3, false, &|_| Ok(())).unwrap();
    assert_eq!(fs.getattr(ino).unwrap().attrs.mode & 0o7777, 0o6750);
    fs.resize(&node, 8, true, &|_| Ok(())).unwrap();
    assert_eq!(fs.getattr(ino).unwrap().attrs.mode & 0o7777, 0o750);
}

#[test]
fn write_limit_clamps_and_reports_limited() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let ino = regular(fs, fs.root().unwrap(), b"write-limit");
    let node = fs.open(ino).unwrap();
    let other = fs.open(ino).unwrap();
    let req = |at, limit| WriteReq {
        at,
        limit,
        clear_setid: true,
    };
    assert_eq!(
        fs.write(&other, req(WriteAt::Offset(0), 8), b"abcdef").map_err(|error| error.errno()),
        Ok(WriteResult {
            offset: 0,
            bytes: 6,
            limited: false
        })
    );
    assert_eq!(
        fs.write(&node, req(WriteAt::Append, 8), b"ghij").map_err(|error| error.errno()),
        Ok(WriteResult {
            offset: 6,
            bytes: 2,
            limited: true
        })
    );
    fs.setattr(
        ino,
        SetAttr {
            mode: Some(0o6750),
            ..SetAttr::default()
        },
    )
    .unwrap();
    let before = fs.getattr(ino).unwrap();
    let free = fs.statfs().unwrap().free_blocks;
    for at in [WriteAt::Append, WriteAt::Offset(8), WriteAt::Offset(9)] {
        assert_eq!(fs.write(&node, req(at, 8), b"x").map_err(|error| error.errno()), Err(Errno(EFBIG)));
    }
    assert_eq!(
        fs.write(&node, req(WriteAt::Offset(9), 8), b"").map_err(|error| error.errno()),
        Ok(WriteResult {
            offset: 9,
            bytes: 0,
            limited: false
        })
    );
    assert_eq!(fs.getattr(ino).unwrap(), before);
    assert_eq!(fs.statfs().unwrap().free_blocks, free);
    // Explicit-offset writes use the same clamp and preserve the tail.
    assert_eq!(
        fs.write(&node, req(WriteAt::Offset(2), 4), b"XYZ").map_err(|error| error.errno()),
        Ok(WriteResult {
            offset: 2,
            bytes: 2,
            limited: true
        })
    );
    let mut bytes = [0; 8];
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(8));
    assert_eq!(&bytes, b"abXYefgh");
}

#[test]
fn read_moves_stale_atime_only() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let ino = regular(fs, fs.root().unwrap(), b"read-atime");
    let node = fs.open(ino).unwrap();
    fs.write(
        &node,
        WriteReq {
            at: WriteAt::Offset(0),
            limit: u64::MAX,
            clear_setid: false,
        },
        b"data",
    ).map_err(|error| error.errno())
    .unwrap();
    // The host clock is 1. Write exact times without setattr changing ctime.
    let set_times = |atime, mtime, ctime| {
        let mut guard = crate::host_mounts::write_mount(disk.pin()).unwrap();
        let storage = guard.as_mut().unwrap();
        let mut inode = storage.read_inode(ino as u32).unwrap();
        inode.i_atime = atime;
        inode.i_mtime = mtime;
        inode.i_ctime = ctime;
        storage.write_inode(ino as u32, &inode).unwrap();
    };
    let mut bytes = [0; 4];
    set_times(0, 0, 0);
    assert_eq!(fs.read(&node, 4, &mut bytes), Ok(0));
    assert_eq!(fs.getattr(ino).unwrap().times.atime.sec, 0);
    assert_eq!(fs.read(&node, 0, &mut bytes[..0]), Ok(0));
    assert_eq!(fs.getattr(ino).unwrap().times.atime.sec, 0);
    let before = fs.getattr(ino).unwrap();
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(4));
    assert_eq!(&bytes, b"data");
    let after = fs.getattr(ino).unwrap();
    assert_eq!(after.times.atime.sec, 1);
    assert_eq!(after.times.mtime, before.times.mtime);
    assert_eq!(after.times.ctime, before.times.ctime);
    assert_eq!(after.attrs, before.attrs);
    assert_eq!(node.times.lock().atime.sec, 1);
    set_times(2, 0, 0);
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(4));
    assert_eq!(fs.getattr(ino).unwrap().times.atime.sec, 2);
    set_times(0, 0, 0);
    disk.fail_next_write();
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(4));
    assert_eq!(&bytes, b"data");
    assert_eq!(fs.getattr(ino).unwrap().times.atime.sec, 0);
    disk.remount_read_only();
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(4));
    assert_eq!(fs.getattr(ino).unwrap().times.atime.sec, 0);
}

#[test]
fn fsize_refusal_is_distinct_from_filesystem_efbig() {
    use crate::vfs::WriteError;
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"fsize-signal");
    let node = fs.open(ino).unwrap();
    let req = |at, limit| WriteReq { at, limit, clear_setid: false };
    let short = fs.write(&node, req(WriteAt::Offset(0), 2), b"abcd").unwrap();
    assert_eq!(short.bytes, 2);
    for at in [WriteAt::Append, WriteAt::Offset(2)] {
        assert_eq!(fs.write(&node, req(at, 2), b"x"), Err(WriteError::FileSizeLimit));
    }
    assert_eq!(fs.write(&node, req(WriteAt::Offset(fs.max_file_size().unwrap()), u64::MAX), b"x"),
        Err(WriteError::Filesystem(Errno(EFBIG))));
}

#[test]
fn batched_dirents_supply_resumable_cookies() {
    use std::sync::Arc;
    use crate::vfs::file::OpenFile;
    let disk = Fixture::new();
    let fs = Arc::new(Ext2Adapter::new(disk.pin()));
    let root = fs.create(fs.root().unwrap(), b"batch", NewNode::Directory { attrs: attrs(0o755) }).unwrap();
    for name in [b"a", b"b", b"c"] { regular(fs.as_ref(), root, name); }
    let open = OpenFile::new(fs.clone(), fs.open(root).unwrap());
    let mut batch = Vec::new();
    let end = open.dirents(0, &mut |entry, cookie| { batch.push((entry, cookie)); Ok(true) }).unwrap();
    assert_eq!(batch.len(), 5);
    assert_eq!(end, batch.last().unwrap().1);
    for (index, (_, cookie)) in batch.iter().enumerate() {
        let mut resumed = Vec::new();
        open.dirents(*cookie, &mut |entry, next| { resumed.push((entry, next)); Ok(true) }).unwrap();
        assert_eq!(resumed, batch[index + 1..]);
    }
}

#[test]
fn removal_rechecks_identity_owner_and_parent_policy() {
    let disk = Fixture::new();
    let adapter = Ext2Adapter::new(disk.pin());
    let fs: &dyn FileSystem = &adapter;
    let root = fs.root().unwrap();
    for directory in [false, true] {
        let victim = fs.create(root, b"victim", if directory {
            NewNode::Directory { attrs: attrs(0o755) }
        } else {
            NewNode::Regular { attrs: attrs(0o644) }
        }).unwrap();
        let parent = fs.getattr(root).unwrap().attrs;
        let owner = fs.getattr(victim).unwrap().attrs.uid;
        let request = Remove { directory, expected: victim, owner, parent };
        fs.rename(root, b"victim", root, b"moved", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
        let replacement = fs.create(root, b"victim", if directory {
            NewNode::Directory { attrs: attrs(0o755) }
        } else {
            NewNode::Regular { attrs: attrs(0o644) }
        }).unwrap();
        assert_eq!(fs.remove(root, b"victim", request), Err(Errno(EAGAIN)));
        assert_eq!(fs.lookup(root, b"victim"), Ok(replacement));
        assert_eq!(fs.getattr(replacement).unwrap().nlink, if directory { 2 } else { 1 });

        let other = Kuid::stored(owner.number() + 1);
        fs.setattr(victim, SetAttr { uid: Some(other), ..SetAttr::default() }).unwrap();
        assert_eq!(fs.remove(root, b"moved", request), Err(Errno(EAGAIN)));
        assert_eq!(fs.lookup(root, b"moved"), Ok(victim));
        let request = Remove { owner: other, ..request };
        fs.setattr(root, SetAttr { mode: Some(0o1777), ..SetAttr::default() }).unwrap();
        assert_eq!(fs.remove(root, b"moved", request), Err(Errno(EAGAIN)));
        assert_eq!(fs.lookup(root, b"moved"), Ok(victim));
        let request = Remove { parent: fs.getattr(root).unwrap().attrs, ..request };
        fs.remove(root, b"moved", request).unwrap();
        assert_eq!(fs.lookup(root, b"moved"), Err(Errno(ENOENT)));
        fs.remove(root, b"victim", Remove { expected: replacement, owner, ..request }).unwrap();
        fs.setattr(root, SetAttr { mode: Some(0o755), ..SetAttr::default() }).unwrap();
    }
}

#[test]
fn exec_image_returns_bytes_and_setid_identity() {
    use crate::attrs::MountFlags;
    use crate::permissions::Credentials;
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let ino = regular(&fs, root, b"program");
    let node = fs.open(ino).unwrap();
    // Cross the loader's chunk boundary so copying cannot stop at its first read.
    let bytes: Vec<u8> = (0..70001).map(|n| (n % 251) as u8).collect();
    fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, &bytes).unwrap();
    fs.setattr(ino, SetAttr { mode: Some(0o4755), ..SetAttr::default() }).unwrap();
    let user = Credentials::user(90000, 90001);
    let load = |node: &crate::vfs::VNode| {
        crate::exec::read_image(&fs, node, MountFlags::default(), &user, || false, false,
            |size, read| {
                let mut image = vec![0; size as usize];
                read(0, &mut image)?;
                Ok(image)
            })
    };
    let (image, identity) = load(&node).unwrap();
    assert_eq!(image, bytes);
    assert_eq!((identity.uid, identity.gid), (Some(Kuid::stored(70000)), None));
    fs.setattr(ino, SetAttr { mode: Some(0o4644), ..SetAttr::default() }).unwrap();
    assert_eq!(load(&node).err(), Some(Errno(EACCES)));
    assert_eq!(load(&fs.open(root).unwrap()).err(), Some(Errno(EISDIR)));
}

#[test]
fn getcwd_walk_names_each_ancestor() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let a = fs.create(root, b"first", NewNode::Directory { attrs: attrs(0o755) }).unwrap();
    let b = fs.create(a, b"second", NewNode::Directory { attrs: attrs(0o755) }).unwrap();
    let c = fs.create(b, b"third-\xff", NewNode::Directory { attrs: attrs(0o755) }).unwrap();
    let leaf = fs.lookup_open(&fs.open(b).unwrap(), b"third-\xff").unwrap();
    assert_eq!(leaf.ino, c);
    // A rename of an ancestor must be reflected without a saved pathname.
    fs.rename(root, b"first", root, b"renamed", RenameMode::Replace,
        &|_, _, _, _| Ok(())).unwrap();
    let mut node = leaf;
    let mut names = Vec::new();
    let mut parents = Vec::new();
    while node.ino != root {
        let (parent, name) = crate::vfs::names::parent_name(&node).unwrap();
        names.push(name);
        parents.push(parent.ino);
        node = parent;
    }
    assert_eq!(parents, [b, a, root]);
    assert_eq!(names, [b"third-\xff".to_vec(), b"second".to_vec(), b"renamed".to_vec()]);
}

#[test]
fn live_check_reads_metadata_and_propagates_device_errors() {
    use crate::block::{BlockDevice, BlockError};
    use std::sync::{Arc, Mutex};
    struct Reads {
        inner: Box<dyn BlockDevice>,
        failed_sector: Arc<Mutex<Option<u64>>>,
        seen: Arc<Mutex<Vec<u64>>>,
    }
    impl BlockDevice for Reads {
        fn read_block(&self, sector: u64, out: &mut [u8]) -> Result<(), BlockError> {
            self.seen.lock().unwrap().push(sector);
            if *self.failed_sector.lock().unwrap() == Some(sector) { return Err(BlockError::IoError); }
            self.inner.read_block(sector, out)
        }
        fn write_block(&self, sector: u64, bytes: &[u8]) -> Result<(), BlockError> { self.inner.write_block(sector, bytes) }
        fn block_size(&self) -> usize { self.inner.block_size() }
        fn num_blocks(&self) -> u64 { self.inner.num_blocks() }
        fn flush(&self) -> Result<(), BlockError> { self.inner.flush() }
    }
    let disk = Fixture::new();
    let failed_sector = Arc::new(Mutex::new(None));
    let seen = Arc::new(Mutex::new(Vec::new()));
    {
        let mut guard = crate::host_mounts::write_mount(disk.pin()).unwrap();
        let fs = guard.as_mut().unwrap();
        fs.superblock.s_magic = 0xef53;
        fs.superblock.write_to(fs.device.as_ref()).unwrap();
        let inner = std::mem::replace(&mut fs.device, crate::storage::HostDevice::bare(crate::host_mounts::zeroed_device()));
        fs.device = crate::storage::HostDevice::bare(Box::new(Reads { inner: inner.into_inner(), failed_sector: failed_sector.clone(), seen: seen.clone() }));
    }
    let adapter = Ext2Adapter::new(disk.pin());
    adapter.check_live().unwrap();
    // Fixture geometry: superblock at byte 1024, descriptors at block 1,
    // root inode in table block 8; sectors are 512 bytes, blocks 4096 bytes.
    let sectors = seen.lock().unwrap().clone();
    for sector in [2, 8, 64] {
        assert!(sectors.contains(&sector), "health omitted sector {sector}: {sectors:?}");
        *failed_sector.lock().unwrap() = Some(sector);
        assert_eq!(adapter.check_live(), Err(Errno(EIO)));
        *failed_sector.lock().unwrap() = None;
        adapter.check_live().unwrap();
    }
}

/// `POSIX_FADV_DONTNEED` through `Ext2Adapter::advise_dontneed` on a mount
/// that reads through the system cache, as the kernel's mounts do: a re-read
/// is served from the cache, and after the advice the file's data is read
/// from the device again. ext2-host-tests checks `release_clean_data` on its
/// own; this checks that the adapter's call reaches it on a mounted file.
///
/// It counts device reads through the process-wide system cache, whose bound
/// is 4 MiB (`bound_for_memory`'s floor). Beside the rest of this crate,
/// another check's `Fixture::device_image` (2 MiB of sectors) between the
/// cached re-read and the advice evicts this file's inode, and the last read
/// counts 65 sectors instead of 64. So it runs where no other check uses the
/// cache (crate::in_own_process).
#[test]
fn dontneed_on_an_ext2_file_sends_its_next_read_to_the_device() {
    crate::in_own_process(
        module_path!(),
        "dontneed_on_an_ext2_file_sends_its_next_read_to_the_device",
        dontneed_sends_the_next_read_to_the_device,
    );
}

fn dontneed_sends_the_next_read_to_the_device() {
    use crate::block::{BlockDevice, BlockError};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Counted {
        inner: Box<dyn BlockDevice>,
        reads: Arc<AtomicUsize>,
    }
    impl BlockDevice for Counted {
        fn read_block(&self, sector: u64, out: &mut [u8]) -> Result<(), BlockError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.read_block(sector, out)
        }
        fn write_block(&self, sector: u64, bytes: &[u8]) -> Result<(), BlockError> { self.inner.write_block(sector, bytes) }
        fn block_size(&self) -> usize { self.inner.block_size() }
        fn num_blocks(&self) -> u64 { self.inner.num_blocks() }
        fn flush(&self) -> Result<(), BlockError> { self.inner.flush() }
    }
    let reads = Arc::new(AtomicUsize::new(0));
    let fs = crate::host_mounts::mount_root_device(Box::new(Counted {
        inner: Fixture::new().device_image(),
        reads: reads.clone(),
    }))
    .unwrap();
    let root = fs.root().unwrap();
    let mut opened = None;
    fs.create_open(root, b"data", NodeKind::Regular, &|_| Ok(attrs(0o644)), &mut |node| {
        opened = Some(node);
        Ok(())
    })
    .unwrap();
    let node = opened.unwrap();
    // Eight 4 KiB blocks, within the inode's 12 direct pointers.
    let data: Vec<u8> = (0..8 * 4096).map(|i| (i / 4096) as u8 + 1).collect();
    let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(&node, req, &data).unwrap().bytes, data.len());
    let mut bytes = vec![0; data.len()];
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(data.len()));
    assert_eq!(bytes, data);

    reads.store(0, Ordering::Relaxed);
    bytes.fill(0);
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(data.len()));
    assert_eq!(bytes, data);
    assert_eq!(reads.load(Ordering::Relaxed), 0, "the re-read was not served from the cache");

    fs.advise_dontneed(&node, 0, 0);
    bytes.fill(0);
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(data.len()));
    assert_eq!(bytes, data);
    // The 64 sectors of the file's 8 data blocks; the inode stays cached.
    assert_eq!(reads.load(Ordering::Relaxed), 8 * 8, "the released data was not read from the device");
}

/// ext2's mapping transfer (ext2::mapped_io::DataFile, which host builds do
/// not compile) with its `read` body: file::read_file_range on the mount's
/// device, inode and superblock. read_into is the MappingIo default.
struct Ext2Transfer {
    pin: crate::host_mounts::MountPin,
    ino: u32,
}
impl crate::vfs::MappingIo for Ext2Transfer {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn size(&self) -> u64 {
        let guard = crate::host_mounts::read_mount(self.pin).unwrap();
        guard.as_ref().unwrap().read_inode(self.ino).unwrap().size()
    }
    fn read(&self, offset: u64, length: usize) -> Result<Vec<u8>, Errno> {
        let guard = crate::host_mounts::read_mount(self.pin).unwrap();
        let fs = guard.as_ref().unwrap();
        let inode = fs.read_inode(self.ino).unwrap();
        crate::storage::file::read_file_range(fs.device.as_ref(), &inode, &fs.superblock, offset, length)
            .map_err(|_| Errno(EIO))
    }
    fn needs_flush(&self) -> bool {
        false
    }
    fn sync(&self, _: u64, _: u64) -> Result<(), Errno> {
        Ok(())
    }
    fn publish(&self, _: &mut dyn FnMut(bool) -> Result<(), Errno>) -> Result<(), Errno> {
        Ok(())
    }
}

/// mmap population hands MappingIo::read_into up to 16 pages at once. ext2's
/// read refuses any request larger than the volume, so the default read_into
/// must ask for at most one page per read: on a 60 KiB volume a 64 KiB run of
/// a sparse file still reads its data and holes, as single-page reads did.
#[test]
fn ext2_mapping_reads_a_population_run_on_a_volume_smaller_than_the_run() {
    use crate::vfs::MappingIo;
    let disk = Fixture::small();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"sparse");
    let node = fs.open(ino).unwrap();
    let data_at = 3 * 4096 + 100;
    fs.write(&node, WriteReq { at: WriteAt::Offset(data_at as u64), limit: u64::MAX, clear_setid: false }, b"data")
        .unwrap();
    fs.resize(&node, 1 << 20, false, &|_| Ok(())).unwrap();
    let mapping = Ext2Transfer { pin: disk.pin(), ino: ino as u32 };
    assert_eq!(mapping.size(), 1 << 20);
    let mut run = vec![0xa5; 16 * 4096];
    assert_eq!(mapping.read_into(0, &mut run), Ok(run.len()), "a 64 KiB run of a sparse file");
    let mut expected = vec![0; run.len()];
    expected[data_at..data_at + 4].copy_from_slice(b"data");
    assert!(run == expected, "run bytes differ from the file");
    let tail = (1 << 20) - 4096 - 10;
    assert_eq!(mapping.read_into(tail, &mut run), Ok(4096 + 10), "a run that crosses EOF");
    assert!(run.iter().all(|&byte| byte == 0), "holes and the bytes past EOF read as 00");
}

// E3-2 review: an ext2 fallocate that grows a file publishes the new size in
// its last batch. The Hole room for a binding's pages past the old EOF is
// reserved before a batch changes the disk, so a reservation that fails is
// fallocate's ENOMEM with the size unchanged, not a success whose new pages
// fault with SIGBUS.
#[test]
fn ext2_preallocate_reserves_the_hole_room_before_the_size_changes() {
    use crate::memory::file_map::bind_unpopulated;
    const PAGES: u64 = 150;
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let ino = regular(&fs, fs.root().unwrap(), b"prealloc");
    let node = fs.open(ino).unwrap();
    let map = bind_unpopulated(node.clone(), PAGES * 4096);
    // The growth's Holes are the PAGES bound pages: one allocation of their room.
    let room = PAGES as usize * core::mem::size_of::<(u64, ())>();
    let result = crate::breenfs::vfs::measurement::fail_allocation(room, 1, || {
        fs.preallocate(&node, 0, PAGES * 4096, false)
    });
    assert_eq!(result, Err(Errno(ENOMEM)), "fallocate succeeded without the Hole room");
    assert_eq!(fs.getattr(ino).unwrap().size, 0);
    fs.preallocate(&node, 0, PAGES * 4096, false).unwrap();
    assert_eq!(fs.getattr(ino).unwrap().size, PAGES * 4096);
    assert!((0..PAGES).all(|page| map.load(page * 4096 + 3) == Ok(0)),
        "a page the fallocate made valid was absent");
}

/// Bytes that lie outside a kernel buffer, as the caller's pages do.
struct Pages(Vec<u8>);
impl crate::vfs::WriteSource for Pages {
    fn copy_to(&self, at: usize, out: &mut [u8]) {
        out.copy_from_slice(&self.0[at..at + out.len()]);
    }
}

/// Defect: on a full filesystem a write changes blocks past the bytes that it
/// reports, because the piece in which the room ends counts for nothing.
#[test]
fn an_ext2_write_that_runs_out_of_room_counts_what_the_file_has() {
    const BLOCK: usize = 4096;
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let node = fs.open(regular(&fs, root, b"holes")).unwrap();
    let request = |at| WriteReq { at: WriteAt::Offset(at), limit: u64::MAX, clear_setid: false };
    // 65 blocks, a hole of 9, and one block more.
    fs.write(&node, request(0), &[b'a'; 65 * BLOCK]).unwrap();
    fs.write(&node, request(74 * BLOCK as u64), &[b'z'; BLOCK]).unwrap();
    let filler = fs.open(regular(&fs, root, b"filler")).unwrap();
    let mut filled = 0;
    let refused = loop {
        match fs.write(&filler, request(filled), &[b'f'; 40 * BLOCK]) {
            Ok(done) => filled += done.bytes as u64,
            Err(error) => break error.errno(),
        }
    };
    assert_eq!((refused, fs.getattr(filler.ino).unwrap().size), (Errno(ENOSPC), filled));

    let expect = |bytes: u8, count: usize| {
        let mut read = vec![0; 80 * BLOCK];
        assert_eq!(fs.read(&node, 0, &mut read), Ok(75 * BLOCK));
        assert!(read[..count].iter().all(|&byte| byte == bytes));
        assert!(read[count..65 * BLOCK].iter().all(|&byte| byte == b'a'));
        assert!(read[65 * BLOCK..74 * BLOCK].iter().all(|&byte| byte == 0));
        assert!(read[74 * BLOCK..75 * BLOCK].iter().all(|&byte| byte == b'z'));
    };
    // The caller's pages go to the disk in pieces of 64 blocks: the room ends
    // in the second.
    let pages = Pages(vec![b'b'; 75 * BLOCK]);
    let done = fs.write_from(&node, request(0), crate::vfs::WriteBytes::new(&pages, 75 * BLOCK)).unwrap();
    assert_eq!((done.bytes, done.limited), (65 * BLOCK, false));
    expect(b'b', 65 * BLOCK);
    // A write from one kernel buffer, not from the start of a block.
    fs.write(&node, request(0), &[b'a'; 65 * BLOCK]).unwrap();
    let start = 63 * BLOCK + 100;
    let done = fs.write(&node, request(start as u64), &[b'c'; 3 * BLOCK]).unwrap();
    assert_eq!(done.bytes, 65 * BLOCK - start);
    let mut read = vec![0; 2 * BLOCK];
    fs.read(&node, 63 * BLOCK as u64, &mut read).unwrap();
    assert!(read[..100].iter().all(|&byte| byte == b'a') && read[100..].iter().all(|&byte| byte == b'c'));
    // No byte fits.
    let refused = fs.write(&node, request(65 * BLOCK as u64), &[b'd'; 2 * BLOCK]).unwrap_err();
    assert_eq!(refused.errno(), Errno(ENOSPC));
}

#[test]
fn ext2_reads_into_several_buffers_as_one_read() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let node = fs.open(regular(&fs, fs.root().unwrap(), b"pieces")).unwrap();
    let data: Vec<u8> = (0..20_000).map(|at| (at % 251) as u8).collect();
    let request = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    fs.write(&node, request, &data).unwrap();
    let mut pieces = vec![vec![0; 7000], vec![0; 7000], vec![0; 7000]];
    assert_eq!(fs.read_pieces(&node, 100, &mut pieces, true), Ok(19_900));
    assert!(pieces.concat()[..19_900] == data[100..]);
    assert_eq!(fs.read_pieces(&node, 20_000, &mut pieces, true), Ok(0));
}
