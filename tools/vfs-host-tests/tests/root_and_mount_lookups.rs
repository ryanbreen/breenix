//! Lookups that the pathname cache answers for a process with a root directory
//! of its own, and through every mount of one filesystem: as fast as others,
//! and never an answer that belongs to another root or mount.
use super::*;
use crate::vfs::path_cache;

fn breenfs() -> Tree {
    Tree::on("breenfs", |root| held_rmdir::mount(&held_rmdir::journalled(), root))
}

fn file(fs: &dyn FileSystem, parent: u64, name: &[u8]) -> u64 {
    fs.create(parent, name, NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap()
}

fn link(fs: &dyn FileSystem, parent: u64, name: &[u8], target: &[u8]) {
    fs.create(parent, name, NewNode::Symlink { attrs: InodeAttrs::new(0o777, 0, 0), target }).unwrap();
}

fn own() -> Credentials {
    Credentials::current(false).unwrap()
}

/// The inode that the cache alone finds for stat(2), if it can.
fn cached(path: &[u8], cred: &Credentials) -> Option<u64> {
    native_namei::cached_stat_from(path, true, None, cred, &mut core::mem::MaybeUninit::uninit()).map(|(_, attrs)| attrs.ino)
}

/// The mount and the inode that open(2) finds, or its error.
fn opened(path: &[u8], cred: &Credentials) -> Result<(usize, u64), u64> {
    match resolve_from(path, true, None, cred)?.target {
        Target::Inode { mount, ino, .. } => Ok((mount.0, ino)),
        Target::Absent { .. } => Err(ENOENT as u64),
        _ => panic!("{path:?} is on no filesystem"),
    }
}

/// What stat(2) does: the cache, else the walk that fills it.
fn stat(path: &[u8], cred: &Credentials) -> Result<u64, u64> {
    if let Some(ino) = cached(path, cred) {
        return Ok(ino);
    }
    let found = native_namei::resolve_attrs_from(path, true, None, cred)?;
    found.terminal_attrs.map(|(_, attrs)| attrs.ino).ok_or(ENOENT as u64)
}

/// Stat every directory on the way to `path`, and `path`, as programs do.
fn warm(path: &[u8], cred: &Credentials) {
    for _ in 0..2 {
        for at in (1..path.len()).filter(|&at| path[at] == b'/') {
            stat(&path[..at], cred).unwrap();
        }
        stat(path, cred).unwrap();
    }
}

/// Give this thread another process, with the directories `dirs`.
fn become_process(dirs: SharedWorkingDir) -> SharedWorkingDir {
    crate::process::DIRS.with(|own| own.borrow_mut().replace(dirs)).unwrap()
}

// chroot(2) changes the calling process alone, so another one keeps its fast
// lookups, and each finds what is below its own root.
#[test]
fn a_chroot_slows_no_other_process_and_shares_no_answer() {
    let tree = breenfs();
    let fs = tree.fs.as_ref();
    let root = fs.root().unwrap();
    let a = fs.lookup(root, b"a").unwrap();
    let [outside, inside] = [root, a].map(|above| {
        let d = directory(fs, above, b"d");
        (file(fs, d, b"leaf"), file(fs, above, b"leaf"))
    });
    let caller = Caller::new();
    for path in [&b"/leaf"[..], b"/d/leaf", b"/a/d/leaf"] {
        warm(path, &own());
    }
    let cost = || registry::acquisition_test::count(|| opened(b"/a/d/leaf", &own()).unwrap()).1;
    let before = cost();

    caller.chroot(b"/a");
    warm(b"/d/leaf", &own());
    warm(b"/leaf", &own());
    let jailed = become_process(SharedWorkingDir::default());
    for _ in 0..2 {
        // The one with the namespace's root.
        assert_eq!(cached(b"/a/d/leaf", &own()), Some(inside.0), "a chroot elsewhere slowed this process");
        assert_eq!((cached(b"/d/leaf", &own()), cached(b"/leaf", &own())), (Some(outside.0), Some(outside.1)));
        assert_eq!(cost(), before, "a chroot elsewhere made this process's open longer");
        assert_eq!(resolve_from(b"/a/d/leaf", true, None, &own()).unwrap().whole_path().unwrap(), b"/a/d/leaf");
        let free = become_process(jailed.share());
        // The one in /a.
        assert_eq!((cached(b"/d/leaf", &own()), cached(b"/leaf", &own())), (Some(inside.0), Some(inside.1)));
        assert_eq!(cached(b"/a/d/leaf", &own()), None);
        assert_eq!(stat(b"/a/d/leaf", &own()), Err(ENOENT as u64));
        let found = resolve_from(b"/d/leaf", true, None, &own()).unwrap();
        assert_eq!(found.whole_path().unwrap(), b"/a/d/leaf", "the pathname from the root of the mount tree");
        assert_eq!(opened(b"/d/leaf", &own()), Ok((tree.root, inside.0)));
        become_process(free);
    }
    // Two that have different roots.
    become_process(jailed.copy());
    caller.chroot(b"/d");
    warm(b"/leaf", &own());
    let deeper = become_process(jailed);
    assert_eq!(cached(b"/leaf", &own()), Some(inside.1));
    become_process(deeper);
    assert_eq!(cached(b"/leaf", &own()), Some(inside.0));
    // A root that is removed has no entries, whatever was there.
    fs.unlink_file(fs.lookup(a, b"d").unwrap(), b"leaf", &|_, _| Ok(())).unwrap().unwrap();
    assert_eq!(stat(b"/leaf", &own()), Err(ENOENT as u64));
}

/// The ways out of a chroot at `jail`, each cold and then warm, after another
/// process has made the same names warm from the namespace's root. `top` is a
/// file above the jail, whose name nothing in it has.
fn no_way_out(caller: &Caller, jail: &[u8], (mount, ino): (usize, u64), leaf: u64, top: u64) {
    let from = |start: &WorkingDir, path: &[u8]| {
        match resolve_from(path, true, Some(start.clone()), &own()).map(|found| found.target) {
            Ok(Target::Inode { ino, .. }) => Ok(ino),
            Ok(_) => Err(ENOENT as u64),
            Err(errno) => Err(errno),
        }
    };
    let dir = |path: &[u8]| native_namei::working_dir(&caller.walk(path).unwrap()).unwrap();
    warm(b"/top", &own());
    // Descriptors from before the chroot.
    let (above, within) = (dir(b"/"), dir(&[jail, b"/d"].concat()));
    caller.chroot(jail);
    let outside: [&[u8]; 10] = [
        b"/top", b"/../top", b"/d/../../top", b"/d/../../../../top", b"/./../top", b"//top", b"/absolute", b"/upward",
        b"/d/absolute", b"/linked/../../top",
    ];
    for _ in 0..3 {
        for path in outside {
            assert_eq!(cached(path, &own()), None, "{path:?}");
            assert_eq!(stat(path, &own()), Err(ENOENT as u64), "{path:?}");
            assert_eq!(opened(path, &own()), Err(ENOENT as u64), "{path:?}");
        }
        for path in [&b"/"[..], b"/..", b"/../..", b"/d/..", b"/d/../..", b"/d/../../.."] {
            assert_eq!(opened(path, &own()), Ok((mount, ino)), "{path:?}");
            assert_eq!(stat(path, &own()), Ok(ino), "{path:?}");
        }
        for path in [&b"/d/leaf"[..], b"/../d/leaf", b"/d/../../d/leaf", b"/linked/leaf"] {
            assert_eq!(opened(path, &own()), Ok((mount, leaf)), "{path:?}");
            assert_eq!(stat(path, &own()), Ok(leaf), "{path:?}");
        }
        // A descriptor of a directory outside still leads there, and absolute
        // names and links from it start at the root all the same.
        assert_eq!(from(&above, b"top"), Ok(top));
        assert_eq!(from(&above, b"/top"), Err(ENOENT as u64));
        assert_eq!(from(&above, &[&jail[1..], b"/absolute"].concat()), Err(ENOENT as u64));
        assert_eq!(from(&within, b"leaf"), Ok(leaf));
        assert_eq!(from(&within, b".."), Ok(ino));
        assert_eq!(from(&within, b"../.."), Ok(ino));
        assert_eq!(from(&within, b"../../top"), Err(ENOENT as u64));
        let up = native_namei::lookup_held_directory(b"..", &dir(b"/"), &own());
        assert!(up.is_none(), "`..` of the root is for the walk that knows it");
    }
    assert_eq!(cached(b"/d/leaf", &own()), Some(leaf), "a process with a root of its own has no fast lookups");
    // unlink(2) by a warm absolute name takes the one below the root.
    let removed = native_namei::unlink_from(b"/d/leaf", None, &own(), &|parent, name| {
        parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
    });
    assert!(removed.is_ok());
    assert_eq!(caller.chdir(b"/d").unwrap(), b"/d");
    assert_eq!(caller.chdir(b"../../..").unwrap(), b"/");
}

/// `d/leaf` below directory `ino`, and links that lead to `/top`. The file.
fn furnish(fs: &dyn FileSystem, ino: u64) -> u64 {
    let d = directory(fs, ino, b"d");
    link(fs, ino, b"absolute", b"/top");
    link(fs, ino, b"upward", b"../../top");
    link(fs, ino, b"linked", b"/d");
    link(fs, d, b"absolute", b"/top");
    file(fs, d, b"leaf")
}

#[test]
fn no_lookup_leads_out_of_a_chroot_at_an_ordinary_directory() {
    let tree = breenfs();
    let fs = tree.fs.as_ref();
    let root = fs.root().unwrap();
    let top = file(fs, root, b"top");
    let jail = directory(fs, fs.lookup(root, b"b").unwrap(), b"jail");
    let leaf = furnish(fs, jail);
    let caller = Caller::new();
    warm(b"/b/jail/d/leaf", &own());
    no_way_out(&caller, b"/b/jail", (tree.root, jail), leaf, top);
    assert_eq!(fs.lookup(root, b"top"), Ok(top));
}

// The same directory through a bind mount, which is another mount with the
// same inodes, and one that shows the jail from outside.
#[test]
fn no_lookup_leads_out_of_a_chroot_at_a_bind_mount() {
    let tree = breenfs();
    let fs = tree.fs.as_ref();
    let root = fs.root().unwrap();
    let top = file(fs, root, b"top");
    let jail = directory(fs, fs.lookup(root, b"b").unwrap(), b"jail");
    let leaf = furnish(fs, jail);
    mount_ops::bind(tree.root, fs.open(jail).unwrap(), tree.at_root(b"a"), false).unwrap();
    let caller = Caller::new();
    warm(b"/b/jail/d/leaf", &own());
    warm(b"/a/d/leaf", &own());
    no_way_out(&caller, b"/a", (at(b"/a"), jail), leaf, top);
}

// A bind mount in the jail of a directory outside it: its files are in, and
// `..` from its top is the jail's directory, not the one it has outside.
#[test]
fn a_bind_mount_in_a_chroot_ends_at_its_top() {
    let tree = breenfs();
    let fs = tree.fs.as_ref();
    let root = fs.root().unwrap();
    let [a, b] = [&b"a"[..], b"b"].map(|name| fs.lookup(root, name).unwrap());
    file(fs, root, b"top");
    let shown = directory(fs, b, b"shown");
    let (leaf, beside) = (file(fs, shown, b"leaf"), file(fs, b, b"beside"));
    let point = directory(fs, a, b"m");
    mount_ops::bind(tree.root, fs.open(shown).unwrap(), tree.place(tree.root, a, b"m", b"/a/m"), false).unwrap();
    let bound = at(b"/a/m");
    let caller = Caller::new();
    warm(b"/a/m/leaf", &own());
    warm(b"/b/beside", &own());
    caller.chroot(b"/a");
    warm(b"/m/leaf", &own());
    assert_eq!(cached(b"/m/leaf", &own()), Some(leaf));
    assert_eq!(opened(b"/m/leaf", &own()), Ok((bound, leaf)));
    for path in [&b"/m/.."[..], b"/m/../..", b"/m/../../.."] {
        assert_eq!(opened(path, &own()), Ok((tree.root, a)), "{path:?}");
    }
    for path in [&b"/m/../beside"[..], b"/m/../../top", b"/beside", b"/b/beside"] {
        assert_eq!(stat(path, &own()), Err(ENOENT as u64), "{path:?}");
    }
    // Without the mount, the directory below it is back, and it is empty.
    registry::unmount(bound, false).unwrap();
    assert_eq!(cached(b"/m/leaf", &own()), None);
    assert_eq!(stat(b"/m/leaf", &own()), Err(ENOENT as u64));
    assert_eq!(opened(b"/m", &own()), Ok((tree.root, point)));
    assert_eq!(fs.lookup(b, b"beside"), Ok(beside));
}

// proc_pid_root(5): /proc/self/root is the caller's root directory, and `..`
// from it stays there. The fixture's link is /proc/1/cwd.
#[test]
fn the_link_to_the_own_root_leads_no_further() {
    use crate::namei_support::procfs::HELD_DIR;
    let tree = breenfs();
    let root = tree.fs.root().unwrap();
    file(tree.fs.as_ref(), root, b"top");
    let id = registry::allocate_id().unwrap();
    let jail: Arc<dyn FileSystem> = held_rmdir::mount(&held_rmdir::journalled(), id);
    let top = jail.root().unwrap();
    let a = tree.fs.lookup(root, b"a").unwrap();
    registry::register(registry::MountPoint::new(
        id, b"/a".to_vec(), "breenfs", RW, registry::Backend::Fs(jail.clone()), top, Some((tree.root, a)), Some((tree.root, root)),
    ).unwrap()).unwrap();
    let leaf = furnish(jail.as_ref(), top);
    directory(jail.as_ref(), top, b"proc");
    let place = tree.place(id, top, b"proc", b"/a/proc");
    mount_ops::new_virtual(place, "proc", RW, None, b"proc".to_vec(), crate::process::pid_ns::PidNs::FIRST).unwrap();
    let caller = Caller::new();
    warm(b"/a/d/leaf", &own());
    warm(b"/top", &own());
    caller.chroot(b"/a");
    *HELD_DIR.lock().unwrap() = Some((id, registry::INITIAL));
    let found = [&b"/proc/1/cwd"[..], b"/proc/1/cwd/..", b"/proc/1/cwd/../..", b"/proc/1/cwd/d/leaf", b"/proc/1/cwd/top",
        b"/proc/1/cwd/../top", b"/proc/1/cwd/absolute"].map(|path| [(); 2].map(|()| opened(path, &own())));
    *HELD_DIR.lock().unwrap() = None;
    let gone = Err(ENOENT as u64);
    let expected = [Ok((id, top)), Ok((id, top)), Ok((id, top)), Ok((id, leaf)), gone, gone, gone];
    assert_eq!(found, expected.map(|answer| [answer; 2]));
}

// mount_namespaces(7): the same root directory in two namespaces is of two
// mounts, and each has what is mounted below its own.
#[test]
fn a_chroot_in_another_namespace_has_that_ones_mounts() {
    let tree = breenfs();
    let fs = tree.fs.as_ref();
    let a = fs.lookup(fs.root().unwrap(), b"a").unwrap();
    let m = directory(fs, a, b"m");
    let hidden = file(fs, m, b"leaf");
    file(fs, fs.root().unwrap(), b"top");
    let copy = Copy::new();
    // Mounted in the copy alone.
    mount_ops::new_tmpfs(tree.place(copy.of(tree.root), a, b"m", b"/a/m"), b"t".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    let inner = copy.walk(b"/a/m").unwrap().0;
    let (over, over_root) = root_of(inner);
    let shown = file(over.as_ref(), over_root.ino, b"other");
    let caller = Caller::new();
    caller.chroot(b"/a");
    let here = own();
    let mut there = own();
    there.space = copy.space;
    for _ in 0..3 {
        assert_eq!(stat(b"/m/leaf", &here), Ok(hidden));
        // The root directory of this process is still the other namespace's,
        // and a lookup below it goes by the mounts there.
        assert_eq!(cached(b"/m/leaf", &there), None);
        assert_eq!(opened(b"/m/leaf", &there), Ok((tree.root, hidden)));
    }
    assert_eq!(cached(b"/m/leaf", &here), Some(hidden));
    // As unshare(2) and setns(2) move it.
    let copies: Vec<_> = copy.ids.iter().map(|(from, copy)| (*from, registry::pin(*copy).unwrap())).collect();
    crate::process::DIRS.with(|dirs| dirs.borrow().as_ref().unwrap().remap(&copies));
    drop(copies);
    for _ in 0..3 {
        assert_eq!(stat(b"/m/leaf", &there), Err(ENOENT as u64));
        assert_eq!(stat(b"/m/other", &there), Ok(shown));
        assert_eq!(stat(b"/../top", &there), Err(ENOENT as u64));
        assert_eq!(opened(b"/m/../..", &there), Ok((copy.of(tree.root), a)));
    }
}

// One filesystem at several places, as an installed system has it: each lookup
// is answered by the cache, and by the mount it went through.
#[test]
fn every_mount_of_one_filesystem_has_fast_lookups_and_its_own_flags() {
    let tree = breenfs();
    let fs = tree.fs.as_ref();
    let root = fs.root().unwrap();
    let a = fs.lookup(root, b"a").unwrap();
    let sub = directory(fs, a, b"sub");
    let deep = directory(fs, sub, b"deep");
    let (leaf, low) = (file(fs, sub, b"leaf"), file(fs, deep, b"leaf"));
    let point = directory(fs, deep, b"in");
    // The whole of it at /b, one folder at "/a b", and that folder once more
    // below itself, two mounts away from the root.
    mount_ops::bind(tree.root, fs.open(root).unwrap(), tree.at_root(b"b"), false).unwrap();
    mount_ops::bind(tree.root, fs.open(sub).unwrap(), tree.at_root(b"a b"), false).unwrap();
    let (whole, folder) = (at(b"/b"), at(b"/a b"));
    mount_ops::bind(tree.root, fs.open(sub).unwrap(), tree.place(folder, deep, b"in", b"/a b/deep/in"), false).unwrap();
    let inner = at(b"/a b/deep/in");
    let flags = [
        (whole, RO),
        (folder, MountFlags { noexec: true, ..RW }),
        (inner, MountFlags { nosuid: true, nodev: true, ..RW }),
        (tree.root, RW),
    ];
    for (id, flags) in flags {
        mount_ops::remount(id, true, flags, b"", &Credentials::kernel()).unwrap();
    }
    // A tmpfs covers the folder in the root mount, and in no other.
    mount_ops::new_tmpfs(tree.place(tree.root, sub, b"deep", b"/a/sub/deep"), b"t".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    let over = at(b"/a/sub/deep");
    let (covering, top) = root_of(over);
    let above = file(covering.as_ref(), top.ino, b"leaf");

    let _caller = Caller::new();
    let paths: [(&[u8], usize, u64, MountFlags); 7] = [
        (b"/a/sub/leaf", tree.root, leaf, RW),
        (b"/b/a/sub/leaf", whole, leaf, RO),
        (b"/b/a/sub/deep/leaf", whole, low, RO),
        (b"/a b/leaf", folder, leaf, flags[1].1),
        (b"/a b/deep/leaf", folder, low, flags[1].1),
        (b"/a b/deep/in/leaf", inner, leaf, flags[2].1),
        (b"/a b/deep/in/deep/leaf", inner, low, flags[2].1),
    ];
    for (path, ..) in paths {
        warm(path, &own());
    }
    for (path, mount, ino, flags) in paths {
        let name = String::from_utf8_lossy(path);
        assert_eq!(cached(path, &own()), Some(ino), "{name}: no fast lookup through this mount");
        let (found, reads) = registry::acquisition_test::count(|| {
            resolve_from(path, true, None, &own()).unwrap().mount().unwrap().0
        });
        // One question, and the use of a mount other than the root's.
        assert_eq!((found, reads), (mount, 1 + u64::from(mount != tree.root)), "{name}");
        let found = resolve_from(path, true, None, &own()).unwrap();
        assert_eq!(found.whole_path().unwrap(), path);
        assert_eq!(found.exec_flags(registry::INITIAL), Some(flags), "{name}");
        assert_eq!(registry::may_write(mount).is_err(), flags.read_only, "{name}");
    }
    // What covers the folder in one mount does not in the others.
    assert_eq!(stat(b"/a/sub/deep/leaf", &own()), Ok(above));
    // A read-only mount refuses the edit that the others' cache would allow.
    let unlink = |path: &[u8]| native_namei::unlink_from(path, None, &own(), &|parent, name| {
        parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
    }).map(|rest| rest.is_none());
    assert_eq!(unlink(b"/b/a/sub/leaf"), Ok(false));
    assert_eq!(unlink(b"/a b/leaf"), Ok(true));
    for path in [&b"/a/sub/leaf"[..], b"/b/a/sub/leaf", b"/a b/deep/in/leaf"] {
        assert_eq!(stat(path, &own()), Err(ENOENT as u64), "{path:?}");
    }
    // `..` from the top of a folder's mount is where it is mounted.
    assert_eq!(opened(b"/a b/..", &own()), Ok((tree.root, root)));
    assert_eq!(opened(b"/a b/deep/in/..", &own()), Ok((folder, deep)));
    // Once they have gone, the paths lead to what they covered.
    registry::unmount(inner, false).unwrap();
    assert_eq!(opened(b"/a b/deep/in", &own()), Ok((folder, point)));
    assert_eq!(stat(b"/a b/deep/in/deep/leaf", &own()), Err(ENOENT as u64));
    registry::unmount(folder, false).unwrap();
    assert_eq!(stat(b"/a b/deep/leaf", &own()), Err(ENOENT as u64));
}

// The cache holds the top directory of a bind mount only while it is mounted,
// so that rmdir(2) gives its space back after the unmount.
#[test]
fn the_top_of_a_bind_mount_is_let_go_with_the_mount() {
    let tree = breenfs();
    let fs = tree.fs.as_ref();
    let root = fs.root().unwrap();
    let sub = directory(fs, root, b"sub");
    mount_ops::bind(tree.root, fs.open(sub).unwrap(), tree.at_root(b"b"), false).unwrap();
    let caller = Caller::new();
    directory(fs, sub, b"d");
    warm(b"/b/d", &own());
    let held = Arc::downgrade(&path_cache::cached_anchor(fs, sub).expect("a mount's top is kept"));
    assert!(held.upgrade().is_some());
    registry::unmount(at(b"/b"), false).unwrap();
    rmdir(&caller, b"/sub/d");
    rmdir(&caller, b"/sub");
    assert!(held.upgrade().is_none(), "the cache holds a directory that is no mount's top any more");
    assert_eq!(fs.getattr(sub), Err(Errno(ENOENT)));
}

// mount(2): "Since Linux 2.4 ... multiple mounts can be stacked on the same
// mount point": a pathname leads to the last one, and umount(2) shows the one
// below it again.
#[test]
fn a_mount_on_a_mount_is_what_a_pathname_finds_until_it_goes() {
    let tree = breenfs();
    let root = tree.fs.root().unwrap();
    let caller = Caller::new();
    let on = |(id, ino): (usize, u64)| mount_ops::Place {
        path: b"/a".to_vec(), cover: Some((id, ino)), parent: Some((id, ino)), custody: Some(Arc::new(())), claim: None, on: None,
    };
    let filled = |name: &[u8]| {
        let (id, ino) = opened(b"/a", &own()).unwrap();
        file(root_of(id).0.as_ref(), ino, name);
        warm(&[b"/a/", name].concat(), &own());
        (id, ino)
    };
    let tmpfs = |place| mount_ops::new_tmpfs(place, b"t".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    tmpfs(tree.at_root(b"a"));
    let low = filled(b"low");
    tmpfs(on(low));
    let high = filled(b"high");
    mount_ops::new_virtual(on(high), "proc", RW, None, b"p".to_vec(), crate::process::pid_ns::PidNs::FIRST).unwrap();
    let proc = resolve_from(b"/a", true, None, &own()).unwrap().entered.unwrap();
    assert_eq!(registry::virtual_top(proc), Some("/proc"));
    // getcwd(2) names the one directory that all three are on, once.
    assert_eq!(caller.chdir(b"/a"), Ok("/a".into()));
    tmpfs(on((proc, 0)));
    let last = opened(b"/a", &own()).unwrap();
    assert_eq!((registry::virtual_top(last.0), caller.chdir(b"/a")), (None, Ok("/a".into())));
    directory(root_of(last.0).0.as_ref(), last.1, b"in");
    assert_eq!((caller.chdir(b"in"), caller.chdir(b"../..")), (Ok("/a/in".into()), Ok("/".into())));
    unmount(last.0, 0).unwrap();
    registry::unmount(proc, false).unwrap();
    assert_eq!((caller.chdir(b"/a"), caller.chdir(b"..")), (Ok("/a".into()), Ok("/".into())));

    let seen = || [&b"/a/low"[..], b"/a/high"].map(|path| stat(path, &own()).is_ok());
    assert_eq!((opened(b"/a", &own()), seen()), (Ok(high), [false, true]));
    assert_eq!(opened(b"/a/..", &own()), Ok((tree.root, root)));
    unmount(high.0, 0).unwrap();
    assert_eq!((opened(b"/a", &own()), seen()), (Ok(low), [true, false]));
    unmount(low.0, 0).unwrap();
    assert_eq!(opened(b"/a", &own()).unwrap().0, tree.root);
}
