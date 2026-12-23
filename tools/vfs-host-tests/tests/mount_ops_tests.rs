//! mount(2)'s operations and mountinfo's lines, through the kernel's registry
//! with a memory filesystem at `/`.
use crate::{
    attrs::{InodeAttrs, MountFlags},
    errno::Errno,
    mount_ops::{self, Place},
    statfs_support::{mount as registry, TEST_MOUNTS},
    syscall_errno::*,
    tmpfs::Tmpfs,
    vfs::{mount_request::TmpfsOptions, FileSystem, NewNode, Remove, VNode},
};
use std::sync::{Arc, MutexGuard};

const RW: MountFlags = MountFlags { read_only: false, nosuid: false, nodev: false, noexec: false };
const RO: MountFlags = MountFlags { read_only: true, ..RW };

/// `/` with the directories a, b, and `a b`, and whatever the test mounts on it.
struct Tree {
    root: usize,
    fs: Arc<dyn FileSystem>,
    _registry: MutexGuard<'static, ()>,
}

impl Tree {
    fn new() -> Self {
        let registry_lock = TEST_MOUNTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = registry::allocate_id().unwrap();
        let fs: Arc<dyn FileSystem> = Tmpfs::new(root, TmpfsOptions::default(), false).unwrap();
        let ino = fs.root().unwrap();
        let entry = registry::MountPoint::new(
            root, b"/".to_vec(), "tmpfs", RW, registry::Backend::Fs(fs.clone()), ino, None, None,
        );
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
        Ok(Place { path: path.to_vec(), cover: (on, node.ino), parent: (on, parent), custody: node, claim })
    }

    fn at_root(&self, name: &[u8]) -> Place {
        let path = [b"/", name].concat();
        self.place(self.root, self.fs.root().unwrap(), name, &path)
    }

    fn tmpfs(&self, name: &[u8], flags: MountFlags, data: &[u8]) -> usize {
        mount_ops::new_tmpfs(self.at_root(name), b"scratch".to_vec(), flags, data).unwrap();
        at(&[b"/", name].concat())
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let mut ids: Vec<_> = registry::list_mounts().into_iter().map(|(id, ..)| id).collect();
        // Children first; a bind's source cannot go before the bind.
        while !ids.is_empty() {
            let before = ids.len();
            ids.retain(|id| registry::unmount(*id, true).is_err());
            assert_ne!(ids.len(), before, "mounts left over");
        }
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
    (fs, node)
}

#[test]
fn each_mount_carries_its_own_flags() {
    let tree = Tree::new();
    let first = tree.tmpfs(b"a", MountFlags { nodev: true, noexec: true, ..RW }, b"size=64k");
    assert_eq!(registry::may_write(first), Ok(()));
    let (_, node) = root_of(first);
    mount_ops::bind(first, node, tree.at_root(b"b")).unwrap();
    let bound = at(b"/b");
    // mount(2): a bind has its source's flags, whatever the call passed.
    assert_eq!(registry::flags_on(bound), Some(MountFlags { nodev: true, noexec: true, ..RW }));
    // MS_REMOUNT | MS_BIND makes this mount alone read-only; data is ignored.
    mount_ops::remount(bound, true, RO, b"nonsense").unwrap();
    assert_eq!(registry::may_write(bound), Err(Errno(EROFS)));
    assert_eq!(registry::may_write(first), Ok(()));
    // MS_REMOUNT alone makes the filesystem read-only, so its bind is too.
    mount_ops::remount(first, false, RO, b"").unwrap();
    assert_eq!(registry::filesystem(bound).unwrap().read_only(), Ok(true));
    mount_ops::remount(first, false, RW, b"size=128k").unwrap();
    assert_eq!(registry::filesystem(first).unwrap().statfs().unwrap().blocks, 32);
    assert_eq!(registry::may_write(first), Ok(()));
    assert_eq!(registry::may_write(bound), Err(Errno(EROFS)));
}

#[test]
fn a_read_only_remount_is_refused_while_a_file_is_open_for_writing() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let (_, node) = root_of(id);
    mount_ops::bind(id, node, tree.at_root(b"b")).unwrap();
    let writer = registry::hold(at(b"/b"), true).unwrap();
    // The filesystem is written through its other mount.
    assert_eq!(mount_ops::remount(id, false, RO, b""), Err(Errno(EBUSY)));
    assert_eq!(registry::filesystem(id).unwrap().read_only(), Ok(false));
    assert_eq!(mount_ops::remount(at(b"/b"), true, RO, b""), Err(Errno(EBUSY)));
    // This mount has no writer of its own.
    mount_ops::remount(id, true, RO, b"").unwrap();
    mount_ops::remount(id, true, RW, b"").unwrap();
    drop(writer);
    mount_ops::remount(id, false, RO, b"").unwrap();
    // A refused option leaves the mount read-only.
    assert_eq!(mount_ops::remount(id, false, RW, b"huge=always"), Err(Errno(EINVAL)));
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
    mount_ops::bind(id, inner, tree.at_root(b"b")).unwrap();
    let bound = at(b"/b");
    assert_eq!(registry::root_inode(bound), Some(sub));
    assert!(Arc::ptr_eq(&registry::filesystem(bound).unwrap(), &fs));
    let file = fs.create(node.ino, b"file", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let file = fs.open(file).unwrap();
    assert_eq!(mount_ops::bind(id, file, tree.at_root(b"a b")), Err(Errno(ENOTDIR)));
    // The source stays while something shows it; the bind goes alone.
    assert_eq!(mount_ops::unmount(id, node.ino, false), Some(Err(Errno(EBUSY))));
    assert_eq!(mount_ops::unmount(bound, node.ino, false), None, "not its root");
    let open = registry::hold(bound, false).unwrap();
    assert_eq!(mount_ops::unmount(bound, sub, false), Some(Err(Errno(EBUSY))));
    drop(open);
    assert_eq!(mount_ops::unmount(bound, sub, false), Some(Ok(())));
    assert_eq!(mount_ops::unmount(id, node.ino, false), Some(Ok(())));
    assert_eq!(mount_ops::unmount(tree.root, tree.fs.root().unwrap(), false), None, "the root stays");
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
    mount_ops::bind(id, node, tree.at_root(b"b")).unwrap();
    let alias = at(b"/b");
    mount_ops::new_tmpfs(tree.place(id, fs.root().unwrap(), b"sub", b"/a/sub"), b"t".to_vec(), RW, b"").unwrap();
    mount_ops::bind(id, fs.open(shown).unwrap(), tree.at_root(b"a b")).unwrap();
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
    mount_ops::bind(id, node.clone(), tree.at_root(b"b")).unwrap();
    let alias = at(b"/b");
    for name in [&b"covered"[..], b"shown"] {
        let ino = directory(fs.as_ref(), node.ino, name);
        let held = fs.open(ino).unwrap();
        let mounts = registry::list_mounts().len();
        let mount = || match name {
            b"covered" => {
                let place = tree.try_place(id, node.ino, held.clone(), b"/a/covered")?;
                mount_ops::new_tmpfs(place, b"t".to_vec(), RW, b"")
            }
            _ => mount_ops::bind(id, held.clone(), tree.at_root(b"a b")),
        };
        let which = Remove {
            directory: true, expected: ino, owner: 0, parent: fs.getattr(node.ino).unwrap().attrs,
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
    mount_ops::new_tmpfs(below, b"inner".to_vec(), RW, b"").unwrap();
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
    let text = String::from_utf8(mount_ops::info(b"/").unwrap()).unwrap();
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
    mount_ops::new_tmpfs(tree.place(tree.root, a, b"media", b"/a/media"), b"usb".to_vec(), RW, b"").unwrap();
    let media = at(b"/a/media");
    tree.fs.rename(top, b"a", top, b"z", crate::vfs::RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    // A mount made below it since then is stored under the new name.
    let (fs, node) = root_of(media);
    directory(fs.as_ref(), node.ino, b"sub");
    mount_ops::new_tmpfs(tree.place(media, node.ino, b"sub", b"/z/media/sub"), b"in".to_vec(), RW, b"").unwrap();
    let inner = at(b"/z/media/sub");
    let named = |id, path: &str| (id, path.to_string());
    assert_eq!(points(), [named(tree.root, "/"), named(media, "/z/media"), named(inner, "/z/media/sub")]);
    let mounts = String::from_utf8(registry::mounts_text()).unwrap();
    assert!(mounts.contains(" /z/media tmpfs "), "{mounts}");

    // The name it was mounted with is free for another mount.
    let again = directory(tree.fs.as_ref(), top, b"a");
    directory(tree.fs.as_ref(), again, b"media");
    mount_ops::new_tmpfs(tree.place(tree.root, again, b"media", b"/a/media"), b"new".to_vec(), RW, b"").unwrap();
    assert_eq!(points()[3].1, "/a/media");

    mount_ops::move_mount(media, tree.at_root(b"b")).unwrap();
    assert_eq!(points()[1..3], [named(media, "/b"), named(inner, "/b/sub")]);
}

#[test]
fn a_move_leaves_the_mount_hidden_below_it() {
    let tree = Tree::new();
    let a = tree.fs.lookup(tree.fs.root().unwrap(), b"a").unwrap();
    directory(tree.fs.as_ref(), a, b"x");
    mount_ops::new_tmpfs(tree.place(tree.root, a, b"x", b"/a/x"), b"hidden".to_vec(), RW, b"").unwrap();
    let hidden = at(b"/a/x");
    let id = tree.tmpfs(b"a", RW, b"");
    mount_ops::move_mount(id, tree.at_root(b"b")).unwrap();
    assert_eq!(points()[1..], [(hidden, "/a/x".to_string()), (id, "/b".to_string())]);
}

// The daemon behind a `ufs` mount is not told the flags, so a remount that
// promised read-only would not keep it.
#[test]
fn a_ufs_mount_takes_no_flags() {
    let tree = Tree::new();
    let Place { path, cover, parent, custody, claim: _claim } = tree.at_root(b"a");
    let id = registry::allocate_id().unwrap();
    let user = registry::Backend::User(id as u64);
    let mut entry = registry::MountPoint::new(id, path, "ufs", RW, user, 1, Some(cover), Some(parent));
    entry.custody = Some(custody);
    registry::register_user(entry).unwrap();
    for mount_only in [true, false] {
        assert_eq!(mount_ops::remount(id, mount_only, RO, b""), Err(Errno(EINVAL)));
    }
    assert_eq!(registry::flags_on(id), Some(RW));
}

#[test]
fn mountinfo_has_the_manual_pages_fields() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a b", MountFlags { nosuid: true, ..RW }, b"size=20k,nr_inodes=8,mode=700");
    let (fs, node) = root_of(id);
    let sub = directory(fs.as_ref(), node.ino, b"sub");
    mount_ops::bind(id, fs.open(sub).unwrap(), tree.at_root(b"b")).unwrap();
    let bound = at(b"/b");
    mount_ops::remount(bound, true, RO, b"").unwrap();
    let root = tree.root;
    let device = |id: usize| format!("{}:{}", (id + 1) >> 8, (id + 1) & 0xff);
    let dev = device(id);
    let text = String::from_utf8(mount_ops::info(b"/").unwrap()).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert!(lines[0].starts_with(&format!("{root} {root} {} / / rw - tmpfs none rw,size=", device(root))), "{text}");
    assert_eq!(
        lines[1..],
        [
            format!("{id} {root} {dev} / /a\\040b rw,nosuid - tmpfs scratch rw,size=20k,nr_inodes=8,mode=700"),
            format!("{bound} {root} {dev} /sub /b ro - tmpfs scratch rw,size=20k,nr_inodes=8,mode=700"),
        ]
    );
    // Seen from a process whose root is `/b`, only what is there appears.
    let inside = String::from_utf8(mount_ops::info(b"/b").unwrap()).unwrap();
    assert_eq!(inside, format!("{bound} {root} {dev} /sub / ro - tmpfs scratch rw,size=20k,nr_inodes=8,mode=700\n"));
}
