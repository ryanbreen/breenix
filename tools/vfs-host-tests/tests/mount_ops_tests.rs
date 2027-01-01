//! mount(2)'s operations and mountinfo's lines, through the kernel's registry
//! with a memory filesystem at `/`.
use crate::fs::attrs::Kuid;
use crate::{
    attrs::{InodeAttrs, MountFlags},
    process::user_ns::UserNs,
    breenfs::vfs::dirty_heap_bound::sweep_allocation,
    errno::Errno,
    held_rmdir,
    fs::native_namei::{self, resolve_from, HeldDir, Mount, SharedWorkingDir, Target, WorkingDir},
    mount_ops::{self, Place},
    mount_table_tests::lesser,
    permissions::Credentials,
    statfs_support::{mount as registry, unmount::{self, unmount, MNT_DETACH}, HeldMounts, TEST_MOUNTS},
    syscall_errno::*,
    tmpfs::Tmpfs,
    mount_table::{Kind, MountPin},
    vfs::{mount_request::TmpfsOptions, FileSystem, NewNode, Remove, VNode},
};
use std::sync::Arc;

#[path = "root_and_mount_lookups.rs"]
mod root_and_mount_lookups;
#[path = "ending_mounts.rs"]
mod ending_mounts;
#[path = "file_mounts.rs"]
mod file_mounts;
#[path = "deep_paths.rs"]
mod deep_paths;

const RW: MountFlags =
    MountFlags { read_only: false, nosuid: false, nodev: false, noexec: false, noatime: false, nodiratime: false };
const RO: MountFlags = MountFlags { read_only: true, ..RW };

/// `/` with the directories a, b, and `a b`, and whatever the test mounts on it.
struct Tree {
    root: usize,
    fs: Arc<dyn FileSystem>,
    /// Unmounts what the test leaves.
    _registry: HeldMounts,
}

impl Tree {
    fn new() -> Self {
        Self::on("tmpfs", |root| Tmpfs::new(root, TmpfsOptions::default(), crate::statfs_support::BY_ROOT, false).unwrap())
    }

    /// The same directories on the filesystem that `mount` makes.
    fn on(kind: &'static str, mount: impl FnOnce(usize) -> Arc<dyn FileSystem>) -> Self {
        let registry_lock = TEST_MOUNTS.lock();
        let root = registry::allocate_id().unwrap();
        let fs = mount(root);
        let ino = fs.root().unwrap();
        let entry = registry::MountPoint::new(
            root, b"/".to_vec(), kind, RW, registry::Backend::Fs(fs.clone()), ino, None, None,
        ).unwrap();
        registry::register(entry).unwrap();
        for name in [&b"a"[..], b"b", b"a b"] {
            directory(fs.as_ref(), ino, name);
        }
        Tree { root, fs, _registry: registry_lock }
    }

    /// A mount point in directory `parent` of mount `on`, as a walk finds it.
    fn place(&self, on: usize, parent: u64, name: &[u8], path: &[u8]) -> Place {
        let fs = registry::filesystem(on).unwrap();
        let node = fs.open(fs.lookup(parent, name).unwrap()).unwrap();
        self.try_place(on, parent, node, path).unwrap()
    }

    fn try_place(&self, on: usize, parent: u64, node: Arc<VNode>, path: &[u8]) -> Result<Place, Errno> {
        let claim = registry::mounting(on, node.ino)?;
        Ok(Place { path: path.to_vec(), cover: Some((on, node.ino)), parent: Some((on, parent)), custody: Some(node), claim: Some(claim), on: None })
    }

    fn at_root(&self, name: &[u8]) -> Place {
        let path = [b"/", name].concat();
        self.place(self.root, self.fs.root().unwrap(), name, &path)
    }

    fn tmpfs(&self, name: &[u8], flags: MountFlags, data: &[u8]) -> usize {
        mount_ops::new_tmpfs(self.at_root(name), b"scratch".to_vec(), flags, data, &Credentials::kernel()).unwrap();
        at(&[b"/", name].concat())
    }
}

fn at(path: &[u8]) -> usize {
    let mut ids = registry::list_mounts().into_iter().map(|(id, ..)| id);
    ids.find(|id| registry::mount_point(*id).unwrap().as_deref() == Some(path)).expect("mounted")
}

fn directory(fs: &dyn FileSystem, parent: u64, name: &[u8]) -> u64 {
    fs.create(parent, name, NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).unwrap()
}

fn root_of(id: usize) -> (Arc<dyn FileSystem>, Arc<VNode>) {
    let fs = registry::filesystem(id).unwrap();
    let node = fs.open(registry::root_inode(id).unwrap()).unwrap();
    ((*fs).clone(), node)
}

#[test]
fn each_mount_carries_its_own_flags() {
    let tree = Tree::new();
    let first = tree.tmpfs(b"a", MountFlags { nodev: true, noexec: true, ..RW }, b"size=64k");
    assert_eq!(registry::may_write(first), Ok(()));
    let (_, node) = root_of(first);
    mount_ops::bind(first, node, tree.at_root(b"b"), false).unwrap();
    let bound = at(b"/b");
    // mount(2): a bind has its source's flags, whatever the call passed.
    assert_eq!(registry::flags_on(bound), Some(MountFlags { nodev: true, noexec: true, ..RW }));
    // MS_REMOUNT | MS_BIND makes this mount alone read-only; data is ignored.
    mount_ops::remount(bound, true, RO, b"nonsense", &Credentials::kernel()).unwrap();
    assert_eq!(registry::may_write(bound), Err(Errno(EROFS)));
    assert_eq!(registry::may_write(first), Ok(()));
    // MS_REMOUNT alone makes the filesystem read-only, so its bind is too.
    mount_ops::remount(first, false, RO, b"", &Credentials::kernel()).unwrap();
    assert_eq!(registry::filesystem(bound).unwrap().read_only(), Ok(true));
    mount_ops::remount(first, false, RW, b"size=128k", &Credentials::kernel()).unwrap();
    assert_eq!(registry::filesystem(first).unwrap().statfs().unwrap().blocks, 32);
    assert_eq!(registry::may_write(first), Ok(()));
    assert_eq!(registry::may_write(bound), Err(Errno(EROFS)));
}

#[test]
fn a_read_only_remount_is_refused_while_a_file_is_open_for_writing() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (_, node) = root_of(id);
    mount_ops::bind(id, node, tree.at_root(b"b"), false).unwrap();
    let writer = registry::hold(at(b"/b"), true).unwrap();
    // The filesystem is written through its other mount.
    assert_eq!(mount_ops::remount(id, false, RO, b"", &Credentials::kernel()), Err(Errno(EBUSY)));
    assert_eq!(registry::filesystem(id).unwrap().read_only(), Ok(false));
    assert_eq!(mount_ops::remount(at(b"/b"), true, RO, b"", &Credentials::kernel()), Err(Errno(EBUSY)));
    // This mount has no writer of its own.
    mount_ops::remount(id, true, RO, b"", &Credentials::kernel()).unwrap();
    mount_ops::remount(id, true, RW, b"", &Credentials::kernel()).unwrap();
    drop(writer);
    mount_ops::remount(id, false, RO, b"", &Credentials::kernel()).unwrap();
    // A refused option leaves the mount read-only.
    assert_eq!(mount_ops::remount(id, false, RW, b"huge=always", &Credentials::kernel()), Err(Errno(EINVAL)));
    assert_eq!(registry::may_write(id), Err(Errno(EROFS)));
    assert_eq!(registry::filesystem(id).unwrap().read_only(), Ok(true));
}

#[test]
fn binds_show_a_subtree_and_unmount_alone() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(id);
    let sub = directory(fs.as_ref(), node.ino, b"sub");
    let inner = fs.open(sub).unwrap();
    mount_ops::bind(id, inner, tree.at_root(b"b"), false).unwrap();
    let bound = at(b"/b");
    assert_eq!(registry::root_inode(bound), Some(sub));
    assert!(Arc::ptr_eq(&registry::filesystem(bound).unwrap(), &fs));
    let file = fs.create(node.ino, b"file", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let file = fs.open(file).unwrap();
    assert_eq!(mount_ops::bind(id, file, tree.at_root(b"a b"), false), Err(Errno(ENOTDIR)));
    // A file that is open through the bind keeps that alone, and the source goes first.
    let open = registry::hold(bound, false).unwrap();
    assert_eq!(unmount(bound, 0), Err(Errno(EBUSY)));
    assert_eq!(unmount(id, 0), Ok(()));
    assert!(Arc::ptr_eq(&registry::filesystem(bound).unwrap(), &fs));
    drop(open);
    assert_eq!(unmount(bound, 0), Ok(()));
}

/// Defect: an unmount looked for users in the table of processes, and a chdir(2) or
/// chroot(2) that had looked its directory up and not yet entered it was in none: the
/// process then was on a mount that had gone. One of the two fails, whichever is first.
#[test]
fn a_directory_is_entered_or_its_mount_goes() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let caller = Caller::new();
    let looked_up = || native_namei::working_dir(&caller.walk(b"/a").unwrap()).unwrap();
    // The unmount comes first.
    let (cwd, root) = (looked_up(), looked_up());
    assert_eq!(unmount(id, 0), Ok(()));
    assert_eq!((caller.enter(cwd), HeldDir::new(root).map(|_| ())), (Err(ENOENT as u64), Err(ENOENT as u64)));
    assert_eq!(caller.chdir(b"."), Ok("/".into()));
    // The process does.
    let id = tree.tmpfs(b"a", RW, b"");
    assert_eq!(caller.enter(looked_up()), Ok("/a".into()));
    assert_eq!(unmount(id, 0), Err(Errno(EBUSY)));
    // MNT_DETACH leaves the directory to it, without a name. Its own `..` stays there.
    let fs = Arc::downgrade(&registry::filesystem(id).unwrap());
    assert_eq!(unmount(id, MNT_DETACH), Ok(()));
    assert_eq!(caller.chdir(b".."), Err(ENOENT as u64));
    assert_eq!(caller.walk(b".").unwrap().entered.is_some(), false);
    assert!(fs.upgrade().is_some());
    caller.chdir(b"/").unwrap();
    assert_eq!(unmount::end_idle(), None);
    assert!(fs.upgrade().is_none());
}

/// Defect: a mount was hidden while its filesystem ended, and a program that opened a file
/// by its name then had the file that the mount covers, also when the filesystem could not
/// end and the mount came back. The mount is as before while what is dirty is written, and a
/// walk waits while the filesystem stops, also one in a copy of the namespace that is made
/// then. The copy itself waits for nobody.
#[test]
fn a_walk_waits_to_see_whether_a_mount_goes() {
    use std::{sync::mpsc::channel, time::Duration};
    let tree = Tree::new();
    for refused in [true, false] {
        let id = registry::allocate_id().unwrap();
        let (fs, gate) = crate::fat_tests::waiting(id);
        let cover = on_name(&tree, b"a", id, fs);
        *gate.0.lock().unwrap() = 1;
        let ended = std::thread::spawn(move || unmount(id, 0));
        stopped(&gate);
        assert!(matches!(registry::enter(cover), Some(registry::Entered::Fs(on, _)) if on == id));
        until_it_ends(&gate, id);
        let (done, answer) = channel();
        let (made, copied_at) = channel();
        let (copied, root) = (done.clone(), tree.root);
        let walks = [
            std::thread::spawn(move || done.send(walk(0, b"/a").unwrap().0).unwrap()),
            std::thread::spawn(move || {
                let copy = Copy::new();
                made.send(()).unwrap();
                let on = copy.walk(b"/a").unwrap().0;
                copied.send(if on == copy.of(root) { root } else { id }).unwrap();
            }),
        ];
        copied_at.recv_timeout(Duration::from_secs(20)).expect("the copy waits");
        assert!(answer.recv_timeout(Duration::from_millis(100)).is_err(), "it did not wait");
        go(&gate, if refused { 3 } else { 0 });
        assert_eq!(ended.join().unwrap(), if refused { Err(Errno(ENOMEM)) } else { Ok(()) });
        for _ in 0..2 {
            let on = answer.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!(on, if refused { id } else { tree.root });
        }
        for walk in walks {
            walk.join().unwrap();
        }
        if refused {
            registry::unmount(id, true).unwrap();
        }
    }
}

/// Mount the filesystem `fs`, which the number `id` was allocated for, on `name` of `/`.
fn on_name(tree: &Tree, name: &[u8], id: usize, fs: Arc<dyn FileSystem>) -> (usize, u64) {
    let Place { path, cover, parent, custody, claim: _claim, .. } = tree.at_root(name);
    let ino = fs.root().unwrap();
    let mut entry = registry::MountPoint::new(id, path, "vfat", RW, registry::Backend::Fs(fs), ino, cover, parent).unwrap();
    entry.custody = custody;
    registry::register(entry).unwrap();
    cover.unwrap()
}

/// Wait until the disk behind `gate` has stopped in a flush.
fn stopped(gate: &crate::fat_tests::Gate) {
    let state = gate.0.lock().unwrap();
    drop(gate.1.wait_while(state, |state| *state != 2).unwrap());
}

fn go(gate: &crate::fat_tests::Gate, state: u32) {
    *gate.0.lock().unwrap() = state;
    gate.1.notify_all();
}

/// Let the unmount of `id` go on to a flush in which its filesystem is ending.
fn until_it_ends(gate: &crate::fat_tests::Gate, id: usize) {
    stopped(gate);
    while !registry::is_ending(id) {
        go(gate, 1);
        stopped(gate);
    }
}

/// Defect: a mount that was made while the one below it was unmounted was there, and no
/// name led to it. The lower one is in use from the moment in which the directory was
/// claimed.
#[test]
fn no_mount_is_made_on_one_that_goes() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (fs, root) = root_of(id);
    directory(fs.as_ref(), root.ino, b"sub");
    let made = |place| mount_ops::new_tmpfs(place, b"scratch".to_vec(), RW, b"", &Credentials::kernel()).map(|_| ());
    let place = tree.place(id, root.ino, b"sub", b"/a/sub");
    assert_eq!(unmount(id, 0), Err(Errno(EBUSY)));
    drop(place);
    let place = tree.place(id, root.ino, b"sub", b"/a/sub");
    let sub = fs.open(fs.lookup(root.ino, b"sub").unwrap()).unwrap();
    assert_eq!(unmount(id, MNT_DETACH), Ok(()));
    assert!(made(place).is_err());
    assert_eq!(unmount::end_idle(), None);
    assert_eq!(tree.try_place(id, root.ino, sub, b"/a/sub").err(), Some(Errno(ENOENT)));
    assert_eq!(registry::list_mounts().len(), 1);
}

/// rmdir(2) of a mount point is EBUSY by whatever name reaches it. The table
/// says so, since holding the directory no longer refuses its removal.
#[test]
fn a_mount_point_and_a_bind_source_are_in_use_through_every_name() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(id);
    let [sub, other] = [&b"sub"[..], b"other"].map(|name| directory(fs.as_ref(), node.ino, name));
    let shown = directory(fs.as_ref(), node.ino, b"shown");
    mount_ops::bind(id, node, tree.at_root(b"b"), false).unwrap();
    let alias = at(b"/b");
    mount_ops::new_tmpfs(tree.place(id, fs.root().unwrap(), b"sub", b"/a/sub"), b"t".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    mount_ops::bind(id, fs.open(shown).unwrap(), tree.at_root(b"a b"), false).unwrap();
    let removing = |mount, ino| registry::removing(mount, ino, || Ok(()));
    for mount in [id, alias] {
        assert_eq!(removing(mount, sub), Err(Errno(EBUSY)), "a mount point");
        assert_eq!(removing(mount, shown), Err(Errno(EBUSY)), "a bind's source");
        assert_eq!(removing(mount, other), Ok(()));
    }
    registry::unmount(at(b"/a/sub"), false).unwrap();
    assert_eq!(removing(alias, sub), Ok(()));
}

/// A mount or a bind that arrives while rmdir(2) is removing its directory, as
/// when the removal waits for a frozen filesystem to thaw, and one that
/// resolved the directory before the removal and is made after it.
#[test]
fn no_mount_is_made_on_a_directory_that_rmdir_removes() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(id);
    mount_ops::bind(id, node.clone(), tree.at_root(b"b"), false).unwrap();
    let alias = at(b"/b");
    for name in [&b"covered"[..], b"shown"] {
        let ino = directory(fs.as_ref(), node.ino, name);
        let held = fs.open(ino).unwrap();
        let mounts = registry::list_mounts().len();
        let mount = || match name {
            b"covered" => {
                let place = tree.try_place(id, node.ino, held.clone(), b"/a/covered")?;
                mount_ops::new_tmpfs(place, b"t".to_vec(), RW, b"", &Credentials::kernel())
            }
            _ => mount_ops::bind(id, held.clone(), tree.at_root(b"a b"), false),
        };
        let which = Remove {
            directory: true, expected: ino, owner: Kuid::ROOT, parent: fs.getattr(node.ino).unwrap().attrs,
        };
        let mut during = None;
        // The rmdir names the directory through the filesystem's other mount.
        let removed = registry::removing(alias, ino, || {
            during = Some(mount());
            fs.remove(node.ino, name, which)
        });
        assert_eq!((during, removed), (Some(Err(Errno(EBUSY))), Ok(())));
        assert_eq!(mount(), Err(Errno(ENOENT)), "a mount on a removed directory");
        assert_eq!(registry::list_mounts().len(), mounts);
    }
}

#[test]
fn a_move_keeps_the_mount_and_the_mounts_below_it() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(id);
    directory(fs.as_ref(), node.ino, b"sub");
    let below = tree.place(id, node.ino, b"sub", b"/a/sub");
    mount_ops::new_tmpfs(below, b"inner".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    let inner = at(b"/a/sub");
    // mount(2): ELOOP for a target below the source, EINVAL for `/`.
    let (inner_fs, inner_root) = root_of(inner);
    directory(inner_fs.as_ref(), inner_root.ino, b"deep");
    let deep = tree.place(inner, inner_root.ino, b"deep", b"/a/sub/deep");
    assert_eq!(mount_ops::move_mount(id, deep), Err(Errno(ELOOP)));
    assert_eq!(mount_ops::move_mount(tree.root, tree.at_root(b"b")), Err(Errno(EINVAL)));
    mount_ops::move_mount(id, tree.at_root(b"b")).unwrap();
    assert_eq!((at(b"/b"), at(b"/b/sub")), (id, inner));
    // The directory it left is uncovered.
    let left = tree.fs.lookup(tree.fs.root().unwrap(), b"a").unwrap();
    assert!(registry::enter((tree.root, left)).is_none());
    tree.tmpfs(b"a", RW, b"");
}

/// Each mount's ID and its mount point in mountinfo (proc_pid_mountinfo(5),
/// fields 1 and 5).
fn points() -> Vec<(usize, String)> {
    let text = String::from_utf8(mount_ops::info(0, b"/").unwrap()).unwrap();
    let words = text.lines().map(|line| line.split(' ').collect::<Vec<_>>());
    words.map(|word| (word[0].parse().unwrap(), word[4].to_string())).collect()
}

// proc_pid_mountinfo(5), field 5: "the pathname of the mount point".
#[test]
fn mount_points_follow_a_rename_above_them() {
    let tree = Tree::new();
    let top = tree.fs.root().unwrap();
    let a = tree.fs.lookup(top, b"a").unwrap();
    directory(tree.fs.as_ref(), a, b"media");
    mount_ops::new_tmpfs(tree.place(tree.root, a, b"media", b"/a/media"), b"usb".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    let media = at(b"/a/media");
    tree.fs.rename(top, b"a", top, b"z", crate::vfs::RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    // A mount made below it since then is stored under the new name.
    let (fs, node) = root_of(media);
    directory(fs.as_ref(), node.ino, b"sub");
    mount_ops::new_tmpfs(tree.place(media, node.ino, b"sub", b"/z/media/sub"), b"in".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    let inner = at(b"/z/media/sub");
    let named = |id, path: &str| (id, path.to_string());
    assert_eq!(points(), [named(tree.root, "/"), named(media, "/z/media"), named(inner, "/z/media/sub")]);
    let mounts = String::from_utf8(registry::mounts_text(0, b"/").unwrap()).unwrap();
    assert!(mounts.contains(" /z/media tmpfs "), "{mounts}");

    // The name it was mounted with is free for another mount.
    let again = directory(tree.fs.as_ref(), top, b"a");
    directory(tree.fs.as_ref(), again, b"media");
    mount_ops::new_tmpfs(tree.place(tree.root, again, b"media", b"/a/media"), b"new".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    assert_eq!(points()[3].1, "/a/media");

    mount_ops::move_mount(media, tree.at_root(b"b")).unwrap();
    assert_eq!(points()[1..3], [named(media, "/b"), named(inner, "/b/sub")]);
}

// proc_pid_mounts(5), proc_pid_mountinfo(5): any program may read them, so a
// refused allocation is the read's ENOMEM, or costs only a search that a
// remembered name would have spared. It never leaves a mount or a name out.
#[test]
fn listing_the_mounts_without_memory_is_an_error() {
    let tree = Tree::new();
    tree.tmpfs(b"a b", MountFlags { nosuid: true, nodev: true, ..RW }, b"");
    let expected = b"tmpfs / tmpfs rw 0 0\nscratch /a\\040b tmpfs rw,nosuid,nodev 0 0\n";
    assert_eq!(registry::mounts_text(0, b"/"), Ok(expected.to_vec()));
    for list in [registry::mounts_text, mount_ops::info] {
        let whole = list(0, b"/").unwrap();
        let mut errors = 0;
        for refused in 1.. {
            let (text, made) = sweep_allocation(refused, || list(0, b"/"));
            if text == Err(Errno(ENOMEM)) {
                errors += 1;
            } else {
                assert_eq!(text.as_ref(), Ok(&whole), "allocation {refused}");
            }
            if made < refused {
                assert!(text.is_ok() && errors > 3);
                break;
            }
        }
    }
}

// Defect: a mount(2) that ran out of memory for the mount's own entry stopped the kernel.
#[test]
fn a_mount_without_memory_is_an_error_and_gives_its_directory_back() {
    let tree = Tree::new();
    let mounts = points();
    for refused in 1.. {
        let place = tree.at_root(b"a");
        let source = b"proc".to_vec();
        let (made, asked) = sweep_allocation(refused, || mount_ops::new_virtual(place, "proc", RW, None, source, crate::process::pid_ns::PidNs::FIRST));
        if asked < refused {
            assert!(made.is_ok());
            assert!(refused > 2, "a state and a filesystem at least");
            break;
        }
        assert_eq!(made, Err(Errno(ENOMEM)), "allocation {refused}");
        assert_eq!(points(), mounts, "allocation {refused}");
        // rmdir(2), which a claim keeps away.
        let a = tree.fs.lookup(tree.fs.root().unwrap(), b"a").unwrap();
        assert_eq!(registry::removing(tree.root, a, || Ok(())), Ok(()), "allocation {refused}");
    }
}

#[test]
fn a_move_leaves_the_mount_hidden_below_it() {
    let tree = Tree::new();
    let a = tree.fs.lookup(tree.fs.root().unwrap(), b"a").unwrap();
    directory(tree.fs.as_ref(), a, b"x");
    mount_ops::new_tmpfs(tree.place(tree.root, a, b"x", b"/a/x"), b"hidden".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    let hidden = at(b"/a/x");
    let id = tree.tmpfs(b"a", RW, b"");
    mount_ops::move_mount(id, tree.at_root(b"b")).unwrap();
    assert_eq!(points()[1..], [(hidden, "/a/x".to_string()), (id, "/b".to_string())]);
}

/// A `ufs` mount, whose files a daemon serves.
fn daemon_mount(place: Place) -> usize {
    let Place { path, cover, parent, custody, claim: _claim, .. } = place;
    let id = registry::allocate_id().unwrap();
    let user = registry::Backend::User(id as u64);
    let mut entry = registry::MountPoint::new(id, path, "ufs", RW, user, 1, cover, parent).unwrap();
    entry.custody = custody;
    registry::register_user(entry).unwrap();
    id
}

// The daemon behind a `ufs` mount is not told the flags, so a remount that
// promised read-only would not keep it.
#[test]
fn a_ufs_mount_takes_no_flags() {
    let tree = Tree::new();
    let id = daemon_mount(tree.at_root(b"a"));
    for mount_only in [true, false] {
        assert_eq!(mount_ops::remount(id, mount_only, RO, b"", &Credentials::kernel()), Err(Errno(EINVAL)));
    }
    assert_eq!(registry::flags_on(id), Some(RW));
}

#[test]
fn mountinfo_has_the_manual_pages_fields() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a b", MountFlags { nosuid: true, ..RW }, b"size=20k,nr_inodes=8,mode=700");
    let (fs, node) = root_of(id);
    let sub = directory(fs.as_ref(), node.ino, b"sub");
    mount_ops::bind(id, fs.open(sub).unwrap(), tree.at_root(b"b"), false).unwrap();
    let bound = at(b"/b");
    mount_ops::remount(bound, true, RO, b"", &Credentials::kernel()).unwrap();
    let root = tree.root;
    let device = |id: usize| format!("{}:{}", (id + 1) >> 8, (id + 1) & 0xff);
    let dev = device(id);
    let text = String::from_utf8(mount_ops::info(0, b"/").unwrap()).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert!(lines[0].starts_with(&format!("{root} {root} {} / / rw - tmpfs tmpfs rw,size=", device(root))), "{text}");
    assert_eq!(
        lines[1..],
        [
            format!("{id} {root} {dev} / /a\\040b rw,nosuid - tmpfs scratch rw,size=20k,nr_inodes=8,mode=700"),
            format!("{bound} {root} {dev} /sub /b ro - tmpfs scratch rw,size=20k,nr_inodes=8,mode=700"),
        ]
    );
    // Seen from a process whose root is `/b`, only what is there appears.
    let inside = String::from_utf8(mount_ops::info(0, b"/b").unwrap()).unwrap();
    assert_eq!(inside, format!("{bound} {root} {dev} /sub / ro - tmpfs scratch rw,size=20k,nr_inodes=8,mode=700\n"));
}

/// A copy of the initial mount namespace, unmounted when it is dropped, as
/// `process::namespaces` does when the last holder of one goes.
struct Copy {
    space: usize,
    ids: Vec<(usize, usize)>,
}

impl Copy {
    fn new() -> Self {
        Copy::made(registry::copy_space(registry::INITIAL, &UserNs::FIRST).unwrap())
    }

    fn made((space, ids): (usize, Vec<(usize, MountPin)>)) -> Self {
        Copy { space, ids: ids.into_iter().map(|(from, copy)| (from, copy.id())).collect() }
    }

    fn of(&self, id: usize) -> usize {
        self.ids.iter().find(|(from, _)| *from == id).unwrap().1
    }

    /// The mount a pathname walk in this namespace ends on.
    fn walk(&self, path: &[u8]) -> Result<(usize, Vec<u8>), u64> {
        walk(self.space, path)
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        registry::detach_space(self.space);
        assert_eq!(unmount::end_idle(), None);
    }
}

/// MS_REC of a bind, and mount_namespaces(7), "Restrictions on mount namespaces": the
/// copy that a less privileged namespace has keeps its mounts together, with their flags.
#[test]
fn a_bind_takes_the_mounts_below_when_asked_and_never_uncovers_a_tied_one() {
    let tree = Tree::new();
    let root = tree.fs.root().unwrap();
    let id = tree.tmpfs(b"a", MountFlags { nosuid: true, ..RW }, b"");
    let (fs, node) = root_of(id);
    let sub = directory(fs.as_ref(), node.ino, b"sub");
    let deep = directory(fs.as_ref(), sub, b"deep");
    directory(fs.as_ref(), node.ino, b"beside");
    let mount = |on: usize, parent: u64, name: &[u8], path: &[u8]| {
        mount_ops::new_tmpfs(tree.place(on, parent, name, path), name.to_vec(), RW, b"", &Credentials::kernel()).unwrap();
        at(path)
    };
    let below = mount(id, sub, b"deep", b"/a/sub/deep");
    let (inner_fs, inner) = root_of(below);
    directory(inner_fs.as_ref(), inner.ino, b"in");
    mount(below, inner.ino, b"in", b"/a/sub/deep/in");
    mount(id, node.ino, b"beside", b"/a/beside");
    let points = |space| {
        let text = String::from_utf8(mount_ops::info(space, b"/").unwrap()).unwrap();
        let mut points: Vec<_> = text.lines().map(|line| line.split(' ').nth(4).unwrap().to_string()).collect();
        points.sort();
        points
    };
    let all = ["/", "/a", "/a/beside", "/a/sub/deep", "/a/sub/deep/in"];
    // A plain bind shows what the mounts below cover; with MS_REC they come too, and
    // those beside the directory do not.
    mount_ops::bind(id, fs.open(sub).unwrap(), tree.at_root(b"b"), false).unwrap();
    assert_eq!(walk(0, b"/b/deep").unwrap().0, at(b"/b"));
    mount_ops::bind(id, fs.open(sub).unwrap(), tree.at_root(b"a b"), true).unwrap();
    assert_eq!(points(0), [&all[..], &["/a\\040b", "/a\\040b/deep", "/a\\040b/deep/in"], &["/b"]].concat());
    assert_ne!(walk(0, b"/a b/deep/in").unwrap().0, at(b"/a/sub/deep/in"));
    assert_eq!(unmount(at(b"/a b"), 0), Err(Errno(EBUSY)), "a mount is on it");
    // Each is unmounted by itself, and the first ones stay.
    for path in ["/a b/deep/in", "/a b/deep", "/a b", "/b"] {
        assert_eq!(unmount(at(path.as_bytes()), 0), Ok(()), "{path}");
    }
    assert_eq!(points(0), all);
    // An unbindable mount is left out with what is on it, and is not bound itself.
    let deep_mount = at(b"/a/sub/deep");
    registry::set_propagation(deep_mount, false, Kind::Unbindable).unwrap();
    mount_ops::bind(id, fs.open(sub).unwrap(), tree.at_root(b"b"), true).unwrap();
    assert_eq!(points(0), [&all[..], &["/b"]].concat());
    unmount(at(b"/b"), 0).unwrap();
    let (_, unbindable) = root_of(deep_mount);
    assert_eq!(mount_ops::bind(deep_mount, unbindable, tree.at_root(b"b"), true), Err(Errno(EINVAL)));
    registry::set_propagation(deep_mount, false, Kind::Private).unwrap();
    // The copy of a less privileged namespace.
    let copy = Copy::made(registry::copy_space(registry::INITIAL, &lesser()).unwrap());
    let space = copy.space;
    let place = |name: &[u8]| tree.place(copy.of(tree.root), root, name, &[b"/", name].concat());
    let bind = |node: u64, to: &[u8], recursive| mount_ops::bind(copy.of(id), fs.open(node).unwrap(), place(to), recursive);
    assert_eq!(bind(sub, b"b", false), Err(Errno(EINVAL)), "it would show what is under deep");
    assert_eq!(bind(deep, b"b", false), Err(Errno(EINVAL)), "a directory that is covered itself");
    assert_eq!(points(space), all);
    let hides = copy.walk(b"/a/sub/deep").unwrap().0;
    registry::set_propagation(hides, false, Kind::Unbindable).unwrap();
    assert_eq!(bind(sub, b"b", true), Err(Errno(EINVAL)), "nor does it show that by leaving deep out");
    registry::set_propagation(hides, false, Kind::Private).unwrap();
    bind(sub, b"b", true).unwrap();
    assert_eq!(copy.walk(b"/b/deep/in").unwrap().1, b"/b/deep/in");
    let (top, tied) = (copy.walk(b"/b").unwrap().0, copy.walk(b"/b/deep").unwrap().0);
    assert_eq!((registry::is_tied(top), registry::is_tied(tied)), (false, true));
    // What it had stays: nosuid cannot be taken off, and more can be put on.
    assert_eq!(mount_ops::remount(top, true, RW, b"", &Credentials::kernel()), Err(Errno(EPERM)));
    mount_ops::remount(top, true, MountFlags { nosuid: true, ..RO }, b"", &Credentials::kernel()).unwrap();
    assert_eq!(mount_ops::move_mount(tied, place(b"a b")), Err(Errno(EINVAL)));
}

/// user_namespaces(7): who may change a filesystem is who has rights over the user namespace that
/// made it, by whatever mount they reach it. A black-box run on Linux gave each answer.
#[test]
fn the_options_of_a_filesystem_are_its_makers_to_change() {
    let tree = Tree::new();
    let host = Credentials::kernel();
    let (mut low, mut lower) = (Credentials::kernel(), Credentials::kernel());
    low.user_ns = lesser();
    lower.user_ns = UserNs::new(&low.user_ns, (Kuid::ROOT, crate::attrs::Kgid::ROOT), false, u64::MAX, 10, None).unwrap();
    let change = |id: usize, cred: &Credentials| {
        let to = |read_only, cred: &Credentials| mount_ops::change_filesystem(id, read_only, b"", cred, || Ok(()));
        let changed = to(true, cred);
        assert_eq!(registry::filesystem(id).unwrap().read_only(), Ok(changed.is_ok()));
        assert_eq!(mount_ops::remount(id, false, RO, b"size=64k", cred), changed);
        to(false, &host).unwrap();
        mount_ops::remount(id, true, RW, b"", &host).unwrap();
        changed
    };
    let refused = Err(Errno(EPERM));
    // The first namespace's, without anything that the mount itself would tell.
    let id = tree.tmpfs(b"a", RW, b"");
    assert_eq!([&host, &low, &lower].map(|cred| change(id, cred)), [Ok(()), refused, refused]);
    // One of their own, and the bind of it.
    let own = mount_ops::new_tmpfs(tree.at_root(b"b"), b"own".to_vec(), RW, b"", &low).unwrap();
    let (_, node) = root_of(own);
    let bound = mount_ops::bind(own, node, tree.at_root(b"a b"), false).unwrap();
    for id in [own, bound] {
        assert_eq!([&host, &low, &lower].map(|cred| change(id, cred)), [Ok(()), Ok(()), refused]);
    }
    // And a /proc is its PID namespace's owner's.
    let proc = tree.place(id, root_of(id).1.ino, {
        directory(root_of(id).0.as_ref(), root_of(id).1.ino, b"proc");
        b"proc"
    }, b"/a/proc");
    let proc = mount_ops::new_virtual(proc, "proc", RW, None, b"proc".to_vec(), crate::process::pid_ns::PidNs::FIRST).unwrap();
    assert_eq!(mount_ops::remount(proc, false, RO, b"", &low), refused);
    mount_ops::remount(proc, false, RO, b"", &host).unwrap();
}

/// A `/proc` that is mounted where only a read-only one is seen stays read-only too.
#[test]
fn the_flags_that_a_new_proc_keeps_stay() {
    let tree = Tree::new();
    let host = Credentials::kernel();
    let pids = crate::process::pid_ns::PidNs::FIRST;
    let id = mount_ops::new_virtual(tree.at_root(b"a"), "proc", RO, Some(RO), b"proc".to_vec(), pids).unwrap();
    assert_eq!(registry::shows_proc(registry::INITIAL), Some(true));
    for mount_only in [true, false] {
        assert_eq!(mount_ops::remount(id, mount_only, RW, b"", &host), Err(Errno(EPERM)));
    }
    mount_ops::remount(id, true, MountFlags { nosuid: true, ..RO }, b"", &host).unwrap();
}

fn walk(space: usize, path: &[u8]) -> Result<(usize, Vec<u8>), u64> {
    let mut cred = Credentials::kernel();
    cred.space = space;
    let found = resolve_from(path, true, None, &cred)?;
    match found.target {
        Target::Inode { mount, .. } => Ok((mount.0, found.whole_path()?)),
        Target::Absent { .. } => Err(ENOENT as u64),
        _ => panic!("{path:?} is on no filesystem"),
    }
}

// mount_namespaces(7): "Mounts and unmounts ... in one mount namespace are not
// visible in the others", for private mounts.
#[test]
fn a_walk_sees_the_mounts_of_its_own_namespace() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(id);
    directory(fs.as_ref(), node.ino, b"sub");
    let copy = Copy::new();
    // One filesystem, by the mount each namespace has of it.
    assert_eq!(walk(0, b"/a/sub").unwrap().0, id);
    assert_eq!(copy.walk(b"/a/sub").unwrap(), (copy.of(id), b"/a/sub".to_vec()));
    assert_eq!(copy.walk(b"/a/sub/../..").unwrap(), (copy.of(tree.root), b"/".to_vec()));
    // A mount made in the copy is not seen here, and one made here not there.
    let place = tree.place(copy.of(tree.root), tree.fs.root().unwrap(), b"b", b"/b");
    mount_ops::new_tmpfs(place, b"private".to_vec(), RW, b"", &Credentials::kernel()).unwrap();
    tree.tmpfs(b"a b", RW, b"");
    let (inside, outside) = (copy.walk(b"/b").unwrap().0, walk(0, b"/a b").unwrap().0);
    assert_eq!(registry::space_of(inside), Some(copy.space));
    assert_eq!(walk(0, b"/b").unwrap().0, tree.root);
    assert_eq!(copy.walk(b"/a b").unwrap().0, copy.of(tree.root));
    assert_eq!(registry::space_of(outside), Some(registry::INITIAL));
    // Each has its own list, and flags of its own.
    let list = |space| String::from_utf8(mount_ops::info(space, b"/").unwrap()).unwrap();
    assert!(list(copy.space).contains(" - tmpfs private ") && !list(0).contains("private"));
    assert_eq!(list(copy.space).lines().count(), 3);
    mount_ops::remount(copy.of(id), true, RO, b"", &Credentials::kernel()).unwrap();
    assert_eq!((registry::may_write(copy.of(id)), registry::may_write(id)), (Err(Errno(EROFS)), Ok(())));
    // The filesystem lasts while one namespace shows it.
    assert_eq!(unmount(id, 0), Ok(()));
    assert_eq!(walk(0, b"/a/sub"), Err(ENOENT as u64));
    assert_eq!(copy.walk(b"/a/sub").unwrap().0, copy.of(id));
    let of_copy = copy.of(id);
    drop((fs, node));
    let filesystem = Arc::downgrade(&registry::filesystem(of_copy).unwrap());
    // A file that is still open in a namespace that has ended keeps its mount, and that the filesystem.
    let open = registry::hold(of_copy, false).unwrap();
    drop(copy);
    assert!(registry::filesystem(of_copy).is_ok());
    drop(open);
    assert_eq!(unmount::end_idle(), None);
    assert!(registry::filesystem(of_copy).is_err() && filesystem.upgrade().is_none());
}

// pivot_root(2), and proc_pid_cwd(5): a directory of another mount namespace
// is reached by its magic link alone, and `..` from it stays in that namespace.
#[test]
fn a_walk_can_enter_another_namespace_by_a_magic_link() {
    use crate::namei_support::procfs::HELD_DIR;
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(id);
    for name in [&b"old"[..], b"proc"] {
        directory(fs.as_ref(), node.ino, name);
    }
    directory(tree.fs.as_ref(), tree.fs.root().unwrap(), b"proc");
    let proc = registry::mount("/proc", "proc");
    let copy = Copy::new();
    let new = copy.of(id);
    let put_old = tree.place(new, node.ino, b"old", b"/a/old");
    mount_ops::pivot(new, put_old).unwrap();
    assert_eq!(copy.walk(b"/").unwrap().0, new);
    assert_eq!(copy.walk(b"/old/b").unwrap(), (copy.of(tree.root), b"/old/b".to_vec()));
    assert_eq!(walk(0, b"/").unwrap().0, tree.root);
    let points: Vec<_> = String::from_utf8(mount_ops::info(copy.space, b"/").unwrap()).unwrap()
        .lines().map(|line| line.split(' ').nth(4).unwrap().to_string()).collect();
    assert_eq!(points, ["/old", "/", "/old/proc"]);

    *HELD_DIR.lock().unwrap() = Some((new, copy.space));
    let entered = [walk(0, b"/proc/1/cwd/old"), walk(0, b"/proc/1/cwd/../old/a")];
    let above = walk(0, b"/proc/1/cwd/../../b");
    *HELD_DIR.lock().unwrap() = None;
    let [old, a] = entered.map(|found| found.unwrap().0);
    assert_eq!((old, a), (copy.of(tree.root), copy.of(tree.root)));
    assert_eq!(above, Err(ENOENT as u64), "`..` at its root stays there, and it has no /b");
    drop(copy);
    registry::unmount(proc, true).unwrap();
}

/// The calling thread as a process, with a working and a root directory of its
/// own, until this is dropped.
struct Caller;

impl Caller {
    fn new() -> Self {
        crate::process::DIRS.with(|dirs| *dirs.borrow_mut() = Some(SharedWorkingDir::default()));
        Caller
    }

    fn walk(&self, path: &[u8]) -> Result<native_namei::Resolved<Vec<u8>>, u64> {
        resolve_from(path, true, None, &Credentials::current(false)?)
    }

    fn chroot(&self, path: &[u8]) {
        native_namei::set_root(HeldDir::new(native_namei::working_dir(&self.walk(path).unwrap()).unwrap()).unwrap()).unwrap();
    }

    /// chdir(2), and the pathname getcwd(2) then gives.
    fn chdir(&self, path: &[u8]) -> Result<Vec<u8>, u64> {
        self.enter(native_namei::working_dir(&self.walk(path)?)?)
    }

    /// chdir(2) to what it has looked up.
    fn enter(&self, dir: WorkingDir) -> Result<Vec<u8>, u64> {
        let dir = HeldDir::new(dir)?;
        crate::process::DIRS.with(|dirs| dirs.borrow().as_ref().unwrap().replace(dir));
        native_namei::working_dir_path_bytes(&native_namei::current_working_dir())
    }
}

impl Drop for Caller {
    fn drop(&mut self) {
        crate::process::DIRS.with(|dirs| dirs.borrow_mut().take());
    }
}

/// `/proc`, and procfs mounted on `/a/proc` as well, where `/a` is a tmpfs.
/// The ids of the three.
fn two_procs(tree: &Tree) -> (usize, usize, usize) {
    directory(tree.fs.as_ref(), tree.fs.root().unwrap(), b"proc");
    let proc = registry::mount("/proc", "proc");
    let a = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(a);
    directory(fs.as_ref(), node.ino, b"proc");
    let place = tree.place(a, node.ino, b"proc", b"/a/proc");
    mount_ops::new_virtual(place, "proc", RW, None, b"proc".to_vec(), crate::process::pid_ns::PidNs::FIRST).unwrap();
    let inner = registry::list_mounts().into_iter().map(|(id, ..)| id).max().unwrap();
    (proc, a, inner)
}

/// rmdir(2) of `path`.
fn rmdir(caller: &Caller, path: &[u8]) {
    let at = path.iter().rposition(|&byte| byte == b'/').unwrap();
    let (parent, name) = (caller.walk(if at == 0 { b"/" } else { &path[..at] }).unwrap(), &path[at + 1..]);
    let parent = parent.handle().unwrap().clone();
    let expected = parent.filesystem.lookup(parent.ino, name).unwrap();
    let attrs = parent.filesystem.getattr(parent.ino).unwrap().attrs;
    parent.filesystem.remove(parent.ino, name, Remove { directory: true, expected, owner: Kuid::ROOT, parent: attrs }).unwrap();
}

// A removed working directory, as a black-box run on Linux shows it: `.` and
// `..` still lead from it, it has no other entry and no pathname, and
// /proc/self/cwd shows the last one. #4608.
#[test]
fn a_removed_working_directory_still_has_its_dots() {
    dots_of_a_removed_directory(Tree::new());
    dots_of_a_removed_directory(Tree::on("breenfs", |root| held_rmdir::mount(&held_rmdir::journalled(), root)));
}

fn dots_of_a_removed_directory(tree: Tree) {
    let root = tree.fs.root().unwrap();
    let a = tree.fs.lookup(root, b"a").unwrap();
    let d = directory(tree.fs.as_ref(), a, b"d");
    let caller = Caller::new();
    assert_eq!(caller.chdir(b"/a/d").unwrap(), b"/a/d");
    rmdir(&caller, b"/a/d");
    let found = |path: &[u8]| match caller.walk(path).map(|found| found.target) {
        Ok(Target::Inode { ino, .. }) => Ok(ino),
        Ok(_) => Err(0),
        Err(errno) => Err(errno),
    };
    let here = || native_namei::current_working_dir();
    for path in [&b"."[..], b"./.", b"./"] {
        assert_eq!(found(path), Ok(d), "{path:?}");
    }
    // An open of a directory has a look at the attributes of its own.
    assert_eq!(tree.fs.getattr_for_directory_open(d).map(|attrs| attrs.nlink), Ok(0));
    for path in [&b".."[..], b"../", b"./..", b"../../a"] {
        assert_eq!(found(path), Ok(a), "{path:?}");
    }
    assert_eq!(found(b"../.."), Ok(root));
    for path in [&b"x"[..], b"x/y", b"./x"] {
        assert_eq!(found(path), Err(ENOENT as u64), "{path:?}");
    }
    assert_eq!(native_namei::working_dir_path_bytes(&here()), Err(ENOENT as u64));
    assert_eq!(native_namei::shown_dir(&here()).unwrap(), b"/a/d (deleted)");
    assert!(native_namei::may_search(&HeldDir::new(here()).unwrap(), &Credentials::kernel()).is_ok());
    assert_eq!(caller.chdir(b"."), Err(ENOENT as u64), "getcwd(3) after a chdir(2) that did its work");
    // The name is free, and its next directory is another one.
    let next = directory(tree.fs.as_ref(), a, b"d");
    assert_eq!((found(b"../d"), found(b".")), (Ok(next), Ok(d)));
    assert_eq!(caller.chdir(b"..").unwrap(), b"/a");
    // It keeps its parent when that one goes too, held by nobody else.
    caller.chdir(b"/a/d").unwrap();
    rmdir(&caller, b"/a/d");
    rmdir(&caller, b"/a");
    for (path, ino) in [(&b"."[..], next), (b"..", a), (b"../..", root), (b"../../b", tree.fs.lookup(root, b"b").unwrap())] {
        assert_eq!(found(path), Ok(ino), "{path:?}");
    }
    for path in [&b"x"[..], b"../d", b"../x"] {
        assert_eq!(found(path), Err(ENOENT as u64), "{path:?}");
    }
    assert_eq!(caller.chdir(b"..").map(drop), Err(ENOENT as u64), "getcwd(3) after a chdir(2) that did its work");
    assert_eq!((found(b"."), found(b"..")), (Ok(a), Ok(root)));
    // rename(2) removes the empty directory that another one replaces.
    let [p, q, r] = [&b"p"[..], b"q", b"r"].map(|name| directory(tree.fs.as_ref(), root, name));
    let d = directory(tree.fs.as_ref(), p, b"d");
    let replace = |from: &[u8]| {
        let _top = caller.walk(b"/").unwrap();
        tree.fs.rename(root, from, root, b"p", crate::vfs::RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    };
    caller.chdir(b"/p/d").unwrap();
    rmdir(&caller, b"/p/d");
    replace(b"q");
    for (path, ino) in [(&b"."[..], d), (b"..", p), (b"../..", root), (b"../../p", q)] {
        assert_eq!(found(path), Ok(ino), "{path:?}");
    }
    assert_eq!(found(b"../d"), Err(ENOENT as u64));
    // tmpfs refuses it for a directory that someone holds, unlike Linux.
    if tree.fs.kind() == Ok("breenfs") {
        caller.chdir(b"/p").unwrap();
        replace(b"r");
        assert_eq!((found(b"."), found(b".."), found(b"../p")), (Ok(q), Ok(root), Ok(r)));
        assert_eq!(tree.fs.getattr(q).unwrap().nlink, 0);
    }
}

// mount(2): ENOENT for a target that is not there, also in /proc, and EBUSY for
// one that has a filesystem mounted on it, where the new one is a disk's. #4516.
#[test]
fn a_mount_target_that_is_not_there_is_no_entry() {
    let tree = Tree::new();
    two_procs(&tree);
    let caller = Caller::new();
    let claim = |path: &[u8]| mount_ops::claim_cover(&caller.walk(path).unwrap()).map(drop);
    for path in [&b"/nosuch"[..], b"/a/nosuch", b"/proc/nosuch", b"/a/proc/1/nosuch"] {
        assert_eq!(claim(path), Err(ENOENT as u64), "{path:?}");
    }
    assert_eq!(claim(b"/a"), Err(EBUSY as u64));
    // A daemon's filesystem, whose fixture has no names.
    daemon_mount(tree.at_root(b"b"));
    for (path, absent) in [(&b"/b/nosuch"[..], true), (b"/proc/nosuch", true), (b"/nosuch", true), (b"/b", false), (b"/a", false)] {
        assert_eq!(caller.walk(path).unwrap().is_absent(), absent, "{path:?}");
    }
    assert_eq!(claim(b"/b/nosuch"), Err(ENOENT as u64));
}

// getcwd(3) and `..` in procfs mounted elsewhere than on /proc.
#[test]
fn a_directory_of_a_virtual_filesystem_is_where_it_is_mounted() {
    let tree = Tree::new();
    let (_, a, inner) = two_procs(&tree);
    let caller = Caller::new();
    assert_eq!(caller.chdir(b"/a/proc").unwrap(), b"/a/proc");
    assert_eq!(caller.walk(b".").unwrap().entered, Some(inner));
    // Its entries are looked up by their names from /proc.
    assert_eq!(caller.walk(b"1/status").unwrap().virtual_path(), Some("/proc/1/status"));
    assert!(matches!(caller.walk(b"..").unwrap().target, Target::Inode { mount, .. } if mount.0 == a));
    assert_eq!(caller.chdir(b"1").unwrap(), b"/a/proc/1");
    assert_eq!(caller.chdir(b"../..").unwrap(), b"/a");
    assert_eq!(caller.chdir(b"/proc/1").unwrap(), b"/proc/1");
    assert_eq!(caller.chdir(b"../..").unwrap(), b"/");
    // Without its mount it has entries, and nothing above it.
    caller.chdir(b"/a/proc/1").unwrap();
    registry::unmount(inner, true).unwrap();
    assert_eq!(caller.walk(b"status").unwrap().virtual_path(), Some("/proc/1/status"));
    assert_eq!(caller.walk(b"../..").map(|found| found.name), Err(ENOENT as u64));
}

// `mount --bind /dev/pts DIR`. /dev/pts is a directory of devfs, and a filesystem of its own
// where it is bound.
#[test]
fn devpts_is_bound_from_its_directory() {
    let tree = Tree::new();
    let (_, a, _) = two_procs(&tree);
    let (fs, node) = root_of(a);
    let nosuid = MountFlags { nosuid: true, ..RW };
    for name in [&b"dev"[..], b"pts"] {
        directory(fs.as_ref(), node.ino, name);
    }
    let first = crate::process::pid_ns::PidNs::FIRST;
    let place = tree.place(a, node.ino, b"dev", b"/a/dev");
    mount_ops::new_virtual(place, "devfs", nosuid, None, b"dev".to_vec(), first).unwrap();
    let caller = Caller::new();
    let source = caller.walk(b"/a/dev/pts").unwrap();
    assert_eq!((source.virtual_path(), source.entered), (Some("/dev/pts"), None));
    mount_ops::bind_devpts(source.virtual_mount.unwrap(), tree.place(a, node.ino, b"pts", b"/a/pts")).unwrap();
    let bound = caller.walk(b"/a/pts").unwrap();
    assert_eq!(bound.virtual_path(), Some("/dev/pts"));
    let id = bound.entered.unwrap();
    assert_eq!((registry::virtual_top(id), registry::flags_on(id)), (Some("/dev/pts"), Some(nosuid)));
    // A terminal there is looked up by the name that devpts has for it, and `..` leads up.
    assert_eq!(caller.chdir(b"/a/pts").unwrap(), b"/a/pts");
    assert_eq!(caller.walk(b"0").unwrap().virtual_path(), Some("/dev/pts/0"));
    assert_eq!(caller.chdir(b"..").unwrap(), b"/a");
    // The directory of devfs is still that, below its own mount.
    assert_eq!(caller.chdir(b"/a/dev/pts").unwrap(), b"/a/dev/pts");
    assert_eq!(caller.chdir(b"..").unwrap(), b"/a/dev");
}

// chroot(2): "/" and ".." do not lead out of the new root, from a directory or
// by a link of a virtual filesystem mounted there.
#[test]
fn a_virtual_filesystem_does_not_lead_out_of_a_chroot() {
    let tree = Tree::new();
    let (proc, a, inner) = two_procs(&tree);
    let (fs, node) = root_of(a);
    directory(fs.as_ref(), node.ino, b"dev");
    let place = tree.place(a, node.ino, b"dev", b"/a/dev");
    mount_ops::new_virtual(place, "devfs", RW, None, b"dev".to_vec(), crate::process::pid_ns::PidNs::FIRST).unwrap();
    let caller = Caller::new();
    caller.chroot(b"/a");
    let at_root = |path: &[u8]| {
        let found = caller.walk(path).unwrap();
        assert!(matches!(found.target, Target::Inode { mount, ino, .. } if (mount.0, ino) == (a, node.ino)), "{path:?}");
    };
    assert_eq!(caller.chdir(b"/proc").unwrap(), b"/proc");
    at_root(b"..");
    at_root(b"../../..");
    assert_eq!(caller.chdir(b"/proc/1").unwrap(), b"/proc/1");
    at_root(b"../../..");
    // As fchdir(2) and openat(2) have it, from a descriptor.
    let held = |mount| Some(WorkingDir::Virtual { mount, path: "/proc".into() });
    let from = |mount, path: &[u8]| resolve_from(path, true, held(mount), &Credentials::current(false)?);
    let above = from(Some(inner), b"../..").unwrap();
    assert!(matches!(above.target, Target::Inode { mount, .. } if mount.0 == a));
    assert!(from(None, b"../..").is_err());
    // One from before the chroot is outside it, and named by nothing there.
    assert_eq!(native_namei::working_dir_path_bytes(&held(Some(proc)).unwrap()), Err(ENOENT as u64));
    // /dev/fd is /proc/self/fd, from the caller's root.
    at_root(b"/dev/fd/../../..");
}

// proc_pid_root(5) after a chroot(2) that some other process made, and by a
// caller whose own root is changed.
#[test]
fn only_a_chrooted_caller_is_kept_from_another_namespace() {
    use crate::namei_support::procfs::HELD_DIR;
    let tree = Tree::new();
    two_procs(&tree);
    let copy = Copy::new();
    let caller = Caller::new();
    caller.chroot(b"/a");
    caller.chroot(b"/");
    // The caller's root is `/a` still, and every later walk looks roots up.
    *HELD_DIR.lock().unwrap() = Some((copy.of(tree.root), copy.space));
    let jailed = caller.walk(b"/proc/1/cwd").map(|found| found.name);
    crate::process::DIRS.with(|dirs| *dirs.borrow_mut() = Some(SharedWorkingDir::default()));
    let free = caller.walk(b"/proc/1/cwd/a");
    *HELD_DIR.lock().unwrap() = None;
    assert_eq!(jailed, Err(ENOENT as u64));
    assert_eq!(free.unwrap().mount(), Some(Mount(copy.of(at(b"/a")))));
}

// mount_namespaces(7), and execve(2)'s nosuid: a program of another
// namespace's mount confers no identity.
#[test]
fn an_exec_through_another_namespace_is_nosuid() {
    let tree = Tree::new();
    let copy = Copy::new();
    let found = |space| {
        let mut cred = Credentials::kernel();
        cred.space = space;
        resolve_from(b"/a", true, None, &cred).unwrap()
    };
    let (here, there) = (found(0), found(copy.space));
    assert_eq!(here.exec_flags(0), Some(RW));
    assert_eq!(there.exec_flags(copy.space), Some(RW));
    let nosuid = MountFlags { nosuid: true, ..RW };
    assert_eq!((here.exec_flags(copy.space), there.exec_flags(0)), (Some(nosuid), Some(nosuid)));
    assert_eq!(here.mount(), Some(Mount(tree.root)));
}

// mount_namespaces(7): a copy is a mount like any other once the one it was
// made from has gone.
#[test]
fn a_copy_is_bound_and_described_after_the_original_goes() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(id);
    let sub = directory(fs.as_ref(), node.ino, b"sub");
    let copy = Copy::new();
    unmount(id, 0).unwrap();
    assert!(registry::filesystem(id).is_err());
    let place = tree.place(copy.of(tree.root), tree.fs.root().unwrap(), b"b", b"/b");
    mount_ops::bind(copy.of(id), fs.open(sub).unwrap(), place, false).unwrap();
    let bound = copy.walk(b"/b").unwrap().0;
    // fstatfs(2) of a file there asks for the mount its filesystem was made as,
    // and statfs(2) of its pathname for the copy or the bind.
    let made_as = registry::fsid(id);
    assert!(made_as.is_some());
    assert_eq!([registry::fsid(copy.of(id)), registry::fsid(bound)], [made_as; 2]);
    assert_ne!(registry::fsid(copy.of(tree.root)), made_as);
    drop(copy);
    assert_eq!(registry::fsid(id), None);
}

// umount2(2), MNT_FORCE: only a daemon's filesystem ends with files open on it, at once.
#[test]
fn force_ends_a_daemons_filesystem_alone() {
    let tree = Tree::new();
    let id = daemon_mount(tree.at_root(b"a"));
    let kept = tree.tmpfs(b"b", RW, b"");
    let open = [id, kept].map(|id| registry::hold(id, false).unwrap());
    for id in [id, kept] {
        assert_eq!(unmount(id, 0), Err(Errno(EBUSY)));
    }
    assert_eq!(unmount(kept, unmount::MNT_FORCE), Err(Errno(EBUSY)));
    assert_eq!(unmount(id, unmount::MNT_FORCE), Ok(()));
    assert_eq!(unmount::kernel::SERVED_NO_MORE.with_borrow(|ended| ended.clone()), [id as u64]);
    assert_eq!((registry::bridge(id as u64), walk(0, b"/a").unwrap().0), (None, tree.root));
    drop(open);
}

// openat(2) and fchdir(2) by a descriptor of a daemon's directory that was
// opened in a mount namespace that has ended since.
#[test]
fn a_daemons_directory_is_reached_after_the_namespace_it_was_opened_in() {
    let tree = Tree::new();
    let id = daemon_mount(tree.at_root(b"a"));
    let (first, second) = (Copy::new(), Copy::new());
    let opened = first.of(id);
    let descriptor = registry::hold(opened, false).unwrap();
    drop(first);
    assert_eq!(registry::bridge(opened as u64), Some(id as u64));
    // What is below it is found, and `..` stays in it, since nothing is above.
    for (node, path, found) in [(1, &b"child"[..], 2), (1, b".", 1), (1, b"../child", 2), (2, b"../..", 1)] {
        let start = WorkingDir::User { mount: opened as u64, node, handle: Arc::new(Served) };
        let target = resolve_from(path, true, Some(start), &Credentials::kernel()).unwrap().target;
        assert!(matches!(target, Target::User { mount, node, .. } if (mount, node) == (opened as u64, found)), "{target:?}");
    }
    // The daemon serves until the last mount of its filesystem has gone, whichever that is.
    let served_no_more = || unmount::kernel::SERVED_NO_MORE.with_borrow(|ended| ended.clone());
    unmount(id, 0).unwrap();
    drop(second);
    assert_eq!((registry::bridge(opened as u64), served_no_more()), (Some(id as u64), vec![]));
    drop(descriptor);
    assert_eq!(unmount::end_idle(), None);
    assert_eq!((registry::bridge(opened as u64), served_no_more()), (None, vec![id as u64]));
}

/// An open directory that a daemon serves.
#[derive(Debug)]
struct Served;

impl crate::ipc::object::IpcFile for Served {}

/// A namespace file, by its number.
struct File(u64, Option<usize>);

impl registry::Pinned for File {
    fn label(&self) -> Result<Vec<u8>, u64> {
        Ok(format!("mnt:[{}]", self.0).into_bytes())
    }
    fn space(&self) -> Option<usize> {
        self.1
    }
    fn as_any(&self) -> &dyn core::any::Any {
        &self.0
    }
}

// namespaces(7): a bind of a namespace file keeps the namespace. The mount is
// on a file, and is found and named there.
#[test]
fn a_namespace_file_is_bound_onto_a_file() {
    let tree = Tree::new();
    let top = tree.fs.root().unwrap();
    tree.fs.create(top, b"pin", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let copy = Copy::new();
    let pin = |space| {
        let object: Arc<dyn registry::Pinned> = Arc::new(File(4_026_532_001, space));
        (mount_ops::bind_object(object.clone(), 4, tree.at_root(b"pin")), object)
    };
    // A namespace cannot hold itself: only one made later is bound here.
    assert_eq!(pin(Some(registry::INITIAL)).0, Err(Errno(EINVAL)));
    let (bound, object) = pin(Some(copy.space));
    bound.unwrap();
    let id = at(b"/pin");
    assert_eq!(Arc::strong_count(&object), 2);
    let list = |space| String::from_utf8(mount_ops::info(space, b"/").unwrap()).unwrap();
    let line = format!("{id} {} 0:4 mnt:[4026532001] /pin rw - nsfs nsfs rw\n", tree.root);
    assert!(list(0).ends_with(&line), "{}", list(0));
    let cred = Credentials::kernel();
    let found = resolve_from(b"/pin", true, None, &cred).unwrap();
    assert_eq!(found.entered, Some(id));
    assert_eq!(found.held.unwrap().0, 4_026_532_001);
    // A copy made now leaves it out: it could come to hold itself.
    let later = Copy::new();
    assert!(!list(later.space).contains("nsfs"));
    drop(later);
    registry::unmount(id, false).unwrap();
    assert_eq!(Arc::strong_count(&object), 1);
    assert_eq!(resolve_from(b"/pin", true, None, &cred).unwrap().entered, None);
}
