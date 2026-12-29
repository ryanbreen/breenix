//! #4184 and ruling DEV-675(1)(b)-(c): rmdir(2) of a directory someone holds.
//! With entries it is ENOTEMPTY, held or not. Empty, it goes, and the holder
//! keeps an unlinked directory with no entries that takes no new one (POSIX
//! rmdir). On BreenFS the removal's records are those of a directory that is
//! not held, so a crash or a remount leaves no orphan of it to reclaim.
use crate::{
    attrs::InodeAttrs,
    block::cache::BufferCache,
    breenfs::{commit::{Committer, DeviceStore}, format::Superblock, ops::Files, recover, vfs::BreenFs},
    errno::Errno,
    host_mounts::Fixture,
    read_conformance::{Disk, NoWait},
    syscall_errno::*,
    tmpfs::Tmpfs,
    vfs::{file::OpenFile, mount_request::TmpfsOptions, *},
};
use std::sync::{Arc, Mutex};

const TOTAL: u64 = 16384;
const DIR: NewNode<'static> = NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) };
const FILE: NewNode<'static> = NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) };

/// An empty checkpoint, converted to a journalled volume as breenfs-convert does.
pub fn journalled() -> Arc<Disk> {
    let device = Arc::new(Disk { bytes: Mutex::new(vec![0; TOTAL as usize * 4096]), writable: true });
    let sb = Superblock { fs_uuid: [0x84; 16], generation: 1, slot: 1, total_blocks: TOTAL, global_reserve: 4096,
        next_root_id: 2, dirhash_key: [0x41; 16], ..Superblock::default() };
    let mut files = Files::format(DeviceStore(device.as_ref()), &sb).unwrap();
    files.fsync(device.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let chosen = recover::recover(device.as_ref(), true).unwrap();
    crate::breenfs::journal_apply::add_region(device.as_ref(), chosen, 2048).unwrap().unwrap();
    device
}

pub fn mount(device: &Arc<Disk>, id: usize) -> Arc<BreenFs<NoWait>> {
    BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(NoWait)), id, 1).unwrap()
}

fn image(device: &Arc<Disk>) -> Arc<Disk> {
    Arc::new(Disk { bytes: Mutex::new(device.bytes.lock().unwrap().clone()), writable: true })
}

/// The directory `dir` is held for the call, as it is by rmdir(2)'s path walk.
fn rmdir(fs: &dyn FileSystem, dir: u64, name: &[u8]) -> Result<(), Errno> {
    let _parent = fs.open(dir)?;
    let expected = fs.lookup(dir, name)?;
    let owner = fs.getattr(expected)?.attrs.uid;
    fs.remove(dir, name, Remove { directory: true, expected, owner, parent: fs.getattr(dir)?.attrs })
}

/// getdents64 through the holder's descriptor at `pos`, and the names it gave.
fn listed(fs: &Arc<dyn FileSystem>, node: &Arc<VNode>, pos: u64) -> (Result<u64, Errno>, Vec<Vec<u8>>) {
    let mut names = Vec::new();
    let open = OpenFile::new(fs.clone(), node.clone());
    let end = open.dirents(pos, &mut |entry, _| { names.push(entry.name); Ok(true) });
    (end, names)
}

/// relatime for a directory, as black-box runs on Linux show it: the first
/// listing after a change moves the access time, also within the second of that
/// change, and the next one does not.
fn a_listing_is_a_read(fs: Arc<dyn FileSystem>) {
    use crate::time::with_unix_time_ns;
    let root = fs.root().unwrap();
    let dir = with_unix_time_ns(100, 10, || fs.create(root, b"d", DIR)).unwrap();
    let open = OpenFile::new(fs.clone(), fs.open(dir).unwrap());
    let atime = |at: (u64, u32)| {
        with_unix_time_ns(at.0, at.1, || open.listed());
        let times = fs.getattr(dir).unwrap().times;
        (times.atime.sec, times.atime.nsec)
    };
    assert_eq!(atime((100, 20)), (100, 20));
    assert_eq!(atime((100, 30)), (100, 20), "a second listing");
    with_unix_time_ns(100, 40, || fs.create(dir, b"f", FILE)).unwrap();
    assert_eq!(atime((100, 50)), (100, 50), "after a new entry");
    assert_eq!(atime((86_499, 0)), (100, 50));
    assert_eq!(atime((86_500, 60)), (86_500, 60), "a day later");
}

/// The getdents64 call that returns nothing is a read of the directory as well,
/// whether it searches for the end or remembers it: it says where it ended, and
/// its caller goes on to `listed`.
#[test]
fn a_remembered_end_is_a_read_too() {
    use crate::time::with_unix_time_ns;
    let fs: Arc<dyn FileSystem> = mount(&journalled(), 4_184_042);
    let root = fs.root().unwrap();
    let dir = with_unix_time_ns(100, 10, || fs.create(root, b"d", DIR)).unwrap();
    let open = OpenFile::new(fs.clone(), fs.open(dir).unwrap());
    let read = |sec, pos, ended| with_unix_time_ns(sec, 0, || {
        let listed = open.dirent_names(pos, ended, &mut |_, _| Ok(true)).unwrap();
        open.listed();
        (listed, fs.getattr(dir).unwrap().times.atime.sec)
    });
    let (listed, atime) = read(200, 0, None);
    assert_eq!(atime, 200);
    let (listed, atime) = read(300, listed.next, listed.end);
    assert!(listed.end.is_some());
    assert_eq!(atime, 200, "within a day");
    assert_eq!(read(200 + 86_400, listed.next, listed.end).1, 200 + 86_400, "a day later");
}

#[test]
fn listing_a_directory_follows_relatime() {
    let fs = mount(&journalled(), 4_184_040);
    a_listing_is_a_read(fs.clone());
    fs.sync().unwrap();
    a_listing_is_a_read(Tmpfs::new(4_184_041, TmpfsOptions::default(), crate::statfs_support::BY_ROOT, false).unwrap());
}

/// The place that a removed directory keeps for its holder comes from its own
/// removal. The number of a directory that nobody held can be another one's
/// before the first rmdir(2) has returned.
fn the_place_is_that_of_the_removal(fs: Arc<dyn FileSystem>, reused: bool) {
    let root = fs.root().unwrap();
    let (one, two) = (fs.create(root, b"one", DIR).unwrap(), fs.create(root, b"two", DIR).unwrap());
    let first = fs.create(one, b"first", DIR).unwrap();
    rmdir(fs.as_ref(), one, b"first").unwrap();
    let second = fs.create(two, b"second", DIR).unwrap();
    assert_eq!(first == second, reused);
    let held = fs.open(second).unwrap();
    assert!(names::removed_from(&held).unwrap().is_none());
    rmdir(fs.as_ref(), two, b"second").unwrap();
    let (parent, name) = names::removed_from(&held).unwrap().unwrap();
    assert_eq!((parent.ino, name.as_slice()), (two, &b"second"[..]));
    drop(parent);
    // It keeps the parent, whose own removal does not end the way up.
    rmdir(fs.as_ref(), root, b"two").unwrap();
    let (parent, _) = names::removed_from(&held).unwrap().unwrap();
    assert_eq!((parent.ino, fs.getattr(two).unwrap().nlink), (two, 0));
    let (above, name) = names::removed_from(&parent).unwrap().unwrap();
    assert_eq!((above.ino, name.as_slice()), (root, &b"two"[..]));
}

#[test]
fn a_removed_directory_keeps_the_place_of_its_own_removal() {
    the_place_is_that_of_the_removal(mount(&journalled(), 4_184_050), false);
    the_place_is_that_of_the_removal(Tmpfs::new(4_184_051, TmpfsOptions::default(), crate::statfs_support::BY_ROOT, false).unwrap(), true);
}

/// The contract BreenFS, tmpfs, and ext2 share, on an empty root.
fn removes_a_held_directory(fs: Arc<dyn FileSystem>) {
    let root = fs.root().unwrap();
    let links = fs.getattr(root).unwrap().nlink;
    let dir = fs.create(root, b"held", DIR).unwrap();
    let held = fs.open(dir).unwrap();
    fs.create(dir, b"entry", DIR).unwrap();
    assert_eq!(rmdir(fs.as_ref(), root, b"held"), Err(Errno(ENOTEMPTY)));
    assert!(fs.lookup(dir, b"entry").is_ok(), "a refused rmdir changed the directory");
    rmdir(fs.as_ref(), dir, b"entry").unwrap();

    rmdir(fs.as_ref(), root, b"held").unwrap();
    assert_eq!(fs.lookup(root, b"held"), Err(Errno(ENOENT)));
    assert_eq!(fs.getattr(root).unwrap().nlink, links);
    let gone = fs.getattr(dir).unwrap();
    assert_eq!((gone.ino, gone.kind, gone.nlink), (dir, NodeKind::Directory, 0));
    // getdents(2): ENOENT, before the dots and after them.
    for pos in [0, 2] {
        assert_eq!(listed(&fs, &held, pos), (Err(Errno(ENOENT)), Vec::new()));
    }

    let file = fs.create(root, b"file", FILE).unwrap();
    let absent = Err(Errno(ENOENT));
    assert_eq!(fs.lookup(dir, b"entry"), absent);
    for node in [DIR, FILE, NewNode::Symlink { attrs: InodeAttrs::new(0o777, 0, 0), target: b"t" }] {
        assert_eq!(fs.create(dir, b"new", node), absent, "a removed directory took a new entry");
    }
    let made = fs.create_open(dir, b"new", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)), &mut |_| Ok(()));
    assert_eq!(made, Err(Errno(ENOENT)));
    assert_eq!(fs.link(file, dir, b"new", &|_, _| Ok(())), Err(Errno(ENOENT)));
    let moved = fs.rename(root, b"file", dir, b"new", RenameMode::Replace, &|_, _, _, _| Ok(()));
    assert_eq!(moved, Err(Errno(ENOENT)));
    assert_eq!(fs.lookup(root, b"file"), Ok(file));

    // fchmod(2), fstat(2), and fsync(2) through the holder's descriptor.
    fs.setattr(dir, SetAttr { mode: Some(0o700), ..SetAttr::default() }).unwrap();
    fs.fsync(&held, false).unwrap();
    let gone = fs.getattr(dir).unwrap();
    assert_eq!((gone.attrs.mode & 0o7777, gone.nlink), (0o700, 0));

    // The name is free, and its next directory is another one.
    let next = fs.create(root, b"held", DIR).unwrap();
    assert_eq!(fs.getattr(next).unwrap().nlink, 2);
    assert_ne!((next, fs.open(next).unwrap().incarnation), (dir, held.incarnation));
    assert_eq!(fs.getattr(dir).unwrap().nlink, 0);
}

#[test]
fn breenfs_removes_a_held_directory() {
    let fs = mount(&journalled(), 4_184_001);
    removes_a_held_directory(fs.clone());
    fs.sync().unwrap();
}

#[test]
fn tmpfs_removes_a_held_directory_and_frees_it_at_the_last_close() {
    let fs: Arc<dyn FileSystem> = Tmpfs::new(4_184_002, TmpfsOptions::default(), crate::statfs_support::BY_ROOT, false).unwrap();
    let free = fs.statfs().unwrap().free_inodes;
    removes_a_held_directory(fs.clone());
    // "file" and the second "held" are left.
    assert_eq!(fs.statfs().unwrap().free_inodes, free - 2);
}

/// The host's ext2 inode table counts no holders, so this checks what a
/// removed directory does, not that its holder no longer refuses the removal.
#[test]
fn ext2_keeps_a_removed_directory_empty() {
    let disk = Fixture::new();
    removes_a_held_directory(Arc::new(crate::adapter::Ext2Adapter::new(disk.pin())));
}

/// Make /keep and /held, publish them, and remove /held, held as asked.
fn removed(id: usize, held: bool) -> (Arc<Disk>, Arc<BreenFs<NoWait>>, u64, Option<Arc<VNode>>) {
    let device = journalled();
    let fs = mount(&device, id);
    let dir = fs.create(2, b"held", DIR).unwrap();
    fs.create(2, b"keep", FILE).unwrap();
    fs.sync().unwrap();
    let node = held.then(|| fs.open(dir).unwrap());
    rmdir(fs.as_ref(), 2, b"held").unwrap();
    (device, fs, dir, node)
}

/// What a mount of `device` after a power cut finds, which the image checker
/// passes once that mount has published its recovery.
fn recovered(device: Arc<Disk>, id: usize, dir: u64, present: bool, tag: &str) {
    let fs = mount(&device, id);
    if present {
        assert_eq!(fs.lookup(2, b"held"), Ok(dir), "{tag}");
        assert_eq!(fs.getattr(2).unwrap().nlink, 3, "{tag}");
        fs.create(dir, b"usable", FILE).unwrap();
    } else {
        assert_eq!(fs.lookup(2, b"held"), Err(Errno(ENOENT)), "{tag}");
        assert_eq!(fs.getattr(dir), Err(Errno(ENOENT)), "{tag}: the removed directory came back");
        assert_eq!(fs.getattr(2).unwrap().nlink, 2, "{tag}");
        fs.create(2, b"held", DIR).unwrap();
    }
    assert!(fs.lookup(2, b"keep").is_ok(), "{tag}");
    fs.sync().unwrap();
    drop(fs);
    crate::test_image::check(&device.bytes.lock().unwrap(), tag);
}

/// A power cut while the directory is still held: before its removal is
/// durable, after an fsync's journal entry holds it, and after a checkpoint.
#[test]
fn a_power_cut_keeps_or_removes_a_held_directory_whole() {
    let (device, fs, dir, held) = removed(4_184_010, true);
    recovered(image(&device), 4_184_011, dir, true, "held-before");
    let checkpoint = || recover::recover(device.as_ref(), false).unwrap().generation;
    let before = checkpoint();
    let keep = fs.open(fs.lookup(2, b"keep").unwrap()).unwrap();
    fs.write(&keep, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, b"data").unwrap();
    fs.fsync(&keep, false).unwrap();
    assert_eq!(checkpoint(), before, "the fsync published a checkpoint, not a journal entry");
    recovered(image(&device), 4_184_012, dir, false, "held-journal");
    fs.sync().unwrap();
    assert!(checkpoint() > before);
    crate::test_image::check(&device.bytes.lock().unwrap(), "held-raw");
    recovered(image(&device), 4_184_013, dir, false, "held-checkpoint");
    // The holder outlives each of those publications.
    assert_eq!(fs.getattr(dir).unwrap().nlink, 0);
    drop(held);
    fs.sync().unwrap();
    assert_eq!(fs.getattr(dir), Err(Errno(ENOENT)), "the last close left the directory behind");
}

/// Holding a directory over its removal costs no space: after the last close,
/// and again after a remount, the volume is one nobody held it on.
#[test]
fn a_held_directory_leaks_no_space() {
    let settled = |id: usize, held: bool| {
        let (device, fs, _, node) = removed(id, held);
        fs.sync().unwrap();
        drop(node);
        // The reuse rule quarantines released blocks for two generations.
        for name in [b"a", b"b", b"c"] {
            fs.create(2, name, FILE).unwrap();
            fs.sync().unwrap();
        }
        let live = fs.statfs().unwrap();
        fs.shutdown("home", u64::MAX).unwrap();
        drop(fs);
        let fs = mount(&device, id + 1);
        let again = fs.statfs().unwrap();
        (live.free_blocks, live.free_inodes, again.free_blocks, again.free_inodes)
    };
    assert_eq!(settled(4_184_020, true), settled(4_184_030, false));
}

/// open(2): O_DIRECTORY on anything but a directory is ENOTDIR, a symbolic
/// link that O_NOFOLLOW kept from being followed included (#4238).
#[test]
fn a_directory_open_of_a_symbolic_link_is_enotdir() {
    use crate::open_directory::{check_kind, O_DIRECTORY, O_NOFOLLOW, O_RDONLY, O_WRONLY};
    let link = |flags| check_kind(NodeKind::Symlink, flags);
    assert_eq!(link(O_DIRECTORY | O_NOFOLLOW), Err(ENOTDIR as u64));
    assert_eq!(link(O_NOFOLLOW), Err(ELOOP as u64));
    assert_eq!(check_kind(NodeKind::Regular, O_DIRECTORY), Err(ENOTDIR as u64));
    assert_eq!(check_kind(NodeKind::Regular, O_WRONLY), Ok(()));
    assert_eq!(check_kind(NodeKind::Directory, O_DIRECTORY | O_NOFOLLOW | O_RDONLY), Ok(()));
    assert_eq!(check_kind(NodeKind::Directory, O_WRONLY), Err(EISDIR as u64));
}
