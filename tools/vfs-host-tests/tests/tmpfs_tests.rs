//! The memory filesystem behind mount(2)'s "tmpfs" type, through the VFS
//! interface the kernel's system calls use.
use crate::fs::attrs::Kuid;
use crate::{
    attrs::InodeAttrs,
    errno::Errno,
    memory::file_map::{bind_host, sync_range, HostBinding},
    syscall_errno::*,
    time::with_unix_time,
    tmpfs::Tmpfs,
    vfs::{
        falloc, mount_request::TmpfsOptions, DirEnt, FileSystem, NewNode, NodeAttrs, NodeKind, Remove,
        RenameMode, SetAttr, Timestamp, VNode, WriteAt, WriteReq, Xattr, XattrSet,
    },
};
use std::sync::Arc;

const PAGE: usize = 4096;
const ROOT: u64 = 1;

fn mounted(pages: u64, inodes: u64) -> Arc<Tmpfs> {
    let options = TmpfsOptions { pages: Some(pages), inodes: Some(inodes), ..TmpfsOptions::default() };
    Tmpfs::new(7, options, crate::statfs_support::BY_ROOT, false).unwrap()
}

fn attrs(mode: u32) -> InodeAttrs {
    InodeAttrs::new(mode, 3, 4)
}

fn file(fs: &Tmpfs, name: &[u8]) -> Arc<VNode> {
    let ino = fs.create(ROOT, name, NewNode::Regular { attrs: attrs(0o644) }).unwrap();
    fs.open(ino).unwrap()
}

fn dir(fs: &Tmpfs, parent: u64, name: &[u8]) -> u64 {
    fs.create(parent, name, NewNode::Directory { attrs: attrs(0o755) }).unwrap()
}

fn write(fs: &Tmpfs, node: &VNode, at: u64, bytes: &[u8]) -> Result<usize, Errno> {
    let req = WriteReq { at: WriteAt::Offset(at), limit: u64::MAX, clear_setid: false };
    fs.write(node, req, bytes).map(|done| done.bytes).map_err(|error| error.errno())
}

fn read(fs: &Tmpfs, node: &VNode, at: u64, length: usize) -> Vec<u8> {
    let mut bytes = vec![0xee; length];
    let read = fs.read(node, at, &mut bytes).unwrap();
    bytes.truncate(read);
    bytes
}

fn remove(fs: &Tmpfs, parent: u64, name: &[u8], directory: bool) -> Result<(), Errno> {
    let victim = fs.getattr(fs.lookup(parent, name)?)?;
    let request = Remove {
        directory,
        expected: victim.ino,
        owner: victim.attrs.uid,
        parent: fs.getattr(parent)?.attrs,
    };
    fs.remove(parent, name, request)
}

fn rename(fs: &Tmpfs, from: (u64, &[u8]), to: (u64, &[u8]), mode: RenameMode) -> Result<(), Errno> {
    fs.rename(from.0, from.1, to.0, to.1, mode, &|_, _, _, _| Ok(()))
}

fn names(fs: &Tmpfs, parent: u64) -> Vec<(Vec<u8>, u64)> {
    let mut found = Vec::new();
    fs.readdir(parent, 0, &mut |entry: DirEnt, _| {
        found.push((entry.name, entry.ino));
        Ok(true)
    })
    .unwrap();
    found
}

fn used(fs: &Tmpfs) -> (u64, u64) {
    let stat = fs.statfs().unwrap();
    (stat.blocks - stat.free_blocks, stat.inodes - stat.free_inodes)
}

/// A list for user 7 with the rights `user`, as setxattr(2) takes it.
fn list(user: u16, mask: u16) -> Vec<u8> {
    let none = u32::MAX;
    let mut value = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [(1u16, 6, none), (2, user, 7), (4, 5, none), (16, mask, none), (32, 0, none)] {
        value.extend_from_slice(&tag.to_le_bytes());
        value.extend_from_slice(&u16::to_le_bytes(perm));
        value.extend_from_slice(&id.to_le_bytes());
    }
    value
}

fn set(fs: &Tmpfs, ino: u64, name: &[u8], value: &[u8]) -> Result<usize, Errno> {
    fs.xattr_as(ino, Xattr::Set { name, value, mode: XattrSet::Upsert }, None)
}

fn get(fs: &Tmpfs, ino: u64, name: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut value = vec![0; 65536];
    let length = fs.xattr_as(ino, Xattr::Get { name, value: &mut value }, None)?;
    value.truncate(length);
    Ok(value)
}

#[test]
fn attributes_take_inodes_until_they_or_their_file_go() {
    let fs = mounted(64, 16);
    let node = file(&fs, b"f");
    let before = used(&fs).1;
    assert_eq!(set(&fs, node.ino, b"user.a", &[7; 5000]), Ok(0));
    assert_eq!(get(&fs, node.ino, b"user.a").unwrap(), [7; 5000]);
    assert_eq!(used(&fs).1, before + 5);
    // 16 inodes, of which the root and the file have two, and 14 kilobytes are left.
    assert_eq!(set(&fs, node.ino, b"user.b", &[0; 10_000]), Err(Errno(ENOSPC)));
    assert_eq!(get(&fs, node.ino, b"user.b"), Err(Errno(61)));
    for number in 0..200u8 {
        let _ = set(&fs, node.ino, &[b"user.", [b'0' + number / 64, b'0' + number % 64].as_slice()].concat(), b"");
    }
    assert!(used(&fs).1 <= 16);
    assert_eq!(fs.create(ROOT, b"g", NewNode::Regular { attrs: attrs(0o644) }), Err(Errno(ENOSPC)));
    // A smaller value in place of a larger one always fits.
    assert_eq!(set(&fs, node.ino, b"user.a", b"x"), Ok(0));
    assert_eq!(fs.xattr_as(node.ino, Xattr::Remove { name: b"user.a" }, None), Ok(0));
    remove(&fs, ROOT, b"f", false).unwrap();
    drop(node);
    assert_eq!(used(&fs), (0, 1));
}

#[test]
fn a_list_follows_the_mode_and_a_new_file_inherits_the_default_one() {
    let fs = mounted(64, 64);
    let (access, default) = (b"system.posix_acl_access", b"system.posix_acl_default");
    let node = file(&fs, b"f");
    assert_eq!(set(&fs, node.ino, access, &list(6, 4)), Ok(0));
    let now = fs.getattr(node.ino).unwrap().attrs;
    assert_eq!((now.mode & 0o7777, now.has_access_acl()), (0o640, true));
    let chmod = SetAttr { mode: Some(0o666), ..SetAttr::default() };
    fs.setattr(node.ino, chmod).unwrap();
    // The mask is the bits of the group, and the last entry those of others.
    let read = get(&fs, node.ino, access).unwrap();
    assert_eq!((read[4 + 3 * 8 + 2], read[4 + 4 * 8 + 2], read[4 + 8 + 2]), (6, 6, 6));
    // The group keeps its own rights within the mask when the list goes.
    assert_eq!(fs.xattr_as(node.ino, Xattr::Remove { name: access }, None), Ok(0));
    assert_eq!(fs.getattr(node.ino).unwrap().attrs.mode & 0o7777, 0o646);
    assert_eq!(set(&fs, node.ino, default, &list(6, 4)), Err(Errno(EINVAL)));

    let folder = dir(&fs, ROOT, b"d");
    assert_eq!(set(&fs, folder, default, &list(7, 7)), Ok(0));
    let made = fs.create(folder, b"f", NewNode::Regular { attrs: attrs(0o600) }).unwrap();
    fs.inherit_acls(folder, made, 0o664).unwrap();
    let (found, inherited) = fs.posix_acl(made, false).unwrap().unwrap();
    assert_eq!((found.mode & 0o7777, inherited.mode_bits()), (0o660, 0o660));
    let below = fs.create(folder, b"d", NewNode::Directory { attrs: attrs(0o700) }).unwrap();
    fs.inherit_acls(folder, below, 0o777).unwrap();
    assert_eq!(get(&fs, below, default).unwrap(), list(7, 7));
    // Without room for the lists, the file has neither.
    let small = mounted(64, 4);
    let folder = dir(&small, ROOT, b"d");
    assert_eq!(set(&small, folder, default, &list(7, 7)), Ok(0));
    let below = small.create(folder, b"d", NewNode::Directory { attrs: attrs(0o700) }).unwrap();
    for number in 0..12u8 {
        let _ = set(&small, ROOT, &[b"user.", [b'a' + number].as_slice()].concat(), b"");
    }
    assert_eq!(small.inherit_acls(folder, below, 0o777), Err(Errno(ENOSPC)));
    assert_eq!(small.getattr(below).unwrap().attrs.acl, 0);
}

/// The opens of a file share what they know of its capabilities, which a change of its
/// contents through one of them ends for all.
#[test]
fn a_change_of_a_file_ends_its_capabilities() {
    use crate::{permissions::Credentials, process::capability::FileCapabilities, vfs::capability};
    let fs = mounted(64, 64);
    let (node, user) = (file(&fs, b"f"), Credentials::user(1000, 1000));
    let same = fs.open(node.ino).unwrap();
    assert_eq!(capability::of(&same, &user), None);
    let file = FileCapabilities { permitted: 0x1400, inheritable: 0, effective: true, root: 0 };
    let mut value = [0; FileCapabilities::LONGEST];
    let length = file.encode(&mut value);
    let give = || {
        node.size.capabilities.changes();
        set(&fs, node.ino, capability::NAME, &value[..length]).unwrap();
        node.size.capabilities.changes();
    };
    give();
    assert_eq!(capability::of(&same, &user), Some(file));
    capability::end(&same).unwrap();
    assert_eq!((capability::of(&node, &user), get(&fs, node.ino, capability::NAME)), (None, Err(Errno(61))));
    give();
    assert_eq!(capability::of(&node, &user), Some(file));
    // Those of the root of another namespace are for that one.
    value[3] = 3;
    value[20] = 7;
    set(&fs, node.ino, capability::NAME, &value).unwrap();
    assert_eq!(capability::of(&node, &user), None);
    // CAP_SETFCAP sets them, which the owner of the file has not.
    let owner = Credentials::user(3, 4);
    assert_eq!(fs.xattr_as(node.ino, Xattr::Remove { name: capability::NAME }, Some(&owner)), Err(Errno(EPERM)));
}

#[test]
fn bytes_holes_and_truncation_read_as_posix_says() {
    let fs = mounted(64, 16);
    let node = file(&fs, b"f");
    assert_eq!(write(&fs, &node, 3 * PAGE as u64 + 5, b"tail"), Ok(4));
    assert_eq!(fs.getattr(node.ino).unwrap().size, 3 * PAGE as u64 + 9);
    // Only the page that holds bytes is charged; the rest of the file is a hole.
    assert_eq!(used(&fs).0, 1);
    let mut whole = vec![0; 3 * PAGE + 5];
    whole.extend_from_slice(b"tail");
    assert_eq!(read(&fs, &node, 0, 5 * PAGE), whole);
    assert_eq!(read(&fs, &node, 3 * PAGE as u64 + 9, 10), b"");
    assert_eq!(fs.seek_region(&node, 0, true), Ok(3 * PAGE as u64));
    assert_eq!(fs.seek_region(&node, 0, false), Ok(0));
    assert_eq!(fs.seek_region(&node, 3 * PAGE as u64, false), Ok(3 * PAGE as u64 + 9));
    // A shrink then a growth shows zeros, not the bytes that were cut.
    fs.resize(&node, 3 * PAGE as u64 + 6, false, &|_| Ok(())).unwrap();
    fs.resize(&node, 3 * PAGE as u64 + 9, false, &|_| Ok(())).unwrap();
    assert_eq!(read(&fs, &node, 3 * PAGE as u64 + 5, 9), b"t\0\0\0");
    fs.resize(&node, 0, false, &|_| Ok(())).unwrap();
    assert_eq!(used(&fs).0, 0);
    assert_eq!(fs.resize(&node, 0, false, &|_| Err(Errno(EPERM))), Err(Errno(EPERM)));
}

#[test]
fn size_and_inode_limits_give_enospc_and_come_back() {
    let fs = mounted(4, 3);
    let node = file(&fs, b"f");
    // Four pages fit; the write stops at the limit, and the next one fails.
    assert_eq!(write(&fs, &node, 0, &vec![1; 6 * PAGE]), Ok(4 * PAGE));
    assert_eq!(write(&fs, &node, 4 * PAGE as u64, b"x"), Err(Errno(ENOSPC)));
    assert_eq!(fs.getattr(node.ino).unwrap().size, 4 * PAGE as u64);
    // Rewriting a page that is already there needs no space.
    assert_eq!(write(&fs, &node, 0, b"y"), Ok(1));
    let other = file(&fs, b"g");
    assert_eq!(write(&fs, &other, 0, b"x"), Err(Errno(ENOSPC)));
    let third = fs.create(ROOT, b"h", NewNode::Fifo { attrs: attrs(0o600) });
    assert_eq!(third, Err(Errno(ENOSPC)));
    // An unlinked file keeps its pages until its last handle closes.
    remove(&fs, ROOT, b"f", false).unwrap();
    assert_eq!(read(&fs, &node, 0, 1), b"y");
    assert_eq!(write(&fs, &other, 0, b"x"), Err(Errno(ENOSPC)));
    drop(node);
    assert_eq!(write(&fs, &other, 0, b"x"), Ok(1));
    assert_eq!(used(&fs), (1, 2));
}

#[test]
fn names_links_and_directories_follow_posix() {
    let fs = mounted(16, 64);
    let a = dir(&fs, ROOT, b"a");
    let b = dir(&fs, a, b"b");
    assert_eq!(fs.getattr(ROOT).unwrap().nlink, 3);
    assert_eq!(fs.parent(b), Ok(a));
    assert_eq!(fs.parent(ROOT), Ok(ROOT));
    let node = file(&fs, b"f");
    fs.link(node.ino, a, b"hard", &|_, _| Ok(())).unwrap();
    assert_eq!(fs.getattr(node.ino).unwrap().nlink, 2);
    assert_eq!(fs.link(a, ROOT, b"d", &|_, _| Ok(())), Err(Errno(EPERM)));
    assert_eq!(fs.link(node.ino, a, b"b", &|_, _| Ok(())), Err(Errno(EEXIST)));
    let link = fs.create(ROOT, b"s", NewNode::Symlink { attrs: attrs(0o777), target: b"a/b" }).unwrap();
    assert_eq!(fs.readlink(link).unwrap(), b"a/b");
    assert_eq!(fs.getattr(link).unwrap().size, 3);
    assert_eq!(fs.readlink(a), Err(Errno(EINVAL)));
    let null = fs.create(ROOT, b"null", NewNode::CharDevice { attrs: attrs(0o666), rdev: 0x103 }).unwrap();
    let shown = fs.getattr(null).unwrap();
    assert_eq!((shown.kind, shown.rdev, shown.attrs.mode), (NodeKind::CharDevice, 0x103, 0o020666));
    assert_eq!(fs.create(ROOT, b"a", NewNode::Fifo { attrs: attrs(0o600) }), Err(Errno(EEXIST)));
    assert_eq!(fs.lookup(node.ino, b"x"), Err(Errno(ENOTDIR)));
    assert_eq!(fs.lookup(ROOT, &[b'n'; 256]), Err(Errno(ENAMETOOLONG)));
    assert_eq!(remove(&fs, ROOT, b"a", true), Err(Errno(ENOTEMPTY)));
    assert_eq!(remove(&fs, ROOT, b"a", false), Err(Errno(EISDIR)));
    assert_eq!(remove(&fs, ROOT, b"f", true), Err(Errno(ENOTDIR)));
    // A rename does not replace a directory someone holds, as on this
    // kernel's other filesystems.
    let held = fs.open(b).unwrap();
    dir(&fs, ROOT, b"c");
    assert_eq!(rename(&fs, (ROOT, b"c"), (a, b"b"), RenameMode::Replace), Err(Errno(EBUSY)));
    drop(held);
    remove(&fs, a, b"b", true).unwrap();
    assert_eq!(fs.getattr(a).unwrap().nlink, 2);
    assert_eq!(fs.getattr(b), Err(Errno(ENOENT)));
}

#[test]
fn rename_moves_replaces_and_exchanges() {
    let fs = mounted(16, 64);
    let a = dir(&fs, ROOT, b"a");
    let b = dir(&fs, a, b"b");
    let node = file(&fs, b"f");
    let other = file(&fs, b"g");
    assert_eq!(rename(&fs, (ROOT, b"a"), (b, b"x"), RenameMode::Replace), Err(Errno(EINVAL)));
    assert_eq!(rename(&fs, (ROOT, b"f"), (ROOT, b"g"), RenameMode::NoReplace), Err(Errno(EEXIST)));
    assert_eq!(rename(&fs, (ROOT, b"f"), (ROOT, b"a"), RenameMode::Replace), Err(Errno(EISDIR)));
    assert_eq!(rename(&fs, (a, b"b"), (ROOT, b"f"), RenameMode::Replace), Err(Errno(ENOTDIR)));
    assert_eq!(rename(&fs, (ROOT, b"none"), (ROOT, b"f"), RenameMode::Replace), Err(Errno(ENOENT)));
    let refused = fs.rename(ROOT, b"f", ROOT, b"g", RenameMode::Replace, &|_, _, source: NodeAttrs, victim| {
        assert_eq!((source.ino, victim.map(|v| v.ino)), (node.ino, Some(other.ino)));
        Err(Errno(EACCES))
    });
    assert_eq!(refused, Err(Errno(EACCES)));
    rename(&fs, (ROOT, b"f"), (ROOT, b"g"), RenameMode::Replace).unwrap();
    assert_eq!(names(&fs, ROOT), [(b"a".to_vec(), a), (b"g".to_vec(), node.ino)]);
    assert_eq!(fs.getattr(other.ino).unwrap().nlink, 0);
    // A directory that changes parents takes its ".." link with it.
    rename(&fs, (a, b"b"), (ROOT, b"c"), RenameMode::Replace).unwrap();
    assert_eq!((fs.getattr(a).unwrap().nlink, fs.getattr(ROOT).unwrap().nlink), (2, 4));
    assert_eq!(fs.parent(b), Ok(ROOT));
    rename(&fs, (ROOT, b"g"), (b, b"in"), RenameMode::Replace).unwrap();
    rename(&fs, (b, b"in"), (ROOT, b"a"), RenameMode::Exchange).unwrap();
    assert_eq!((fs.lookup(b, b"in"), fs.lookup(ROOT, b"a")), (Ok(a), Ok(node.ino)));
    assert_eq!((fs.parent(a), fs.getattr(ROOT).unwrap().nlink, fs.getattr(b).unwrap().nlink), (Ok(b), 3, 3));
}

#[test]
fn a_directory_read_survives_changes_between_its_calls() {
    let fs = mounted(16, 1000);
    for n in 0..300u32 {
        fs.create(ROOT, format!("n{n}").as_bytes(), NewNode::Fifo { attrs: attrs(0o600) }).unwrap();
    }
    let (mut cookie, mut seen) = (0, Vec::new());
    loop {
        let mut batch = 0;
        cookie = fs
            .readdir(ROOT, cookie, &mut |entry: DirEnt, _| {
                if batch == 7 {
                    return Ok(false);
                }
                batch += 1;
                seen.push(String::from_utf8(entry.name).unwrap());
                Ok(true)
            })
            .unwrap();
        if batch == 0 {
            break;
        }
        // Removing what was read leaves the rest in place.
        for name in &seen[seen.len() - batch..] {
            remove(&fs, ROOT, name.as_bytes(), false).unwrap();
        }
    }
    assert_eq!(seen, (0..300).map(|n| format!("n{n}")).collect::<Vec<_>>());
    assert_eq!(names(&fs, ROOT), []);
    assert_eq!(used(&fs), (0, 1));
}

#[test]
fn a_stale_handle_never_reaches_a_reused_inode_number() {
    let fs = mounted(16, 4);
    let old = file(&fs, b"f");
    let ino = old.ino;
    let request = |fs: &Tmpfs| Remove {
        directory: false,
        expected: ino,
        owner: Kuid::stored(9),
        parent: fs.getattr(ROOT).unwrap().attrs,
    };
    // The caller's policy snapshot no longer holds: it must look again.
    assert_eq!(fs.remove(ROOT, b"f", request(&fs)), Err(Errno(EAGAIN)));
    remove(&fs, ROOT, b"f", false).unwrap();
    drop(old);
    let new = file(&fs, b"g");
    assert_eq!(new.ino, ino);
    let first = new.incarnation;
    drop(new);
    assert_eq!(fs.open(ino).unwrap().incarnation, first);
}

#[test]
fn times_and_set_id_bits_change_with_the_file() {
    let fs = mounted(16, 8);
    let node = file(&fs, b"f");
    let times = || fs.getattr(node.ino).unwrap().times;
    with_unix_time(100, || write(&fs, &node, 0, b"abc").map(|_| ()).unwrap());
    assert_eq!((times().mtime.sec, times().ctime.sec), (100, 100));
    with_unix_time(200, || drop(read(&fs, &node, 0, 3)));
    assert_eq!((times().atime.sec, times().mtime.sec), (200, 100));
    // relatime: a second read inside a day leaves the access time (mount(2)).
    with_unix_time(300, || drop(read(&fs, &node, 0, 3)));
    assert_eq!(times().atime.sec, 200);
    with_unix_time(400, || assert_eq!(fs.read_atime(&node, 0, &mut [0; 1], false), Ok(1)));
    let set = SetAttr {
        mode: Some(0o6755),
        mtime: Some(Timestamp { sec: 5, nsec: 6 }),
        ..SetAttr::default()
    };
    with_unix_time(500, || fs.setattr(node.ino, set).unwrap());
    assert_eq!((times().mtime, times().ctime.sec), (Timestamp { sec: 5, nsec: 6 }, 500));
    let stale = SetAttr { expected: Some(attrs(0o100644)), ..SetAttr::default() };
    assert_eq!(fs.setattr(node.ino, stale), Err(Errno(EAGAIN)));
    let clear = WriteReq { at: WriteAt::Append, limit: 4, clear_setid: true };
    let done = fs.write(&node, clear, b"xyz").unwrap();
    assert_eq!((done.offset, done.bytes, done.limited), (3, 1, true));
    assert_eq!(fs.getattr(node.ino).unwrap().attrs.mode, 0o100755);
}

#[test]
fn a_read_only_filesystem_refuses_changes_after_the_errors_posix_puts_first() {
    let fs = mounted(16, 8);
    let node = file(&fs, b"f");
    fs.remount(true, b"").unwrap();
    assert_eq!(fs.read_only(), Ok(true));
    assert_eq!(write(&fs, &node, 0, b"x"), Err(Errno(EROFS)));
    assert_eq!(fs.resize(&node, 1, false, &|_| Ok(())), Err(Errno(EROFS)));
    assert_eq!(fs.setattr(node.ino, SetAttr::default()), Err(Errno(EROFS)));
    assert_eq!(remove(&fs, ROOT, b"f", false), Err(Errno(EROFS)));
    let fifo = NewNode::Fifo { attrs: attrs(0o600) };
    assert_eq!(fs.create(ROOT, b"f", fifo), Err(Errno(EEXIST)));
    assert_eq!(fs.create(ROOT, b"g", fifo), Err(Errno(EROFS)));
    fs.remount(false, b"").unwrap();
    assert_eq!(write(&fs, &node, 0, b"x"), Ok(1));
}

#[test]
fn a_remount_changes_the_size_without_losing_the_contents() {
    let fs = mounted(4, 8);
    let node = file(&fs, b"f");
    write(&fs, &node, 0, &[7; 3 * PAGE]).unwrap();
    // tmpfs(5): "the filesystem size can be changed (without losing the
    // existing contents of the filesystem)", so not below what they need.
    assert_eq!(fs.remount(false, b"size=8k"), Err(Errno(EINVAL)));
    assert_eq!(fs.remount(false, b"nr_inodes=1"), Err(Errno(EINVAL)));
    fs.remount(false, b"size=20k,mode=700").unwrap();
    assert_eq!(fs.statfs().unwrap().blocks, 5);
    assert_eq!(read(&fs, &node, 0, 3 * PAGE), [7; 3 * PAGE]);
    // mode= sets the root directory's initial permissions only.
    assert_eq!(fs.getattr(ROOT).unwrap().attrs.mode, 0o041777);
    let mut text = String::new();
    fs.super_options(&mut text).unwrap();
    assert_eq!(text, ",size=20k,nr_inodes=8,mode=1777");
}

#[test]
fn fallocate_reserves_punches_and_zeroes() {
    let fs = mounted(4, 8);
    let node = file(&fs, b"f");
    fs.fallocate(&node, falloc::KEEP_SIZE, 0, 2 * PAGE as u64, false).unwrap();
    assert_eq!((fs.getattr(node.ino).unwrap().size, used(&fs).0), (0, 2));
    fs.fallocate(&node, 0, 0, 3 * PAGE as u64, false).unwrap();
    assert_eq!((fs.getattr(node.ino).unwrap().size, used(&fs).0), (3 * PAGE as u64, 3));
    assert_eq!(fs.fallocate(&node, 0, 0, 5 * PAGE as u64, false), Err(Errno(ENOSPC)));
    assert_eq!(used(&fs).0, 3);
    write(&fs, &node, 0, &[9; 3 * PAGE]).unwrap();
    let punch = falloc::KEEP_SIZE | falloc::PUNCH_HOLE;
    fs.fallocate(&node, punch, PAGE as u64 - 2, PAGE as u64 + 4, false).unwrap();
    assert_eq!(used(&fs).0, 2);
    let mut expected = vec![9; 3 * PAGE];
    expected[PAGE - 2..2 * PAGE + 2].fill(0);
    assert_eq!(read(&fs, &node, 0, 4 * PAGE), expected);
    fs.fallocate(&node, falloc::ZERO_RANGE, 0, 1, false).unwrap();
    expected[0] = 0;
    assert_eq!(read(&fs, &node, 0, 4 * PAGE), expected);
}

fn loaded(mapping: &HostBinding, at: u64, length: u64) -> Vec<u8> {
    (at..at + length).map(|i| mapping.load(i).unwrap()).collect()
}

fn store(mapping: &HostBinding, at: u64, bytes: &[u8]) {
    for (i, byte) in bytes.iter().enumerate() {
        mapping.store(at + i as u64, *byte).unwrap();
    }
}

#[test]
fn a_store_through_a_mapping_and_a_write_see_each_other() {
    let fs = mounted(16, 8);
    let node = file(&fs, b"f");
    write(&fs, &node, 0, &[1; 2 * PAGE]).unwrap();
    let mapping = bind_host(node.clone(), 2 * PAGE as u64, true, true, true);
    write(&fs, &node, 10, b"write").unwrap();
    assert_eq!(loaded(&mapping, 10, 5), b"write");
    store(&mapping, 100, b"store");
    assert_eq!(read(&fs, &node, 100, 5), b"store");
    // A hole that a mapping covers takes a write's bytes too, and a cut page
    // gives a fault (POSIX mmap).
    fs.resize(&node, 3 * PAGE as u64, false, &|_| Ok(())).unwrap();
    let hole = bind_host(node.clone(), 3 * PAGE as u64, true, true, true);
    write(&fs, &node, 2 * PAGE as u64 + 7, b"late").unwrap();
    assert_eq!(loaded(&hole, 2 * PAGE as u64 + 7, 4), b"late");
    fs.resize(&node, PAGE as u64, false, &|_| Ok(())).unwrap();
    assert!(hole.load(PAGE as u64).is_err());
    drop(hole);
    // The store reaches the file, after which the page may leave the cache.
    sync_range(&node, 0, u64::MAX).unwrap();
    drop(mapping);
    while fs.service().unwrap() {}
    assert_eq!(node.map.resident_indices(), []);
    assert_eq!(read(&fs, &node, 100, 5), b"store");
    assert_eq!(read(&fs, &node, 10, 5), b"write");
}

/// Each end of one of several processes that run a program would otherwise
/// have the service look at every page of it.
#[test]
fn an_unmap_asks_for_a_retirement_only_of_pages_no_other_mapping_covers() {
    let fs = mounted(16, 8);
    let node = file(&fs, b"f");
    write(&fs, &node, 0, &[1; 3 * PAGE]).unwrap();
    let kept = bind_host(node.clone(), 2 * PAGE as u64, true, false, true);
    drop(bind_host(node.clone(), 2 * PAGE as u64, true, false, true));
    assert!(!node.map.eviction_pending());
    drop(bind_host(node.clone(), 3 * PAGE as u64, true, false, true));
    assert!(node.map.eviction_pending());
    while fs.service().unwrap() {}
    assert_eq!(node.map.resident_indices(), [0, 1]);
    drop(kept);
    while fs.service().unwrap() {}
    assert_eq!(node.map.resident_indices(), []);
}

#[test]
fn a_store_outlives_its_mapping_and_its_file_handle() {
    let fs = mounted(16, 8);
    let node = file(&fs, b"f");
    let ino = node.ino;
    write(&fs, &node, 0, &[1; PAGE]).unwrap();
    let mapping = bind_host(node.clone(), PAGE as u64, true, true, true);
    store(&mapping, 0, b"kept");
    drop(mapping);
    drop(node);
    let node = fs.open(ino).unwrap();
    assert_eq!(read(&fs, &node, 0, 4), b"kept");
    drop(node);
    while fs.service().unwrap() {}
    let node = fs.open(ino).unwrap();
    assert_eq!(node.map.resident_indices(), []);
    assert_eq!(read(&fs, &node, 0, 5), b"kept\x01");
}

#[test]
fn a_punch_under_a_mapping_shows_zeros_and_keeps_later_stores() {
    let fs = mounted(16, 8);
    let node = file(&fs, b"f");
    write(&fs, &node, 0, &[1; 2 * PAGE]).unwrap();
    let mapping = bind_host(node.clone(), 2 * PAGE as u64, true, true, true);
    store(&mapping, 0, b"gone");
    let punch = falloc::KEEP_SIZE | falloc::PUNCH_HOLE;
    fs.fallocate(&node, punch, 0, PAGE as u64 + 3, false).unwrap();
    assert_eq!(loaded(&mapping, 0, 4), [0; 4]);
    assert_eq!(loaded(&mapping, PAGE as u64, 5), [0, 0, 0, 1, 1]);
    store(&mapping, 1, b"new");
    sync_range(&node, 0, u64::MAX).unwrap();
    drop(mapping);
    while fs.service().unwrap() {}
    assert_eq!(read(&fs, &node, 0, 5), b"\0new\0");
}

/// cachestat(2) counts 512 pages at a time, so a writer gets its turn between them.
#[test]
fn pages_are_counted_in_parts() {
    std::thread_local! { static TAKEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
    let fs = mounted(2000, 8);
    let node = file(&fs, b"f");
    write(&fs, &node, 0, &vec![1; 700 * PAGE]).unwrap();
    write(&fs, &node, 5000 * PAGE as u64, &vec![1; 600 * PAGE]).unwrap();
    crate::sleep_lock::set_host_hardirq_check(|_, _| {
        TAKEN.set(TAKEN.get() + 1);
        false
    });
    let counted = |first, last| {
        TAKEN.set(0);
        (fs.cached(&node, first, last).unwrap().cached, TAKEN.get())
    };
    assert_eq!(counted(0, u64::MAX), (1300, 3));
    assert_eq!(counted(699, 5001), (2, 1));
    assert_eq!(counted(700, 5000), (0, 1));
}

#[test]
fn a_read_into_several_buffers_is_one_read() {
    let fs = mounted(16, 8);
    let node = file(&fs, b"pieces");
    let data: Vec<u8> = (0..3 * PAGE + 50).map(|at| (at % 251) as u8).collect();
    write(&fs, &node, 0, &data).unwrap();
    let mut pieces = vec![vec![0; 5000], vec![0; 5000], vec![0; 5000]];
    assert_eq!(fs.read_pieces(&node, 40, &mut pieces, true), Ok(data.len() - 40));
    assert!(pieces.concat()[..data.len() - 40] == data[40..]);
    assert_eq!(fs.read_pieces(&node, data.len() as u64, &mut pieces, true), Ok(0));
}
