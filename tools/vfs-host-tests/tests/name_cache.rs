//! Deterministic checks over the production namei walk and a writable BreenFS.
use crate::{
    attrs::{InodeAttrs, MountFlags},
    block::cache::BufferCache,
    breenfs::vfs::BreenFs,
    errno::Errno,
    fs::native_namei::{resolve_from, resolve_rename_from, Resolved, Target},
    model::image,
    permissions::Credentials,
    read_conformance::{Disk, NoWait},
    statfs_support::{mount, TEST_MOUNTS},
    syscall_errno::{EACCES, EBUSY, ENOENT},
    vfs::{
        FileSystem, NewNode, NodeAttrs, Remove, RenameMode, SetAttr, Timestamp, WriteAt, WriteReq,
    },
};
use std::sync::{Arc, Mutex, MutexGuard};

struct Mount {
    id: usize,
    fs: Arc<BreenFs<NoWait>>,
    root: u64,
}

impl Mount {
    fn new(path: &[u8], cover: Option<(usize, u64)>, parent: Option<(usize, u64)>) -> Self {
        let id = mount::allocate_id().unwrap();
        let disk = Arc::new(Disk {
            bytes: Mutex::new(image()),
            writable: true,
        });
        let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(NoWait)), id, 1).unwrap();
        let root = fs.root().unwrap();
        mount::register(mount::MountPoint::new(
            id,
            path.to_vec(),
            "breenfs",
            MountFlags::default(),
            mount::Backend::Fs(fs.clone()),
            root,
            cover,
            parent,
        ))
        .unwrap();
        Self { id, fs, root }
    }

    fn dir(&self, parent: u64, name: &[u8]) -> u64 {
        self.fs
            .create(
                parent,
                name,
                NewNode::Directory {
                    attrs: InodeAttrs::new(0o755, 0, 0),
                },
            )
            .unwrap()
    }

    fn file(&self, parent: u64, name: &[u8]) -> u64 {
        self.fs
            .create(
                parent,
                name,
                NewNode::Regular {
                    attrs: InodeAttrs::new(0o644, 0, 0),
                },
            )
            .unwrap()
    }

    fn remove(&self, parent: u64, name: &[u8], victim: u64, directory: bool) {
        let attrs = self.fs.getattr(victim).unwrap();
        self.fs
            .remove(
                parent,
                name,
                Remove {
                    directory,
                    expected: victim,
                    owner: attrs.attrs.uid,
                    parent: self.fs.getattr(parent).unwrap().attrs,
                },
            )
            .unwrap();
    }

    fn passes(&self) -> u64 {
        let mut report = String::new();
        self.fs.mutation_costs("/", &mut report).unwrap();
        report
            .lines()
            .find(|line| line.contains(" op=foreground phase=mount-exclusion "))
            .and_then(|line| {
                line.split_whitespace()
                    .find_map(|word| word.strip_prefix("completed="))
            })
            .map_or(0, |count| count.parse().unwrap())
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        mount::unmount(self.id, true).unwrap();
    }
}

fn fixture() -> (MutexGuard<'static, ()>, Mount) {
    let registry = TEST_MOUNTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let root = Mount::new(b"/", None, None);
    (registry, root)
}

fn walk(path: &[u8], cred: &Credentials) -> Result<Resolved<Vec<u8>>, u64> {
    resolve_from(path, true, None, cred)
}

fn stat(path: &[u8], cred: &Credentials) -> Result<NodeAttrs, u64> {
    let resolved = walk(path, cred)?;
    let node = resolved.handle().ok_or(ENOENT as u64)?;
    Ok(node.filesystem.getattr(node.ino)?)
}

#[test]
fn commit_keeps_unchanged_name_and_attribute_entries() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"dir");
    let ino = root.file(dir, b"keep");
    let parent = root.fs.open(dir).unwrap();
    let (held, attrs) = crate::vfs::path_cache::lookup_open(&parent, b"keep")
        .unwrap()
        .unwrap();
    assert_eq!(attrs.ino, ino);
    root.file(root.root, b"other");
    root.fs.sync().unwrap();

    let before = root.passes();
    let (node, current) = crate::vfs::path_cache::lookup_open(&parent, b"keep")
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&node, &held));
    assert_eq!(current, attrs);
    assert_eq!(root.passes() - before, 0, "commit evicted an unchanged entry");
}

#[test]
fn repeated_deep_stat_uses_at_most_three_mount_passes() {
    let (_registry, root) = fixture();
    let mut dir = root.root;
    for name in [b"a", b"b", b"c", b"d", b"e", b"f", b"g"] {
        dir = root.dir(dir, name);
    }
    let ino = root.file(dir, b"leaf");
    let cred = Credentials::kernel();
    let path = b"/a/b/c/d/e/f/g/leaf";
    assert_eq!(stat(path, &cred).unwrap().ino, ino);
    let before = root.passes();
    assert_eq!(stat(path, &cred).unwrap().ino, ino);
    let passes = root.passes() - before;
    eprintln!("second stat used {passes} BreenFS mount passes");
    assert!(
        passes <= 3,
        "second stat used {passes} BreenFS mount passes"
    );
}

#[test]
fn next_walk_sees_rename_overwrite_and_move() {
    let (_registry, root) = fixture();
    let a = root.dir(root.root, b"a");
    let b = root.dir(root.root, b"b");
    let from = root.file(a, b"from");
    let to = root.file(b, b"to");
    let cred = Credentials::kernel();
    assert_eq!(stat(b"/a/from", &cred).unwrap().ino, from);
    // Keep the target's cached weak handle upgradeable across the rename.
    let target = walk(b"/b/to", &cred).unwrap();
    let held = target.handle().unwrap();
    assert_eq!(held.ino, to);
    root.fs
        .rename(a, b"from", b, b"to", RenameMode::Replace, &|_, _, _, _| {
            Ok(())
        })
        .unwrap();
    assert_eq!(stat(b"/a/from", &cred), Err(ENOENT as u64));
    let replacement = stat(b"/b/to", &cred).unwrap();
    assert_eq!((replacement.ino, replacement.nlink), (from, 1));
    assert_eq!(held.filesystem.getattr(held.ino).unwrap().nlink, 0);
    drop(target);

    // The renamed directory's retained descendants still resolve by identity.
    assert!(
        matches!(resolve_rename_from(b"/b", None, &cred).unwrap().target,
        Target::Inode { ino, .. } if ino == b)
    );
    root.fs
        .rename(
            root.root,
            b"b",
            a,
            b"moved",
            RenameMode::NoReplace,
            &|_, _, _, _| Ok(()),
        )
        .unwrap();
    assert_eq!(stat(b"/b/to", &cred), Err(ENOENT as u64));
    assert_eq!(stat(b"/a/moved/to", &cred).unwrap().ino, from);
}

#[test]
fn next_walk_sees_directory_overwrite() {
    let (_registry, root) = fixture();
    let a = root.dir(root.root, b"a");
    let b = root.dir(root.root, b"b");
    let from = root.dir(a, b"from");
    let to = root.dir(b, b"to");
    let leaf = root.file(from, b"leaf");
    let cred = Credentials::kernel();
    assert_eq!(stat(b"/a/from", &cred).unwrap().ino, from);
    assert_eq!(stat(b"/b/to", &cred).unwrap().ino, to);

    root.fs
        .rename(a, b"from", b, b"to", RenameMode::Replace, &|_, _, _, _| {
            Ok(())
        })
        .unwrap();

    assert_eq!(stat(b"/b/to", &cred).unwrap().ino, from);
    assert_eq!(stat(b"/b/to/leaf", &cred).unwrap().ino, leaf);
    assert_eq!(stat(b"/a/from", &cred), Err(ENOENT as u64));
    root.fs.sync().unwrap();
    assert_eq!(stat(b"/a/from/leaf", &cred), Err(ENOENT as u64));
    assert_eq!(stat(b"/b/to/leaf", &cred).unwrap().ino, leaf);
}

#[test]
fn unlink_and_rmdir_drop_positive_entries_and_allow_name_reuse() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let file = root.file(dir, b"file");
    let cred = Credentials::kernel();
    assert_eq!(stat(b"/d/file", &cred).unwrap().ino, file);
    let open = walk(b"/d/file", &cred).unwrap();
    root.remove(dir, b"file", file, false);
    assert_eq!(stat(b"/d/file", &cred), Err(ENOENT as u64));
    assert_eq!(root.fs.getattr(file).unwrap().nlink, 0);
    drop(open);
    assert_eq!(root.fs.getattr(file), Err(Errno(ENOENT)));

    let open = walk(b"/d", &cred).unwrap();
    let remove = Remove {
        directory: true,
        expected: dir,
        owner: root.fs.getattr(dir).unwrap().attrs.uid,
        parent: root.fs.getattr(root.root).unwrap().attrs,
    };
    assert_eq!(root.fs.remove(root.root, b"d", remove), Err(Errno(EBUSY)));
    drop(open);
    root.remove(root.root, b"d", dir, true);
    assert_eq!(stat(b"/d", &cred), Err(ENOENT as u64));
    let replacement = root.file(root.root, b"d");
    assert_eq!(stat(b"/d", &cred).unwrap().ino, replacement);
}

#[test]
fn link_count_and_timestamps_change_through_both_names() {
    let (_registry, root) = fixture();
    let file = root.file(root.root, b"file");
    let cred = Credentials::kernel();
    assert_eq!(stat(b"/file", &cred).unwrap().nlink, 1);
    root.fs
        .link(file, root.root, b"alias", &|_, _| Ok(()))
        .unwrap();
    assert_eq!(stat(b"/file", &cred).unwrap().nlink, 2);
    assert_eq!(stat(b"/alias", &cred).unwrap().ino, file);
    let modified = Timestamp {
        sec: 123,
        nsec: 456,
    };
    root.fs
        .setattr(
            file,
            SetAttr {
                mtime: Some(modified),
                ..SetAttr::default()
            },
        )
        .unwrap();
    assert_eq!(stat(b"/file", &cred).unwrap().times.mtime, modified);
    assert_eq!(stat(b"/alias", &cred).unwrap().times.mtime, modified);
    root.fs.sync().unwrap();
    assert_eq!(stat(b"/file", &cred).unwrap().nlink, 2);
    assert_eq!(stat(b"/alias", &cred).unwrap().times.mtime, modified);
    root.remove(root.root, b"alias", file, false);
    assert_eq!(stat(b"/file", &cred).unwrap().nlink, 1);
    assert_eq!(stat(b"/alias", &cred), Err(ENOENT as u64));
}

#[test]
fn chmod_and_chown_change_search_permission_for_the_next_walk() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let file = root.file(dir, b"file");
    let mut cred = Credentials::kernel();
    cred.euid = 1000;
    cred.egid = 1000;
    assert_eq!(stat(b"/d/file", &cred).unwrap().ino, file);
    root.fs
        .setattr(
            dir,
            SetAttr {
                mode: Some(0o700),
                ..SetAttr::default()
            },
        )
        .unwrap();
    assert_eq!(stat(b"/d/file", &cred), Err(EACCES as u64));
    root.fs
        .setattr(
            dir,
            SetAttr {
                uid: Some(cred.euid),
                ..SetAttr::default()
            },
        )
        .unwrap();
    assert_eq!(stat(b"/d/file", &cred).unwrap().ino, file);
}

#[test]
fn writes_and_truncate_are_visible_to_stat() {
    let (_registry, root) = fixture();
    let file = root.file(root.root, b"file");
    let cred = Credentials::kernel();
    assert_eq!(stat(b"/file", &cred).unwrap().size, 0);
    let node = root.fs.open(file).unwrap();
    root.fs
        .write(
            &node,
            WriteReq {
                at: WriteAt::Offset(0),
                limit: u64::MAX,
                clear_setid: false,
            },
            b"data",
        )
        .unwrap();
    assert_eq!(stat(b"/file", &cred).unwrap().size, 4);
    root.fs.resize(&node, 2, false, &|_| Ok(())).unwrap();
    assert_eq!(stat(b"/file", &cred).unwrap().size, 2);
    root.fs.sync().unwrap();
    assert_eq!(stat(b"/file", &cred).unwrap().size, 2);
}

#[test]
fn cached_directory_yields_to_a_mount_and_returns_on_unmount() {
    let (_registry, root) = fixture();
    let covered = root.dir(root.root, b"covered");
    let original = root.file(covered, b"file");
    let cred = Credentials::kernel();
    assert_eq!(stat(b"/covered/file", &cred).unwrap().ino, original);
    {
        let over = Mount::new(
            b"/covered",
            Some((root.id, covered)),
            Some((root.id, root.root)),
        );
        over.file(over.root, b"padding");
        let replacement = over.file(over.root, b"file");
        let path = walk(b"/covered/file", &cred).unwrap();
        assert!(matches!(path.target, Target::Inode { mount, ino, .. }
            if mount.0 == over.id && ino == replacement));
        assert_eq!(stat(b"/covered/file", &cred).unwrap().ino, replacement);
    }
    assert_eq!(stat(b"/covered/file", &cred).unwrap().ino, original);
}
