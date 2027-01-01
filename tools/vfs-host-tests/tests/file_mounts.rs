//! Mounts on files, and virtual filesystems that are mounted read-only.
use super::*;
use crate::fs::vfs::held_names::{self, HeldName};
use crate::statfs_support::places;
use crate::vfs::RenameMode;

fn file(fs: &dyn FileSystem, parent: u64, name: &[u8]) -> u64 {
    fs.create(parent, name, NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap()
}

/// `mount --bind FROM TO`, two files that are in the root directory.
fn bind(tree: &Tree, from: &[u8], to: Place) -> Result<(), Errno> {
    let root = tree.fs.root()?;
    let node = tree.fs.open(tree.fs.lookup(root, from)?)?;
    let name = HeldName::new(tree.root, node.mount, node.ino, root, from)?;
    mount_ops::bind_file(tree.root, node, name, to).map(drop)
}

fn info() -> String {
    String::from_utf8(mount_ops::info(registry::INITIAL, b"/").unwrap()).unwrap()
}

/// The mount and the inode that `path` leads to.
fn found(caller: &Caller, path: &[u8]) -> Result<(usize, u64), u64> {
    match caller.walk(path)?.target {
        Target::Inode { mount, ino, .. } => Ok((mount.0, ino)),
        _ => Err(ENOENT as u64),
    }
}

// mount(2), MS_BIND: a file on a file, which has flags of its own. mountinfo, as a black-box
// run on Linux has it.
#[test]
fn a_file_is_bound_onto_a_file() {
    for make in [Tree::new, deep_paths::breenfs as fn() -> Tree] {
        let tree = make();
        let fs = tree.fs.as_ref();
        let root = fs.root().unwrap();
        let [source, covered, other] = [&b"source"[..], b"covered", b"other"].map(|name| file(fs, root, name));
        let caller = Caller::new();
        assert_eq!(found(&caller, b"/covered"), Ok((tree.root, covered)));
        bind(&tree, b"source", tree.at_root(b"covered")).unwrap();
        let id = at(b"/covered");
        for path in [&b"/covered"[..], b"covered", b"/a/../covered"] {
            assert_eq!(found(&caller, path), Ok((id, source)), "{path:?}");
        }
        for path in [&b"/covered/"[..], b"/covered/x", b"/covered/.."] {
            assert_eq!(found(&caller, path), Err(ENOTDIR as u64), "{path:?}");
        }
        assert_eq!(native_namei::file_path(id, 0, b"covered", true).unwrap(), b"/covered");
        assert!(caller.walk(b"/covered").unwrap().is_mount_point());
        // rename(2) and unlink(2) of what is mounted there say EBUSY.
        let entry = native_namei::resolve_rename("/covered").unwrap();
        assert!(entry.is_mount_point() && entry.entry_dir().is_none());
        drop(entry);
        mount_ops::remount(id, true, RO, b"", &Credentials::kernel()).unwrap();
        assert_eq!((registry::may_write(id), registry::may_write(tree.root)), (Err(Errno(EROFS)), Ok(())));
        let line = |root: &str| format!(" {root} /covered ro - {} ", tree.fs.kind().unwrap());
        assert!(info().contains(&line("/source")), "{}", info());
        // The name follows the file.
        let a = fs.lookup(root, b"a").unwrap();
        fs.rename(root, b"source", a, b"moved", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
        held_names::renamed(fs.open(source).unwrap().mount, source, (root, b"source"), (a, b"moved"));
        assert!(info().contains(&line("/a/moved")), "{}", info());
        // One more goes on top, and has the same name.
        let top = (id, source);
        let claim = registry::pin(id).unwrap();
        let place = Place { path: b"/covered".to_vec(), cover: Some(top), parent: Some(top), custody: Some(Arc::new(())), claim: None, on: Some(claim) };
        bind(&tree, b"other", place).unwrap();
        let upper = registry::topmost(id, source);
        assert_eq!(found(&caller, b"/covered"), Ok((upper, other)));
        assert_eq!(registry::mount_point(upper).unwrap().unwrap(), b"/covered");
        registry::unmount(upper, false).unwrap();
        // A copy of the namespace has it, and so has a bind of its directory with MS_REC.
        let copy = Copy::new();
        assert!(mount_ops::info(copy.space, b"/").unwrap().windows(9).any(|part| part == b"/covered "));
        drop(copy);
        mount_ops::bind(tree.root, fs.open(root).unwrap(), tree.at_root(b"b"), true).unwrap();
        assert!(matches!(found(&caller, b"/b/covered"), Ok((_, ino)) if ino == source));
        assert_eq!(caller.walk(b"/b/covered").unwrap().mount_flags(), Some(RO));
        registry::detach(at(b"/b")).unwrap();
        // As its thread does: what nobody uses holds the file no longer.
        assert_eq!(unmount::end_idle(), None);
        // MS_MOVE to another file.
        mount_ops::move_mount(id, tree.at_root(b"other")).unwrap();
        assert_eq!((found(&caller, b"/covered"), found(&caller, b"/other")), (Ok((tree.root, covered)), Ok((id, source))));
        // A removed file stays as long as it is mounted.
        let attrs = fs.getattr(a).unwrap().attrs;
        fs.remove(a, b"moved", Remove { directory: false, expected: source, owner: Kuid::ROOT, parent: attrs }).unwrap();
        assert!(info().contains(" /a/moved//deleted /other ro - "), "{}", info());
        assert_eq!(fs.getattr(source).unwrap().nlink, 0);
        unmount(id, 0).unwrap();
        assert_eq!(found(&caller, b"/other"), Ok((tree.root, other)));
        // Gone as any file is that nobody has open.
        let plain = file(fs, a, b"plain");
        fs.remove(a, b"plain", Remove { directory: false, expected: plain, owner: Kuid::ROOT, parent: attrs }).unwrap();
        assert_eq!(fs.getattr(source).is_err(), fs.getattr(plain).is_err());
    }
}

// mount(2), MS_REMOUNT | MS_BIND | MS_RDONLY of /proc: the mount is read-only, and no other one.
// mount_namespaces(7): who did not make it so cannot change that.
#[test]
fn a_virtual_filesystem_is_mounted_read_only() {
    let tree = Tree::new();
    let (proc, _, inner) = two_procs(&tree);
    let caller = Caller::new();
    let may_change = |path: &[u8]| caller.walk(path).unwrap().may_change();
    for mount_only in [true, false] {
        mount_ops::remount(inner, mount_only, RO, b"", &Credentials::kernel()).unwrap();
        assert_eq!((may_change(b"/a/proc/1/status"), may_change(b"/proc/1/status")), (Err(EROFS as u64), Ok(())));
        assert!(info().contains(" / /a/proc ro - proc proc rw\n"), "{}", info());
        mount_ops::remount(inner, mount_only, RW, b"", &Credentials::kernel()).unwrap();
        assert_eq!(may_change(b"/a/proc/1/status"), Ok(()));
    }
    assert_eq!(mount_ops::remount(inner, false, RO, b"hidepid=2", &Credentials::kernel()), Err(Errno(EINVAL)));
    mount_ops::remount(inner, true, RO, b"", &Credentials::kernel()).unwrap();
    registry::set_flags(proc, RO).unwrap();
    let (space, _held) = registry::copy_space(registry::INITIAL, &lesser()).unwrap();
    assert_eq!((registry::shows_proc(space), registry::shows_proc(registry::INITIAL)), (Some(true), Some(false)));
    let copied = registry::list_mounts().into_iter().find(|(id, path, ..)| path == "/a/proc" && *id != inner).unwrap().0;
    assert_eq!(mount_ops::remount(copied, true, RW, b"", &Credentials::kernel()), Err(Errno(EPERM)));
    mount_ops::remount(copied, true, MountFlags { nosuid: true, ..RO }, b"", &Credentials::kernel()).unwrap();
    registry::set_flags(proc, RW).unwrap();
    registry::detach_space(space);
    registry::unmount(proc, true).unwrap();
}

/// Defect: the boot's /dev/pts was read-only in mountinfo alone. A walk stayed on /dev, and so
/// its terminals, and a bind of it, had the flags of /dev.
#[test]
fn the_boots_devpts_has_its_own_flags() {
    let tree = Tree::new();
    directory(tree.fs.as_ref(), tree.fs.root().unwrap(), b"dev");
    let dev = registry::mount("/dev", "devfs");
    let pts = registry::mount("/dev/pts", "devpts");
    let caller = Caller::new();
    let may_change = |path: &[u8]| caller.walk(path).unwrap().may_change();
    assert_eq!(caller.walk(b"/dev/pts").unwrap().entered, Some(pts));
    mount_ops::remount(pts, true, RO, b"", &Credentials::kernel()).unwrap();
    for (path, answer) in [(&b"/dev/pts"[..], Err(EROFS as u64)), (b"/dev/pts/0", Err(EROFS as u64)), (b"/dev/null", Ok(())), (b"/dev/pts/../null", Ok(())), (b"/dev", Ok(()))] {
        assert_eq!(may_change(path), answer, "{path:?}");
    }
    assert_eq!((caller.chdir(b"/dev/pts"), caller.chdir(b"..")), (Ok("/dev/pts".into()), Ok("/dev".into())));
    caller.chdir(b"/").unwrap();
    mount_ops::bind_virtual(dev, "/dev", false, tree.at_root(b"b"), true).unwrap();
    assert_eq!((may_change(b"/b/pts/0"), may_change(b"/b/null")), (Err(EROFS as u64), Ok(())));
    registry::detach(at(b"/b")).unwrap();
    let copy = Copy::new();
    let copied = mount_ops::info(copy.space, b"/").unwrap();
    assert!(String::from_utf8(copied).unwrap().contains(" / /dev/pts ro - devpts "));
    drop(copy);
    mount_ops::remount(pts, true, RW, b"", &Credentials::kernel()).unwrap();
    assert_eq!(may_change(b"/dev/pts/0"), Ok(()));
    registry::unmount(pts, true).unwrap();
    registry::unmount(dev, true).unwrap();
}

/// The place of the entry `path` of the virtual filesystem that is mounted as `on`.
fn inside(on: usize, path: &str) -> Place {
    let key = (on, places::keep(path).unwrap().0);
    let named = [registry::mount_point(on).unwrap().unwrap(), path.strip_prefix("/proc").unwrap().as_bytes().to_vec()].concat();
    Place { path: named, cover: Some(key), parent: Some(key), custody: Some(Arc::new(())), claim: None, on: Some(registry::pin(on).unwrap()) }
}

// `mount --bind /proc/sys /proc/sys`, and read-only, as a service manager does it for
// ProtectKernelTunables=. mountinfo as a black-box run on Linux has it.
#[test]
fn a_part_of_a_virtual_filesystem_is_mounted() {
    let tree = Tree::new();
    let (proc, _, inner) = two_procs(&tree);
    let caller = Caller::new();
    let walked = |path: &[u8]| caller.walk(path).unwrap();
    let may_change = |path: &[u8]| walked(path).may_change();
    mount_ops::bind_virtual(inner, "/proc/sys", false, inside(inner, "/proc/sys"), false).unwrap();
    let sys = walked(b"/a/proc/sys").entered.unwrap();
    mount_ops::remount(sys, true, RO, b"", &Credentials::kernel()).unwrap();
    for path in [&b"/a/proc/sys"[..], b"/a/proc/sys/kernel", b"/a/proc/sys/kernel/shmmax", b"/a/proc/1/../sys/kernel/.."] {
        assert_eq!((walked(path).virtual_mount, may_change(path)), (Some(sys), Err(EROFS as u64)), "{path:?}");
    }
    assert_eq!((may_change(b"/a/proc/1/status"), may_change(b"/proc/sys/kernel/shmmax")), (Ok(()), Ok(())));
    assert!(info().contains(" /sys /a/proc/sys ro - proc proc rw\n"), "{}", info());
    // Out of it, and its name.
    assert_eq!(walked(b"/a/proc/sys/../1/status").virtual_mount, Some(inner));
    assert_eq!(caller.chdir(b"/a/proc/sys/kernel"), Ok("/a/proc/sys/kernel".into()));
    assert_eq!(walked(b"shmmax").virtual_mount, Some(sys));
    assert_eq!((walked(b"..").entered, walked(b"../..").entered), (Some(sys), Some(inner)));
    assert_eq!(found(&caller, b"../../.."), found(&caller, b"/a"));
    caller.chdir(b"/").unwrap();
    // One more on top, and a file of the disk on a file.
    mount_ops::bind_virtual(proc, "/proc/sys/kernel", false, inside(sys, "/proc/sys/kernel"), false).unwrap();
    let kernel = walked(b"/a/proc/sys/kernel").entered.unwrap();
    assert_eq!((may_change(b"/a/proc/sys/kernel/shmmax"), may_change(b"/a/proc/sys")), (Ok(()), Err(EROFS as u64)));
    let root = tree.fs.root().unwrap();
    let source = file(tree.fs.as_ref(), root, b"source");
    bind(&tree, b"source", inside(kernel, "/proc/sys/kernel/shmmax")).unwrap();
    let (on, ino) = found(&caller, b"/a/proc/sys/kernel/shmmax").unwrap();
    assert_eq!((ino, registry::mount_point(on).unwrap().unwrap()), (source, b"/a/proc/sys/kernel/shmmax".to_vec()));
    assert_eq!(caller.walk(b"/a/proc/sys/kernel/shmmax/x").err(), Some(ENOTDIR as u64));
    // A bind with MS_REC has what is mounted on it, and a copy of the namespace has it all.
    mount_ops::bind_virtual(inner, "/proc", false, tree.at_root(b"b"), true).unwrap();
    assert!(matches!(found(&caller, b"/b/sys/kernel/shmmax"), Ok((_, ino)) if ino == source));
    assert_eq!(may_change(b"/b/sys"), Err(EROFS as u64));
    assert!(info().contains(" /sys /b/sys ro - "), "{}", info());
    registry::detach(at(b"/b")).unwrap();
    let copy = Copy::new();
    let text = String::from_utf8(mount_ops::info(copy.space, b"/").unwrap()).unwrap();
    assert!(text.contains(" /sys /a/proc/sys ro - ") && text.contains(" /source /a/proc/sys/kernel/shmmax "), "{text}");
    drop(copy);
    // An unmount shows what was there. What is covered cannot be unmounted, and a new /proc
    // would show what is hidden here.
    assert_eq!(unmount(sys, 0), Err(Errno(EBUSY)));
    for id in [on, kernel, sys] {
        unmount(id, 0).unwrap();
    }
    assert_eq!((walked(b"/a/proc/sys").virtual_mount, may_change(b"/a/proc/sys")), (Some(inner), Ok(())));
    registry::unmount(inner, true).unwrap();
    assert_eq!(registry::shows_proc(registry::INITIAL), Some(false));
    mount_ops::bind_virtual(proc, "/proc/sys", false, inside(proc, "/proc/sys"), false).unwrap();
    assert_eq!(registry::shows_proc(registry::INITIAL), None);
    unmount(walked(b"/proc/sys").entered.unwrap(), 0).unwrap();
    // An entry that is a file, on a file of the disk.
    mount_ops::bind_virtual(proc, "/proc/sys/kernel/shmmax", true, tree.at_root(b"source"), false).unwrap();
    let shown = walked(b"/source");
    assert!(shown.is_virtual_file() && shown.is_mount_point());
    assert_eq!(shown.virtual_path(), Some("/proc/sys/kernel/shmmax"));
    assert!(info().contains(" /sys/kernel/shmmax /source rw - proc proc rw\n"), "{}", info());
    unmount(shown.entered.unwrap(), 0).unwrap();
    for path in ["/proc/1/status", "/dev/pts/0", "/dev/shm/x", "/sys/class/net/eth0"] {
        assert_eq!(places::keep(path).err(), Some(Errno(EINVAL)), "{path}");
    }
}
